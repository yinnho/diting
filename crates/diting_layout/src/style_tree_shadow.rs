//! Shadow DOM incremental style walk helpers for [`crate::style_tree::StyleTree`].
//!
//! Keeps `style_tree.rs` under the god-file ratchet cap while giving shadow
//! hosts, nested shadow roots, and `<slot>` assigned/fallback elements full
//! parity with `cascade_walk::visit` during O(dirty) incremental recalculations.

use diting_dom::DomReadView;
use diting_dom::tree::{DIRTY_STYLE_MASK, DIRTY_STYLE_SELF, DomTree, NodeId};
use rustc_hash::FxHashSet;

use crate::style_memo::CachedNodeBuckets;
use crate::style_tree::{SharedStyleMap, StyleTree};
use crate::style_tree_hash::is_attached_under_root;
use crate::style_tree_meta::StyleMetaTable;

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
    meta: &mut StyleMetaTable,
    pseudo_nodes: &mut FxHashSet<NodeId>,
    removed_nodes: &mut Vec<NodeId>,
) -> bool {
    if purged_slots.is_empty() {
        return false;
    }
    if purged_slots.len() == 1 {
        let slot = purged_slots[0];
        if let Some(old_nid) = meta.node_at_slot(slot)
            && !is_attached_under_root(tree, old_nid, within_root)
        {
            if has_shadows {
                let view = tree.read_view();
                let cap = view.node_slot_count().saturating_add(16);
                let prev_rm_len = removed_nodes.len();
                prune_detached_subtree_view(&view, cap, old_nid, styles, meta, removed_nodes);
                for &rm in &removed_nodes[prev_rm_len..] {
                    pseudo_nodes.remove(&rm);
                }
            } else {
                styles.remove(&old_nid);
                meta.remove(old_nid);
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
        if let Some(old_nid) = meta.node_at_slot(slot)
            && !is_attached_under_root_view(&view, old_nid, within_root, cap)
        {
            if has_shadows {
                let prev_rm_len = removed_nodes.len();
                prune_detached_subtree_view(&view, cap, old_nid, styles, meta, removed_nodes);
                for &rm in &removed_nodes[prev_rm_len..] {
                    pseudo_nodes.remove(&rm);
                }
            } else {
                styles.remove(&old_nid);
                meta.remove(old_nid);
                pseudo_nodes.remove(&old_nid);
                removed_nodes.push(old_nid);
            }
            changed = true;
        }
    }
    changed
}

/// Recursively prune `root_id` and any light or shadow descendants currently
/// stored in `styles` / `meta`, appending each removed element
/// to `removed_nodes` under an already-held [`DomReadView`].
fn prune_detached_subtree_view(
    view: &DomReadView<'_>,
    cap: usize,
    root_id: NodeId,
    styles: &mut SharedStyleMap,
    meta: &mut StyleMetaTable,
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
            meta.remove(nid);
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
/// that currently have an entry in `styles`, appending them to `staged_removed`
/// using an already-held [`DomReadView`].
pub(crate) fn collect_styled_subtree_view(
    view: &DomReadView<'_>,
    root_id: NodeId,
    styles: &SharedStyleMap,
    staged_removed: &mut Vec<NodeId>,
) {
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

/// Collect all live elements under `root_id` (including nested shadow trees)
/// that currently have an entry in `styles`, appending them to `staged_removed`.
pub(crate) fn collect_styled_subtree(
    tree: &DomTree,
    root_id: NodeId,
    styles: &SharedStyleMap,
    staged_removed: &mut Vec<NodeId>,
) {
    let view = tree.read_view();
    collect_styled_subtree_view(&view, root_id, styles, staged_removed);
}

/// Inspect a visited shadow host `host_id` (owning `sr`) before descending,
/// reusing the caller's already-held [`DomReadView`]:
/// 1. Forces descent to any `<slot>` inside `sr` whose assigned light children
///    are dirty/missing, whose fallback visibility flipped, or whose own attrs
///    changed.
/// 2. Stages removal of any previously-styled unslotted light children of
///    `host_id` so `self.styles` stays identical to a cold shadow walk.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_shadow_host_for_walk(
    view: &DomReadView<'_>,
    host_id: NodeId,
    sr: NodeId,
    styles: &SharedStyleMap,
    structural_change: bool,
    force_descend: &mut FxHashSet<NodeId>,
    staged_removed: &mut Vec<NodeId>,
    staged_structural: &mut bool,
) {
    let cap = view.node_slot_count().saturating_add(16);
    let mut light_elem_kids = Vec::new();
    let mut cur = view.get(host_id).and_then(|n| n.first_child);
    let mut steps = 0usize;
    while let Some(cid) = cur {
        steps += 1;
        if steps > cap {
            break;
        }
        if let Some(cn) = view.get(cid) {
            if cn.is_element() {
                light_elem_kids.push(cid);
            }
            cur = cn.next_sibling;
        } else {
            break;
        }
    }
    if light_elem_kids.is_empty() && !structural_change {
        return;
    }

    let mut slots = Vec::new();
    let mut stack = Vec::new();
    let mut c = view.get(sr).and_then(|n| n.last_child);
    let mut csteps = 0usize;
    while let Some(cid) = c {
        csteps += 1;
        if csteps > cap {
            break;
        }
        stack.push(cid);
        c = view.get(cid).and_then(|n| n.prev_sibling);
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
        if view.is_html_slot_element(nid) {
            slots.push(nid);
        }
        let mut kc = node.last_child;
        let mut ksteps = 0usize;
        while let Some(cid) = kc {
            ksteps += 1;
            if ksteps > cap {
                break;
            }
            stack.push(cid);
            kc = view.get(cid).and_then(|n| n.prev_sibling);
        }
    }

    let mut assigned_elems: FxHashSet<NodeId> = FxHashSet::default();
    for slot_id in slots {
        let assigned = view.assigned_nodes(slot_id);
        let slot_has_assigned = assigned.as_ref().is_some_and(|a| !a.is_empty());
        let mut need_slot_visit = (view.dirty_bits(slot_id) & DIRTY_STYLE_SELF) != 0;

        if let Some(nodes) = assigned {
            for a in nodes {
                if !view.get(a).is_some_and(|n| n.is_element()) {
                    continue;
                }
                assigned_elems.insert(a);
                if (view.dirty_bits(a) & DIRTY_STYLE_MASK) != 0 || !styles.contains_key(&a) {
                    need_slot_visit = true;
                }
            }
        }

        // Detect fallback visibility flips (assigned -> empty or empty -> assigned).
        let mut fc = view.get(slot_id).and_then(|n| n.first_child);
        let mut fsteps = 0usize;
        let mut flip = false;
        while let Some(cid) = fc {
            fsteps += 1;
            if fsteps > cap {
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
                fc = cn.next_sibling;
            } else {
                break;
            }
        }
        if flip {
            need_slot_visit = true;
        }
        if need_slot_visit {
            let mut ac = Some(slot_id);
            for _ in 0..cap {
                let Some(id) = ac else {
                    break;
                };
                if !force_descend.insert(id) || id == sr {
                    break;
                }
                ac = view.get(id).and_then(|n| n.parent);
            }
            force_descend.insert(host_id);
        }
    }

    // Prune any light children of `host_id` that are no longer slotted.
    for lc in light_elem_kids {
        if !assigned_elems.contains(&lc) && styles.contains_key(&lc) {
            collect_styled_subtree_view(view, lc, styles, staged_removed);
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

/// Collect child traversal target for a node inside a shadow tree during
/// `cascade_walk::cascade_enter`: returns `Err(first_child)` for direct
/// sibling iteration (including `None` when a `<slot>` is consumed), or
/// `Ok(pairs)` when assigned light children must be interleaved after `<slot>`.
pub(crate) fn collect_shadow_frame_children(
    tree: &DomTree,
    view: &DomReadView<'_>,
    nid: NodeId,
    node: &diting_dom::tree::Node,
    sr_opt: Option<NodeId>,
) -> Result<Vec<(NodeId, NodeId)>, Option<NodeId>> {
    let is_slot_node = |n: &diting_dom::tree::Node| {
        n.as_element()
            .is_some_and(|e| e.local.as_str() == "slot" && &*e.ns == HTML_NS)
    };
    if is_slot_node(node) && tree.assigned_nodes(nid).is_some_and(|a| !a.is_empty()) {
        return Err(None);
    }
    let first = match sr_opt {
        Some(sr) => view.get(sr).and_then(|n| n.first_child),
        None => node.first_child,
    };
    let mut has_assigned_slot = false;
    let mut cur = first;
    while let Some(c) = cur {
        let Some(cn) = view.get(c) else { break };
        if is_slot_node(cn) && tree.assigned_nodes(c).is_some() {
            has_assigned_slot = true;
            break;
        }
        cur = cn.next_sibling;
    }
    if !has_assigned_slot {
        return Err(first);
    }
    let mut pairs = Vec::new();
    let mut cur = first;
    while let Some(child) = cur {
        let Some(cn) = view.get(child) else { break };
        pairs.push((child, nid));
        if is_slot_node(cn)
            && let Some(assigned) = tree.assigned_nodes(child)
        {
            for assigned_node in assigned {
                pairs.push((assigned_node, child));
            }
        }
        cur = cn.next_sibling;
    }
    Ok(pairs)
}

/// When the selector match index falls back to a full rebuild (`mode == 2`)
/// under an unchanged stylesheet (`same_rules`), diff `old_b` against `new_b`
/// over live nodes in `st.styles` and prune detached/unrendered nodes so
/// small structural edits stay incremental instead of re-cascading the whole
/// tree. Returns `true` when recovery succeeded within budget.
pub(crate) fn recover_buckets_diff(
    st: &mut StyleTree,
    tree: &DomTree,
    has_shadows: bool,
    old_b: &CachedNodeBuckets,
    new_b: &CachedNodeBuckets,
    patch_touched: &mut Vec<usize>,
) -> bool {
    let target_root = st.within_root.unwrap_or_else(|| tree.document());
    let check_pseudo = old_b.has_pseudo || new_b.has_pseudo;
    let max_changes = st.styles.len().saturating_mul(3) / 4 + 32;
    let mut removed: Vec<NodeId> = Vec::new();
    let mut touched: Vec<usize> = Vec::new();
    {
        let view = tree.read_view();
        let slot_cap = view.node_slot_count();
        let mut attach_memo = vec![0u8; slot_cap];
        let mut trail: Vec<NodeId> = Vec::with_capacity(32);
        let step_cap = slot_cap.saturating_add(16);
        for &nid in st.styles.keys() {
            if view.get(nid).is_none() {
                removed.push(nid);
                if removed.len() + touched.len() > max_changes {
                    return false;
                }
                continue;
            }
            let idx = nid.index();
            let attached = if idx < slot_cap && attach_memo[idx] != 0 {
                attach_memo[idx] == 2
            } else {
                trail.clear();
                let mut cur = nid;
                let mut res = false;
                for _ in 0..step_cap {
                    if cur == target_root {
                        res = true;
                        break;
                    }
                    let ci = cur.index();
                    if ci < slot_cap && attach_memo[ci] != 0 {
                        res = attach_memo[ci] == 2;
                        break;
                    }
                    trail.push(cur);
                    let parent = view.get(cur).and_then(|n| n.parent);
                    if let Some(p) = parent {
                        if has_shadows && view.shadow_root(p).is_some_and(|sr| sr != cur) {
                            res = false;
                            break;
                        }
                        cur = p;
                    } else if let Some(host) = view.shadow_host(cur) {
                        cur = host;
                    } else {
                        res = false;
                        break;
                    }
                }
                let mark = if res { 2 } else { 1 };
                for &a in &trail {
                    let ai = a.index();
                    if ai < slot_cap {
                        attach_memo[ai] = mark;
                    }
                }
                res
            };
            if !attached {
                removed.push(nid);
            } else {
                let changed = old_b.get_normal(idx) != new_b.get_normal(idx)
                    || (check_pseudo
                        && (old_b.get_pseudo(0, idx) != new_b.get_pseudo(0, idx)
                            || old_b.get_pseudo(1, idx) != new_b.get_pseudo(1, idx)));
                if changed {
                    touched.push(idx);
                }
            }
            if removed.len() + touched.len() > max_changes {
                return false;
            }
        }
    }
    if !removed.is_empty() {
        st.structural_change = true;
        for rm in removed {
            if st.styles.remove(&rm).is_some() {
                st.meta.remove(rm);
                st.pseudo_nodes.remove(&rm);
                st.animated_nodes.remove(&rm);
                st.removed_nodes.push(rm);
            }
        }
    }
    patch_touched.extend(touched);
    true
}

/// Match outer-document and shadow-root-scoped selector slices into flat
/// `(slot, rule_index, specificity)` row tables, tagging shadow-scoped hits
/// with [`diting_css::SHADOW_ENCAPSULATED_SPEC_BIT`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn match_shadow_scoped_rows(
    tree: &DomTree,
    rule_selectors: &[&str],
    within_root: Option<NodeId>,
    shadow_ranges: &[(usize, usize, Vec<NodeId>)],
    has_gated: bool,
    css_key: Option<u64>,
    t_styles: Option<std::time::Instant>,
    normal_rows: &mut Vec<(usize, usize, u32)>,
    pseudo_rows: &mut [Vec<(usize, usize, u32)>; 2],
) -> (usize, std::time::Duration) {
    let n = rule_selectors.len();
    let mut is_shadow_rule = vec![false; n];
    for &(start, end, _) in shadow_ranges {
        for flag in is_shadow_rule.iter_mut().take(end.min(n)).skip(start) {
            *flag = true;
        }
    }
    let mut outer_indices = Vec::new();
    let mut outer_selectors = Vec::new();
    for (ri, &sel) in rule_selectors.iter().enumerate() {
        if !is_shadow_rule[ri] {
            outer_indices.push(ri);
            outer_selectors.push(sel);
        }
    }
    let outer_sets: std::sync::Arc<diting_dom::selector::RuleMatchSets> =
        match (within_root, has_gated, css_key) {
            (Some(root), false, Some(key)) => {
                tree.rule_match_sets_within_outer_incremental_patched(
                    &outer_selectors,
                    root,
                    key,
                    |_, _, _, _| {},
                )
                .0
            }
            (Some(root), _, _) => {
                std::sync::Arc::new(tree.rule_match_sets_outer_within(root, &outer_selectors))
            }
            (None, false, Some(key)) => {
                tree.rule_match_sets_outer_document_incremental(&outer_selectors, key)
            }
            (None, _, _) => {
                std::sync::Arc::new(tree.rule_match_sets_outer_document(&outer_selectors))
            }
        };
    let mut shadow_sets: Vec<(usize, usize, &[NodeId], diting_dom::selector::RuleMatchSets)> =
        Vec::with_capacity(shadow_ranges.len());
    for (start, end, roots) in shadow_ranges {
        let s = (*start).min(n);
        let e = (*end).min(n);
        if s < e {
            let sets = tree.rule_match_sets_for_shadow_roots(roots, &rule_selectors[s..e]);
            shadow_sets.push((s, e, roots.as_slice(), sets));
        }
    }
    let t_match = t_styles.map(|t| t.elapsed()).unwrap_or_default();
    let matched_len = outer_sets.hits.len()
        + shadow_sets
            .iter()
            .map(|(_, _, _, s)| s.hits.len())
            .sum::<usize>();

    let nested_host_check = tree.shadow_root_count() > 1 && !shadow_sets.is_empty();
    let mut outer_hit_slots: FxHashSet<usize> = FxHashSet::default();
    for (local_i, &abs_ri) in outer_indices.iter().enumerate() {
        if let Some(hits) = outer_sets.hits.get(&local_i) {
            for &(hi, spec) in hits {
                if nested_host_check {
                    outer_hit_slots.insert(hi);
                }
                normal_rows.push((hi, abs_ri, spec));
            }
        }
        if let Some(slots) = outer_sets.pseudo_hits.get(&local_i) {
            for (slot, hits) in slots.iter().enumerate() {
                for &(hi, spec) in hits {
                    if nested_host_check {
                        outer_hit_slots.insert(hi);
                    }
                    pseudo_rows[slot].push((hi, abs_ri, spec));
                }
            }
        }
    }
    let contains_ci = |hay: &str, needle: &[u8]| {
        hay.len() >= needle.len()
            && hay
                .as_bytes()
                .windows(needle.len())
                .any(|w| w.eq_ignore_ascii_case(needle))
    };
    let has_shadow_rules = !shadow_sets.is_empty();
    for (start, _end, roots, sets) in shadow_sets {
        let tag_spec = |hi: usize, abs_ri: usize, spec: u32| -> u32 {
            // W3C CSS Cascade L4 §6.1 for nested shadow trees: when an outer
            // shadow root matches a descendant that is itself a shadow host
            // (and no outer-document ::part rule matched it), give the outer
            // shadow rule `encap_rank = 0` so outer normal beats inner :host
            // normal, and inner :host !important beats outer !important.
            if nested_host_check
                && !outer_hit_slots.contains(&hi)
                && let Some(nid) = tree.live_node_id_at_slot(hi)
                && let Some(inner_sr) = tree.shadow_root(nid)
            {
                let sel = rule_selectors[abs_ri];
                if !contains_ci(sel, b"::slotted")
                    && (!roots.contains(&inner_sr) || !contains_ci(sel, b":host"))
                {
                    return spec;
                }
            }
            spec | diting_css::SHADOW_ENCAPSULATED_SPEC_BIT
        };
        for (local_i, hits) in sets.hits {
            let abs_ri = start + local_i;
            for (hi, spec) in hits {
                normal_rows.push((hi, abs_ri, tag_spec(hi, abs_ri, spec)));
            }
        }
        for (local_i, [b_hits, a_hits]) in sets.pseudo_hits {
            let abs_ri = start + local_i;
            for (hi, spec) in b_hits {
                pseudo_rows[0].push((hi, abs_ri, tag_spec(hi, abs_ri, spec)));
            }
            for (hi, spec) in a_hits {
                pseudo_rows[1].push((hi, abs_ri, tag_spec(hi, abs_ri, spec)));
            }
        }
    }
    if has_shadow_rules {
        normal_rows.sort_unstable_by_key(|&(hi, ri, _)| (ri, hi));
        pseudo_rows[0].sort_unstable_by_key(|&(hi, ri, _)| (ri, hi));
        pseudo_rows[1].sort_unstable_by_key(|&(hi, ri, _)| (ri, hi));
    }
    (matched_len, t_match)
}

#[cfg(test)]
mod shadow_cascade_priority_tests {
    use diting_css::{Color, CssMediaType, Display};
    use diting_dom::{ShadowRootMode, parse_html};
    use diting_html5ever::LocalName;

    fn run_shadow_cascade(
        tree: &diting_dom::DomTree,
        outer_css: &str,
        shadow_sheets: &[(&str, Vec<diting_dom::NodeId>)],
    ) -> crate::SharedStyleMap {
        let vp = (800.0, 600.0);
        let (mut rules, mut kf) =
            diting_css::parse_stylesheet_timed(outer_css, vp, CssMediaType::Screen);
        let mut ranges = Vec::new();
        for (css, roots) in shadow_sheets {
            let (sr_rules, sr_kf) =
                diting_css::parse_stylesheet_timed(css, vp, CssMediaType::Screen);
            let start = rules.len();
            rules.extend(sr_rules);
            let end = rules.len();
            if start < end {
                ranges.push((start, end, roots.clone()));
            }
            kf.extend(sr_kf);
        }
        crate::compute_styles_shadow_scoped_cached_shared(
            tree,
            &rules,
            &kf,
            None,
            &[],
            &ranges,
            None,
            vp,
            Some(1),
        )
    }

    /// W3C CSS Cascade L4 §6.1 / CSS Scoping L1 §3.1:
    /// Verify all 4 combinations of outer-document vs shadow `:host` rules:
    /// 1. outer normal vs inner :host normal         -> outer wins (even with lower specificity!)
    /// 2. outer !important vs inner :host normal     -> outer wins
    /// 3. outer normal vs inner :host !important     -> inner wins
    /// 4. outer !important vs inner :host !important -> inner wins
    #[test]
    fn host_vs_outer_document_cascade_priority_all_four_combos() {
        let tree = parse_html(
            "<html><body>\
               <x-a id='h1' class='host'></x-a>\
               <x-b id='h2' class='host'></x-b>\
               <x-c id='h3' class='host'></x-c>\
               <x-d id='h4' class='host'></x-d>\
             </body></html>",
        );
        let h1 = tree.get_element_by_id("h1").unwrap();
        let h2 = tree.get_element_by_id("h2").unwrap();
        let h3 = tree.get_element_by_id("h3").unwrap();
        let h4 = tree.get_element_by_id("h4").unwrap();
        let sr1 = tree.attach_shadow_root(h1, ShadowRootMode::Open).unwrap();
        let sr2 = tree.attach_shadow_root(h2, ShadowRootMode::Open).unwrap();
        let sr3 = tree.attach_shadow_root(h3, ShadowRootMode::Open).unwrap();
        let sr4 = tree.attach_shadow_root(h4, ShadowRootMode::Open).unwrap();

        let outer_css = "\
            x-a { color: rgb(10, 0, 0); }\
            x-b { color: rgb(20, 0, 0) !important; }\
            x-c { color: rgb(30, 0, 0); }\
            x-d { color: rgb(40, 0, 0) !important; }";
        let styles = run_shadow_cascade(
            &tree,
            outer_css,
            &[
                (":host(.host) { color: rgb(0, 100, 0); }", vec![sr1]),
                (":host(.host) { color: rgb(0, 100, 0); }", vec![sr2]),
                (
                    ":host(.host) { color: rgb(0, 100, 0) !important; }",
                    vec![sr3],
                ),
                (
                    ":host(.host) { color: rgb(0, 100, 0) !important; }",
                    vec![sr4],
                ),
            ],
        );
        assert_eq!(
            styles[&h1].color,
            Some(Color(10, 0, 0, 255)),
            "outer normal (0,0,1) must beat inner :host(.host) normal (0,2,0)"
        );
        assert_eq!(
            styles[&h2].color,
            Some(Color(20, 0, 0, 255)),
            "outer !important must beat inner :host normal"
        );
        assert_eq!(
            styles[&h3].color,
            Some(Color(0, 100, 0, 255)),
            "inner :host !important must beat outer normal"
        );
        assert_eq!(
            styles[&h4].color,
            Some(Color(0, 100, 0, 255)),
            "inner :host !important must beat outer !important"
        );
    }

    /// Nested shadow host cascade parity (e.g., Lit `<todo-app>`'s `.hidden { display: none }`
    /// vs `<todo-footer>`'s `:host { display: block }`, plus all 4 !important combos).
    #[test]
    fn nested_shadow_host_outer_shadow_beats_inner_host_normal_and_inverts_for_important() {
        let tree = parse_html("<html><body><todo-app id='app'></todo-app></body></html>");
        let app = tree.get_element_by_id("app").unwrap();
        let sr_app = tree.attach_shadow_root(app, ShadowRootMode::Open).unwrap();
        let footer = tree.new_plain_html_element(LocalName::from("todo-footer"), false);
        tree.set_attribute_noted(footer, "class", "hidden");
        tree.append_child(sr_app, footer);
        let sr_footer = tree
            .attach_shadow_root(footer, ShadowRootMode::Open)
            .unwrap();

        let styles = run_shadow_cascade(
            &tree,
            "",
            &[
                (
                    ".hidden { display: none; color: rgb(1, 2, 3); background-color: rgb(4, 5, 6) !important; }",
                    vec![sr_app],
                ),
                (
                    ":host { display: block; color: rgb(9, 9, 9) !important; background-color: rgb(8, 8, 8) !important; }",
                    vec![sr_footer],
                ),
            ],
        );
        assert_eq!(
            styles[&footer].display,
            Some(Display::None),
            "outer shadow `.hidden {{ display: none }}` must beat inner `:host {{ display: block }}`"
        );
        assert_eq!(
            styles[&footer].color,
            Some(Color(9, 9, 9, 255)),
            "inner `:host` !important must beat outer shadow normal"
        );
        assert_eq!(
            styles[&footer].background_color,
            Some(Color(8, 8, 8, 255)),
            "inner `:host` !important must beat outer shadow !important"
        );
    }
}
