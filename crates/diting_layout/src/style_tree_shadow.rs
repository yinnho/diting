//! Shadow DOM incremental style walk helpers for [`crate::style_tree::StyleTree`].
//!
//! Keeps `style_tree.rs` under the god-file ratchet cap while giving shadow
//! hosts, nested shadow roots, and `<slot>` assigned/fallback elements full
//! parity with `cascade_walk::visit` during O(dirty) incremental recalculations.

use diting_dom::DomReadView;
use diting_dom::tree::{DIRTY_STYLE_MASK, DIRTY_STYLE_SELF, DomTree, NodeId};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::style_tree::{SharedStyleMap, StyleNodeMeta};
use crate::style_tree_hash::is_attached_under_root;

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";

#[inline]
fn is_attached_under_root_view(
    view: &DomReadView<'_>,
    id: NodeId,
    within_root: Option<NodeId>,
    cap: usize,
) -> bool {
    if view.get(id).is_none() {
        return false;
    }
    match within_root {
        None => view.is_connected(id),
        Some(root) => {
            let mut cur = Some(id);
            for _ in 0..cap {
                let Some(c) = cur else { return false };
                if c == root {
                    return true;
                }
                cur = view
                    .get(c)
                    .and_then(|n| n.parent)
                    .or_else(|| view.shadow_host(c));
            }
            false
        }
    }
}

/// Prune detached/removed slots reported by Pass 1 of incremental bucket sync
/// from `styles`, `meta`, `slot_to_node`, and `pseudo_nodes`, recording removed
/// `NodeId`s and returning whether any structural removal occurred.
///
/// Acquires a single [`DomReadView`] borrow across all purged slots (avoiding
/// per-slot `DomTree` `RefCell` borrows).
#[allow(clippy::too_many_arguments)]
pub(crate) fn prune_purged_slots(
    tree: &DomTree,
    within_root: Option<NodeId>,
    has_shadows: bool,
    purged_slots: &mut Vec<usize>,
    styles: &mut SharedStyleMap,
    meta: &mut FxHashMap<NodeId, StyleNodeMeta>,
    slot_to_node: &mut FxHashMap<u32, NodeId>,
    pseudo_nodes: &mut FxHashSet<NodeId>,
    removed_nodes: &mut Vec<NodeId>,
) -> bool {
    if purged_slots.is_empty() {
        return false;
    }
    if purged_slots.len() == 1 {
        let slot = purged_slots[0];
        if let Some(&old_nid) = slot_to_node.get(&(slot as u32))
            && !is_attached_under_root(tree, old_nid, within_root)
        {
            if has_shadows {
                let view = tree.read_view();
                let cap = view.node_slot_count().saturating_add(16);
                let prev_rm_len = removed_nodes.len();
                prune_detached_subtree_view(
                    &view,
                    cap,
                    old_nid,
                    styles,
                    meta,
                    slot_to_node,
                    removed_nodes,
                );
                for &rm in &removed_nodes[prev_rm_len..] {
                    pseudo_nodes.remove(&rm);
                }
            } else {
                slot_to_node.remove(&(slot as u32));
                styles.remove(&old_nid);
                meta.remove(&old_nid);
                pseudo_nodes.remove(&old_nid);
                removed_nodes.push(old_nid);
            }
            return true;
        }
        return false;
    }
    let mut changed = false;
    purged_slots.sort_unstable();
    purged_slots.dedup();
    let view = tree.read_view();
    let cap = view.node_slot_count().saturating_add(16);
    for &slot in purged_slots.iter() {
        if let Some(&old_nid) = slot_to_node.get(&(slot as u32))
            && !is_attached_under_root_view(&view, old_nid, within_root, cap)
        {
            if has_shadows {
                let prev_rm_len = removed_nodes.len();
                prune_detached_subtree_view(
                    &view,
                    cap,
                    old_nid,
                    styles,
                    meta,
                    slot_to_node,
                    removed_nodes,
                );
                for &rm in &removed_nodes[prev_rm_len..] {
                    pseudo_nodes.remove(&rm);
                }
            } else {
                slot_to_node.remove(&(slot as u32));
                styles.remove(&old_nid);
                meta.remove(&old_nid);
                pseudo_nodes.remove(&old_nid);
                removed_nodes.push(old_nid);
            }
            changed = true;
        }
    }
    changed
}

/// Recursively prune `root_id` and any light or shadow descendants currently
/// stored in `styles` / `meta` / `slot_to_node`, appending each removed element
/// to `removed_nodes` under an already-held [`DomReadView`].
fn prune_detached_subtree_view(
    view: &DomReadView<'_>,
    cap: usize,
    root_id: NodeId,
    styles: &mut SharedStyleMap,
    meta: &mut FxHashMap<NodeId, StyleNodeMeta>,
    slot_to_node: &mut FxHashMap<u32, NodeId>,
    removed_nodes: &mut Vec<NodeId>,
) {
    let mut stack = vec![root_id];
    let mut steps = 0usize;
    while let Some(nid) = stack.pop() {
        steps += 1;
        if steps > cap {
            break;
        }
        if styles.remove(&nid).is_some() {
            meta.remove(&nid);
            if slot_to_node.get(&(nid.index() as u32)) == Some(&nid) {
                slot_to_node.remove(&(nid.index() as u32));
            }
            removed_nodes.push(nid);
        }
        if let Some(sr) = view.shadow_root(nid) {
            stack.push(sr);
        }
        if let Some(node) = view.get(nid) {
            let mut cur = node.last_child;
            let mut sibs = 0usize;
            while let Some(cid) = cur {
                sibs += 1;
                if sibs > cap {
                    break;
                }
                stack.push(cid);
                cur = view.get(cid).and_then(|c| c.prev_sibling);
            }
        }
    }
}

/// Collect all live elements under `root_id` (including nested shadow trees)
/// that currently have an entry in `styles`, appending them to `staged_removed`.
pub(crate) fn collect_styled_subtree(
    tree: &DomTree,
    root_id: NodeId,
    styles: &SharedStyleMap,
    staged_removed: &mut Vec<NodeId>,
) {
    let view = tree.read_view();
    let cap = view.node_slot_count().saturating_add(16);
    let mut stack = vec![root_id];
    let mut steps = 0usize;
    while let Some(nid) = stack.pop() {
        steps += 1;
        if steps > cap {
            break;
        }
        if styles.contains_key(&nid) {
            staged_removed.push(nid);
        }
        if let Some(sr) = view.shadow_root(nid) {
            stack.push(sr);
        }
        if let Some(node) = view.get(nid) {
            let mut cur = node.last_child;
            let mut sibs = 0usize;
            while let Some(cid) = cur {
                sibs += 1;
                if sibs > cap {
                    break;
                }
                stack.push(cid);
                cur = view.get(cid).and_then(|c| c.prev_sibling);
            }
        }
    }
}

/// Find all HTML `<slot>` elements inside a shadow root `sr` (stopping at
/// nested shadow hosts, since slots are tree-scoped to their shadow tree).
fn slots_in_shadow_root(tree: &DomTree, sr: NodeId) -> Vec<NodeId> {
    let view = tree.read_view();
    let cap = view.node_slot_count().saturating_add(16);
    let mut slots = Vec::new();
    let mut stack = Vec::new();
    let mut cur = view.get(sr).and_then(|n| n.last_child);
    let mut steps = 0usize;
    while let Some(cid) = cur {
        steps += 1;
        if steps > cap {
            break;
        }
        stack.push(cid);
        cur = view.get(cid).and_then(|n| n.prev_sibling);
    }
    let mut visited = 0usize;
    while let Some(nid) = stack.pop() {
        visited += 1;
        if visited > cap {
            break;
        }
        let Some(node) = view.get(nid) else {
            continue;
        };
        if let Some(el) = node.as_element()
            && &*el.ns == HTML_NS
            && el.local.as_str() == "slot"
        {
            slots.push(nid);
        }
        let mut c = node.last_child;
        let mut csteps = 0usize;
        while let Some(cid) = c {
            csteps += 1;
            if csteps > cap {
                break;
            }
            stack.push(cid);
            c = view.get(cid).and_then(|n| n.prev_sibling);
        }
    }
    slots
}

/// Mark shadow ancestors from `slot_id` up to `sr` in `force_descend` so the
/// incremental DFS reaches `<slot>` even though light-child dirty bits bubbled
/// through the shadow host rather than `sr`.
fn mark_slot_ancestors(tree: &DomTree, slot_id: NodeId, sr: NodeId, out: &mut FxHashSet<NodeId>) {
    let view = tree.read_view();
    let cap = view.node_slot_count().saturating_add(16);
    let mut cur = Some(slot_id);
    for _ in 0..cap {
        let Some(id) = cur else {
            break;
        };
        if !out.insert(id) || id == sr {
            break;
        }
        cur = view.get(id).and_then(|n| n.parent);
    }
}

/// Inspect a visited shadow host `host_id` (owning `sr`) before descending:
/// 1. Forces descent to any `<slot>` inside `sr` whose assigned light children
///    are dirty/missing, whose fallback visibility flipped, or whose own attrs
///    changed.
/// 2. Stages removal of any previously-styled unslotted light children of
///    `host_id` so `self.styles` stays identical to a cold shadow walk.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_shadow_host_for_walk(
    tree: &DomTree,
    host_id: NodeId,
    sr: NodeId,
    styles: &SharedStyleMap,
    structural_change: bool,
    force_descend: &mut FxHashSet<NodeId>,
    staged_removed: &mut Vec<NodeId>,
    staged_structural: &mut bool,
) {
    let light_elem_kids: Vec<NodeId> = {
        let view = tree.read_view();
        let cap = view.node_slot_count().saturating_add(16);
        let mut out = Vec::new();
        let mut cur = view.get(host_id).and_then(|n| n.first_child);
        let mut steps = 0usize;
        while let Some(cid) = cur {
            steps += 1;
            if steps > cap {
                break;
            }
            if let Some(cn) = view.get(cid) {
                if cn.is_element() {
                    out.push(cid);
                }
                cur = cn.next_sibling;
            } else {
                break;
            }
        }
        out
    };
    if light_elem_kids.is_empty() && !structural_change {
        return;
    }

    let slots = slots_in_shadow_root(tree, sr);
    let mut assigned_elems: FxHashSet<NodeId> = FxHashSet::default();
    for slot_id in slots {
        let assigned = tree.assigned_nodes(slot_id);
        let slot_has_assigned = assigned.as_ref().is_some_and(|a| !a.is_empty());
        let mut need_slot_visit = (tree.dirty_bits(slot_id) & DIRTY_STYLE_SELF) != 0;

        if let Some(nodes) = assigned {
            for a in nodes {
                let is_el = tree.with_node(a, |n| n.is_element()).unwrap_or(false);
                if !is_el {
                    continue;
                }
                assigned_elems.insert(a);
                if (tree.dirty_bits(a) & DIRTY_STYLE_MASK) != 0 || !styles.contains_key(&a) {
                    need_slot_visit = true;
                }
            }
        }

        // Detect fallback visibility flips (assigned -> empty or empty -> assigned).
        let fallback_check = {
            let view = tree.read_view();
            let cap = view.node_slot_count().saturating_add(16);
            let mut cur = view.get(slot_id).and_then(|n| n.first_child);
            let mut steps = 0usize;
            let mut flip = false;
            while let Some(cid) = cur {
                steps += 1;
                if steps > cap {
                    break;
                }
                if let Some(cn) = view.get(cid) {
                    if cn.is_element() {
                        let styled = styles.contains_key(&cid);
                        if (slot_has_assigned && styled) || (!slot_has_assigned && !styled) {
                            flip = true;
                            break;
                        }
                    }
                    cur = cn.next_sibling;
                } else {
                    break;
                }
            }
            flip
        };
        if fallback_check {
            need_slot_visit = true;
        }
        if need_slot_visit {
            mark_slot_ancestors(tree, slot_id, sr, force_descend);
            force_descend.insert(host_id);
        }
    }

    // Prune any light children of `host_id` that are no longer slotted.
    for lc in light_elem_kids {
        if !assigned_elems.contains(&lc) && styles.contains_key(&lc) {
            collect_styled_subtree(tree, lc, styles, staged_removed);
            *staged_structural = true;
        }
    }
}

/// When an HTML `<slot>` has non-empty `assigned_nodes`, its fallback children
/// are suppressed (matching `cascade_walk.rs:969-972`). Stage removal of any
/// previously-styled fallback element subtrees.
pub(crate) fn prune_slot_fallbacks_if_present(
    tree: &DomTree,
    slot_id: NodeId,
    styles: &SharedStyleMap,
    staged_removed: &mut Vec<NodeId>,
    staged_structural: &mut bool,
) {
    let fallback_kids: Vec<NodeId> = {
        let view = tree.read_view();
        let cap = view.node_slot_count().saturating_add(16);
        let mut out = Vec::new();
        let mut cur = view.get(slot_id).and_then(|n| n.first_child);
        let mut steps = 0usize;
        while let Some(cid) = cur {
            steps += 1;
            if steps > cap {
                break;
            }
            if let Some(cn) = view.get(cid) {
                if cn.is_element() && styles.contains_key(&cid) {
                    out.push(cid);
                }
                cur = cn.next_sibling;
            } else {
                break;
            }
        }
        out
    };
    for fk in fallback_kids {
        collect_styled_subtree(tree, fk, styles, staged_removed);
        *staged_structural = true;
    }
}

/// Collect child `(child_id, alt_inherit_slot)` pairs in **reverse** DFS push
/// order for `nid`, matching `cascade_walk.rs:966-1004` bit-for-bit.
///
/// For a `<slot>` child with `assigned_nodes`, assigned light elements are
/// pushed BEFORE the `<slot>` so that on LIFO stack pop, the `<slot>` is
/// processed first and its computed style is available to its assigned nodes.
pub(crate) fn collect_walk_children(
    tree: &DomTree,
    nid: NodeId,
    has_shadows: bool,
    styles: &SharedStyleMap,
    staged_removed: &mut Vec<NodeId>,
    staged_structural: &mut bool,
) -> Vec<(NodeId, Option<NodeId>)> {
    if has_shadows
        && tree.is_html_slot_element(nid)
        && tree.assigned_nodes(nid).is_some_and(|a| !a.is_empty())
    {
        prune_slot_fallbacks_if_present(tree, nid, styles, staged_removed, staged_structural);
        return Vec::new();
    }

    let container = if has_shadows {
        tree.shadow_root(nid).unwrap_or(nid)
    } else {
        nid
    };

    let raw_rev: Vec<NodeId> = {
        let view = tree.read_view();
        let mut kids = Vec::new();
        let mut cur = view.get(container).and_then(|n| n.last_child);
        let cap = view.node_slot_count().saturating_add(16);
        let mut steps = 0usize;
        while let Some(cid) = cur {
            steps += 1;
            if steps > cap {
                break;
            }
            if let Some(cn) = view.get(cid) {
                if cn.is_element() {
                    kids.push(cid);
                }
                cur = cn.prev_sibling;
            } else {
                break;
            }
        }
        kids
    };

    if !has_shadows {
        return raw_rev.into_iter().map(|c| (c, None)).collect();
    }

    let mut out = Vec::with_capacity(raw_rev.len());
    for cid in raw_rev {
        if tree.is_html_slot_element(cid)
            && let Some(assigned) = tree.assigned_nodes(cid)
        {
            for a in assigned.into_iter().rev() {
                if tree.with_node(a, |n| n.is_element()).unwrap_or(false) {
                    out.push((a, Some(cid)));
                }
            }
        }
        out.push((cid, None));
    }
    out
}
