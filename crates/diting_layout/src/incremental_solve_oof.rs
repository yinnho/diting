//! Out-of-flow child-toggle fast path, inactive `display: none` filtering, and
//! incremental sparse style-override caching for
//! [`crate::incremental_solve::PersistentLayoutSession`].

use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::Arc;

use diting_css::{ComputedStyle, Display as CssDisplay, UsedScrollbar};
use diting_dom::tree::{DIRTY_LAYOUT_MASK, DomTree, NodeId};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::composed::render_children;
use crate::layout_collect::{FlattenedOwners, SubtreeCollectCache};
use crate::layout_solve::SolvedGeometry;
use crate::style_map::side_px;
use crate::style_tree::SharedStyleMap;
use crate::text_run::TextLeaf;

use super::{
    composed_parent_of, find_oof_cb_dom, find_strict_ancestor_in, has_definite_oof_insets,
    is_descendant_of_single, is_flex_or_grid, is_oof_pos, is_opaque_replaced_leaf,
    is_table_display, is_table_tag, parent_of, prune_nested_splice_roots, splice_ancestry_isolated,
    taffy_ancestor_matches,
};

/// Direct child-level toggle for a definite-inset out-of-flow box whose
/// containing block is its live composed parent or ICB (e.g. dropdown
/// `display: none <-> flex`, or React/Vue mount/unmount).
pub(crate) enum OofToggleOp {
    Hide {
        d_dom: NodeId,
        old_tnid: diting_taffy::tree::NodeId,
        parent_tnid: diting_taffy::tree::NodeId,
    },
    Show {
        d_dom: NodeId,
        parent_tnid: diting_taffy::tree::NodeId,
        insert_idx: usize,
    },
}

/// True when `id` is an already-laid-out checkable `<input>` whose attributes
/// and layout CSS did not change (only live `checked`/`indeterminate` flipped).
fn is_pure_live_check_dirty(
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    style_dirty_layout: &FxHashSet<NodeId>,
    pure_live_checks: &[NodeId],
    id: NodeId,
) -> bool {
    !style_dirty_layout.contains(&id)
        && pure_live_checks.contains(&id)
        && dom_to_taffy.get(&id).is_some_and(|&tnid| {
            solved.taffy_tree.children_slice(tnid).is_empty()
                && matches!(
                    solved.taffy_tree.get_node_context(tnid),
                    Some(TextLeaf::Replaced { .. })
                )
        })
}

#[inline(always)]
fn is_svg_element_node(view: &diting_dom::DomReadView<'_>, nid: NodeId) -> bool {
    view.get(nid).is_some_and(|n| {
        n.as_element().is_some_and(|e| {
            let s = e.local.as_str();
            s == "svg" || (s.len() == 3 && s.eq_ignore_ascii_case("svg"))
        })
    })
}

/// Partition `raw_dirty_nodes` into Taffy-layout-affecting `dirty_nodes` vs
/// visual-only repaint roots (`<svg>` internal mutations and pure checkbox/radio
/// live-checked flips), dropping mutations strictly inside already-unboxed
/// `display: none` subtrees.
#[allow(clippy::too_many_arguments)]
pub(crate) fn partition_raw_dirty_nodes(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    style_dirty_layout: &FxHashSet<NodeId>,
    pure_live_checks: &[NodeId],
    raw_dirty_nodes: Vec<NodeId>,
    root_id: NodeId,
) -> (Vec<NodeId>, Vec<NodeId>) {
    if raw_dirty_nodes.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let view = tree.read_view();
    let has_shadows = view.has_shadow_roots() && tree.subtree_has_shadow_roots(root_id);
    let cap = view.node_slot_count().saturating_add(16);
    let use_memo = raw_dirty_nodes.len() > 2;
    let has_pure_checks = !pure_live_checks.is_empty();
    let mut svg_memo: FxHashMap<NodeId, Option<NodeId>> = FxHashMap::default();
    let mut inactive_dn_memo: FxHashMap<NodeId, bool> = FxHashMap::default();
    let mut svg_trail: Vec<(NodeId, bool)> = Vec::new();
    let mut dn_trail: Vec<NodeId> = Vec::new();
    let mut dirty_nodes = Vec::with_capacity(raw_dirty_nodes.len());
    let mut visual_only_roots = Vec::new();

    for d in raw_dirty_nodes {
        // 1. Outermost live `<svg>` strict ancestor check: check interned `svg`
        // tag BEFORE hashing `dom_to_taffy`, and record `is_live_svg` in `svg_trail`
        // so downward memo propagation does zero redundant lookups.
        let svg_anc = {
            svg_trail.clear();
            let mut cur = view.get(d).and_then(|n| n.parent);
            let mut found = None;
            let mut tail_res: Option<Option<NodeId>> = None;
            for _ in 0..cap {
                let Some(anc) = cur else { break };
                if use_memo && let Some(&cached) = svg_memo.get(&anc) {
                    tail_res = Some(cached);
                    break;
                }
                let is_live_svg =
                    is_svg_element_node(&view, anc) && dom_to_taffy.contains_key(&anc);
                if is_live_svg {
                    found = Some(anc);
                }
                if use_memo {
                    svg_trail.push((anc, is_live_svg));
                }
                if anc == root_id {
                    break;
                }
                cur = view.get(anc).and_then(|n| n.parent);
            }
            let outermost = match tail_res {
                Some(Some(outer)) => Some(outer),
                _ => found,
            };
            if use_memo && !svg_trail.is_empty() {
                let mut running = tail_res.flatten();
                for &(anc, is_live_svg) in svg_trail.iter().rev() {
                    if running.is_none() && is_live_svg {
                        running = Some(anc);
                    }
                    svg_memo.insert(anc, running);
                }
            }
            outermost
        };

        if let Some(svg_anc) = svg_anc {
            if !visual_only_roots.contains(&svg_anc) {
                visual_only_roots.push(svg_anc);
            }
            continue;
        }
        if has_pure_checks
            && is_pure_live_check_dirty(
                solved,
                dom_to_taffy,
                style_dirty_layout,
                pure_live_checks,
                d,
            )
        {
            if !visual_only_roots.contains(&d) {
                visual_only_roots.push(d);
            }
            continue;
        }

        // 2. Inactive `display: none` subtree check (single-view + memoized).
        let inactive_dn = if dom_to_taffy.contains_key(&d) || solved.flattened.contains_key(&d) {
            false
        } else {
            dn_trail.clear();
            let mut cur = Some(d);
            let mut res = false;
            for _ in 0..cap {
                let Some(c) = cur else { break };
                if use_memo && let Some(&cached) = inactive_dn_memo.get(&c) {
                    res = cached;
                    break;
                }
                if dom_to_taffy.contains_key(&c) || solved.flattened.contains_key(&c) {
                    res = false;
                    if use_memo {
                        inactive_dn_memo.insert(c, false);
                    }
                    break;
                }
                if use_memo {
                    dn_trail.push(c);
                }
                if styles
                    .get(&c)
                    .is_some_and(|s| s.display == Some(CssDisplay::None))
                {
                    res = true;
                    break;
                }
                if c == root_id {
                    break;
                }
                cur = if has_shadows {
                    view.composed_parent(c)
                } else {
                    view.get(c).and_then(|n| n.parent)
                };
            }
            if use_memo {
                for &c in &dn_trail {
                    inactive_dn_memo.insert(c, res);
                }
            }
            res
        };
        if !inactive_dn {
            dirty_nodes.push(d);
        }
    }
    (dirty_nodes, visual_only_roots)
}

fn block_siblings_could_collapse_around(
    tree: &DomTree,
    styles: &SharedStyleMap,
    p_children: &[NodeId],
    d_pos: usize,
) -> bool {
    let view = tree.read_view();
    let is_rendered = |sib: NodeId| -> bool {
        let Some(n) = view.get(sib) else {
            return false;
        };
        if n.is_element() {
            styles
                .get(&sib)
                .is_none_or(|s| s.display != Some(CssDisplay::None))
        } else {
            n.text_content_of_text_node()
                .is_some_and(|t| !t.trim().is_empty())
        }
    };
    let next = p_children[d_pos + 1..]
        .iter()
        .copied()
        .find(|&s| is_rendered(s));
    let Some(next_id) = next else {
        return false;
    };
    let prev = p_children[..d_pos]
        .iter()
        .rev()
        .copied()
        .find(|&s| is_rendered(s));
    let Some(prev_id) = prev else {
        return false;
    };
    let (Some(sp), Some(sn)) = (styles.get(&prev_id), styles.get(&next_id)) else {
        return true;
    };
    let is_inflow_block = |s: &ComputedStyle| {
        matches!(s.display, Some(CssDisplay::Block) | None)
            && !is_oof_pos(s)
            && s.float_side.is_none()
    };
    if !is_inflow_block(sp) || !is_inflow_block(sn) {
        return false;
    }
    let nz_px =
        |l: Option<diting_css::Length>| matches!(l, Some(diting_css::Length::Px(v)) if v != 0.0);
    nz_px(sp.margin.bottom) || nz_px(sn.margin.top)
}

fn gather_children(tree: &DomTree, parent: NodeId, has_shadows: bool) -> Vec<NodeId> {
    if has_shadows {
        render_children(tree, parent)
    } else {
        let view = tree.read_view();
        let mut kids = Vec::new();
        let mut c = view.get(parent).and_then(|n| n.first_child);
        while let Some(cid) = c {
            kids.push(cid);
            c = view.get(cid).and_then(|cn| cn.next_sibling);
        }
        kids
    }
}

/// Detect whether `dirty_nodes` (plus optional `removed_nodes`) consists
/// exclusively of one or more definite-inset out-of-flow child toggles
/// (`display: none <-> visible`, or direct `appendChild` / `removeChild` under
/// a clean CB parent) so we can insert/remove ONLY those OOF children without
/// rebuilding their parent or re-running local OOF harvest.
#[allow(clippy::too_many_arguments)]
pub(crate) fn detect_oof_child_toggles(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    dirty_nodes: &[NodeId],
    style_dirty_layout: &FxHashSet<NodeId>,
    removed_nodes: &[NodeId],
    root_id: NodeId,
) -> Option<Vec<OofToggleOp>> {
    if dirty_nodes.is_empty() && removed_nodes.is_empty() {
        return None;
    }
    let has_shadows = tree.subtree_has_shadow_roots(root_id);
    let mut cand_roots: Vec<NodeId> = Vec::new();
    let mut removed_oof_roots: Vec<(
        NodeId,
        diting_taffy::tree::NodeId,
        diting_taffy::tree::NodeId,
    )> = Vec::new();
    let mut allowed_clean_parents: FxHashSet<NodeId> = FxHashSet::default();

    // 1. Removed nodes: allow only when every removed Taffy/flattened box lies
    //    inside one or more unmounted non-static_pos OOF children of a live parent.
    if !removed_nodes.is_empty() {
        let removed_tnids: FxHashSet<diting_taffy::tree::NodeId> = removed_nodes
            .iter()
            .filter_map(|r| dom_to_taffy.get(r).copied())
            .collect();
        for &rm in removed_nodes {
            if let Some(&t) = dom_to_taffy.get(&rm)
                && let Some(pt) = solved.taffy_tree.parent(t)
                && !removed_tnids.contains(&pt)
            {
                if solved.static_pos.contains_key(&rm)
                    || !solved
                        .taffy_tree
                        .style(t)
                        .is_ok_and(|ts| ts.position == diting_taffy::style::Position::Absolute)
                {
                    return None;
                }
                removed_oof_roots.push((rm, t, pt));
                if let Some(&p_dom) = solved.node_map.get(&pt) {
                    allowed_clean_parents.insert(p_dom);
                }
            }
        }
        if removed_oof_roots.is_empty() {
            return None;
        }
        let rm_root_tnids: FxHashSet<diting_taffy::tree::NodeId> =
            removed_oof_roots.iter().map(|&(_, t, _)| t).collect();
        for &rm in removed_nodes {
            if let Some(&t) = dom_to_taffy.get(&rm)
                && !taffy_ancestor_matches(&solved.taffy_tree, Some(t), |a| {
                    rm_root_tnids.contains(&a)
                })
            {
                return None;
            }
            if let Some(kids) = solved.flattened.get(&rm)
                && !kids.iter().all(|&k| {
                    taffy_ancestor_matches(&solved.taffy_tree, Some(k), |a| {
                        rm_root_tnids.contains(&a)
                    })
                })
            {
                return None;
            }
        }
    }

    for &d in dirty_nodes {
        if d == root_id {
            return None;
        }
        let st = styles.get(&d)?;
        let is_hide = st.display == Some(CssDisplay::None)
            && dom_to_taffy.get(&d).is_some_and(|&t| {
                !solved.static_pos.contains_key(&d)
                    && solved
                        .taffy_tree
                        .style(t)
                        .is_ok_and(|ts| ts.position == diting_taffy::style::Position::Absolute)
            });
        let is_show = st.display != Some(CssDisplay::None)
            && !st.display_contents
            && is_oof_pos(st)
            && has_definite_oof_insets(st)
            && !dom_to_taffy.contains_key(&d)
            && !solved.flattened.contains_key(&d);
        if is_hide || is_show {
            cand_roots.push(d);
        }
    }
    if cand_roots.is_empty() && removed_oof_roots.is_empty() {
        return None;
    }
    prune_nested_splice_roots(tree, &mut cand_roots, root_id);
    for &d in &cand_roots {
        let p = if has_shadows {
            composed_parent_of(tree, d)
        } else {
            parent_of(tree, d)
        };
        if let Some(p_dom) = p {
            allowed_clean_parents.insert(p_dom);
        }
    }
    let has_icb_removed_oof = removed_oof_roots.iter().any(|&(_, _, pt)| pt == icb_node);
    let cand_set: FxHashSet<NodeId> = cand_roots.iter().copied().collect();
    let mut dirty_clean_parents: FxHashSet<NodeId> = FxHashSet::default();
    for &d in dirty_nodes {
        if cand_set.contains(&d) || find_strict_ancestor_in(tree, d, &cand_set, root_id).is_some() {
            continue;
        }
        if (allowed_clean_parents.contains(&d)
            || (has_icb_removed_oof && dirty_clean_parents.is_empty()))
            && !style_dirty_layout.contains(&d)
            && dom_to_taffy.contains_key(&d)
        {
            if !allowed_clean_parents.contains(&d) {
                let &pt = dom_to_taffy.get(&d)?;
                if solved
                    .taffy_tree
                    .children_slice(pt)
                    .iter()
                    .any(|k| solved.run_wrappers.contains(k))
                {
                    return None;
                }
            }
            dirty_clean_parents.insert(d);
        } else {
            return None;
        }
    }

    let mut ops = Vec::with_capacity(cand_roots.len() + removed_oof_roots.len());
    let mut used_parents: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
    let removed_tnid_set: FxHashSet<diting_taffy::tree::NodeId> =
        removed_oof_roots.iter().map(|&(_, t, _)| t).collect();

    // Validate clean parents that were only DOM-dirty due to `appendChild` /
    // `removeChild` of a direct OOF child (React/Vue conditional mount/unmount).
    for &p in &dirty_clean_parents {
        let &p_tnid = dom_to_taffy.get(&p)?;
        let p_taffy_kids = solved.taffy_tree.children_slice(p_tnid);
        let p_children = gather_children(tree, p, has_shadows);
        let mut last_pos: Option<usize> = None;
        let view = tree.read_view();
        for &cid in &p_children {
            if cand_set.contains(&cid) {
                continue;
            }
            let Some(cn) = view.get(cid) else { continue };
            if !cn.is_element() {
                if (tree.dirty_bits(cid) & DIRTY_LAYOUT_MASK) != 0 {
                    return None;
                }
                continue;
            }
            if styles
                .get(&cid)
                .is_some_and(|s| s.display == Some(CssDisplay::None))
            {
                if dom_to_taffy.contains_key(&cid) || solved.flattened.contains_key(&cid) {
                    return None;
                }
                continue;
            }
            if let Some(&ct) = dom_to_taffy.get(&cid) {
                if solved.taffy_tree.parent(ct) == Some(p_tnid) {
                    let pos = p_taffy_kids.iter().position(|&k| k == ct)?;
                    if last_pos.is_some_and(|lp| pos <= lp) {
                        return None;
                    }
                    last_pos = Some(pos);
                }
            } else if !solved.flattened.contains_key(&cid) {
                return None;
            }
        }
    }

    for (rm_dom, old_tnid, p_tnid) in removed_oof_roots {
        if !used_parents.insert(p_tnid) || solved.run_wrappers.contains(&p_tnid) {
            return None;
        }
        if p_tnid != icb_node {
            let &p_dom = solved.node_map.get(&p_tnid)?;
            if p_dom == root_id || solved.flattened.contains_key(&p_dom) {
                return None;
            }
            let p_st = styles.get(&p_dom)?;
            if is_table_display(p_st.display)
                || !splice_ancestry_isolated(tree, styles, solved, p_dom, root_id)
            {
                return None;
            }
            let p_taffy_st = solved.taffy_tree.style(p_tnid).ok()?;
            if crate::text_run::is_alignment_promote(p_taffy_st, p_st) {
                return None;
            }
            let p_taffy_kids = solved.taffy_tree.children_slice(p_tnid);
            let old_pos = p_taffy_kids.iter().position(|&k| k == old_tnid)?;
            if p_taffy_kids.iter().any(|k| solved.run_wrappers.contains(k))
                && p_taffy_kids[old_pos + 1..]
                    .iter()
                    .any(|k| !removed_tnid_set.contains(k))
            {
                return None;
            }
            if !is_flex_or_grid(p_st) && old_pos > 0 && old_pos + 1 < p_taffy_kids.len() {
                return None;
            }
        }
        for &oof_dom in solved.static_pos.keys() {
            if let Some(&ot) = dom_to_taffy.get(&oof_dom)
                && taffy_ancestor_matches(&solved.taffy_tree, Some(ot), |a| a == old_tnid)
            {
                return None;
            }
        }
        ops.push(OofToggleOp::Hide {
            d_dom: rm_dom,
            old_tnid,
            parent_tnid: p_tnid,
        });
    }

    for d in cand_roots {
        let st = styles.get(&d)?;
        let p = if has_shadows {
            composed_parent_of(tree, d)?
        } else {
            parent_of(tree, d)?
        };
        let cb_dom_opt = find_oof_cb_dom(tree, styles, d, root_id);
        let is_icb_oof = (st.display == Some(CssDisplay::None)
            && dom_to_taffy
                .get(&d)
                .is_some_and(|&t| solved.taffy_tree.parent(t) == Some(icb_node)))
            || (st.display != Some(CssDisplay::None) && cb_dom_opt.is_none());

        if is_icb_oof {
            if let Some(&p_t) = dom_to_taffy.get(&p) {
                let p_kids_t = solved.taffy_tree.children_slice(p_t);
                if p_kids_t.iter().any(|k| solved.run_wrappers.contains(k)) {
                    return None;
                }
                if styles.get(&p).is_some_and(|ps| !is_flex_or_grid(ps)) {
                    let p_children = gather_children(tree, p, has_shadows);
                    let d_pos = p_children.iter().position(|&c| c == d)?;
                    if block_siblings_could_collapse_around(tree, styles, &p_children, d_pos) {
                        return None;
                    }
                }
            }
            if st.display == Some(CssDisplay::None) {
                let &old_tnid = dom_to_taffy.get(&d)?;
                if solved.taffy_tree.parent(old_tnid) != Some(icb_node) {
                    return None;
                }
                for &oof_dom in solved.static_pos.keys() {
                    if oof_dom == d || is_descendant_of_single(tree, oof_dom, d, root_id) {
                        return None;
                    }
                }
                ops.push(OofToggleOp::Hide {
                    d_dom: d,
                    old_tnid,
                    parent_tnid: icb_node,
                });
            } else {
                let icb_kids = solved.taffy_tree.children_slice(icb_node);
                let insert_idx =
                    find_icb_oof_insert_idx(tree, &solved.node_map, icb_kids, d, root_id)?;
                ops.push(OofToggleOp::Show {
                    d_dom: d,
                    parent_tnid: icb_node,
                    insert_idx,
                });
            }
            continue;
        }

        let ancestor_cb = if st.display == Some(CssDisplay::None) {
            dom_to_taffy
                .get(&d)
                .and_then(|&t| solved.taffy_tree.parent(t))
                .and_then(|pt| solved.node_map.get(&pt).copied())
                .filter(|&cb| cb != p)
        } else {
            cb_dom_opt.filter(|&cb| cb != p)
        };
        if let Some(cb_dom) = ancestor_cb {
            let op = crate::incremental_solve::ext::oof_simplified::try_ancestor_cb_oof_toggle(
                tree,
                styles,
                solved,
                dom_to_taffy,
                &mut used_parents,
                d,
                p,
                cb_dom,
                st,
                root_id,
            )?;
            ops.push(op);
            continue;
        }

        if p == root_id
            || solved.flattened.contains_key(&p)
            || is_opaque_replaced_leaf(tree, p)
            || tree
                .with_node(p, |n| {
                    n.as_element()
                        .is_some_and(|e| is_table_tag(e.local.as_str()))
                })
                .unwrap_or(false)
        {
            return None;
        }
        let &p_tnid = dom_to_taffy.get(&p)?;
        if !used_parents.insert(p_tnid) || solved.run_wrappers.contains(&p_tnid) {
            return None;
        }
        let p_st = styles.get(&p)?;
        if is_table_display(p_st.display) {
            return None;
        }
        let p_taffy_st = solved.taffy_tree.style(p_tnid).ok()?;
        if crate::text_run::is_alignment_promote(p_taffy_st, p_st) {
            return None;
        }
        if !splice_ancestry_isolated(tree, styles, solved, p, root_id) {
            return None;
        }
        for &bar_dom in solved.used_scrollbars.keys() {
            if bar_dom != root_id
                && (bar_dom == p
                    || is_descendant_of_single(tree, bar_dom, p, root_id)
                    || is_descendant_of_single(tree, p, bar_dom, root_id))
            {
                return None;
            }
        }

        let p_children = gather_children(tree, p, has_shadows);
        let d_pos = p_children.iter().position(|&c| c == d)?;
        for &sib in &p_children {
            if styles.get(&sib).is_some_and(|s| s.float_side.is_some()) {
                return None;
            }
        }
        let p_taffy_kids = solved.taffy_tree.children_slice(p_tnid);
        let p_has_run_wrapper = p_taffy_kids.iter().any(|k| solved.run_wrappers.contains(k));
        let is_block_p = !is_flex_or_grid(p_st);
        if p_has_run_wrapper {
            let view = tree.read_view();
            for &sib in &p_children[d_pos + 1..] {
                let Some(n) = view.get(sib) else { continue };
                if n.is_element() {
                    if styles
                        .get(&sib)
                        .is_none_or(|s| s.display != Some(CssDisplay::None))
                    {
                        return None;
                    }
                } else if n
                    .text_content_of_text_node()
                    .is_some_and(|t| !t.trim().is_empty())
                {
                    return None;
                }
            }
        } else if is_block_p
            && block_siblings_could_collapse_around(tree, styles, &p_children, d_pos)
        {
            return None;
        }

        if st.display == Some(CssDisplay::None) {
            let &old_tnid = dom_to_taffy.get(&d)?;
            if solved.taffy_tree.parent(old_tnid) != Some(p_tnid) {
                return None;
            }
            for &oof_dom in solved.static_pos.keys() {
                if oof_dom == d || is_descendant_of_single(tree, oof_dom, d, root_id) {
                    return None;
                }
            }
            ops.push(OofToggleOp::Hide {
                d_dom: d,
                old_tnid,
                parent_tnid: p_tnid,
            });
        } else {
            if cb_dom_opt != Some(p) {
                return None;
            }
            let mut insert_idx = 0usize;
            while insert_idx < p_taffy_kids.len()
                && matches!(
                    solved.taffy_tree.get_node_context(p_taffy_kids[insert_idx]),
                    Some(TextLeaf::Pseudo { before: true, .. })
                )
            {
                insert_idx += 1;
            }
            if p_has_run_wrapper {
                for (i, &k) in p_taffy_kids.iter().enumerate() {
                    if solved.run_wrappers.contains(&k) {
                        insert_idx = insert_idx.max(i + 1);
                    }
                }
            }
            for &sib in &p_children[..d_pos] {
                if let Some(&stnid) = dom_to_taffy.get(&sib)
                    && let Some(pos) = p_taffy_kids.iter().position(|&k| k == stnid)
                {
                    insert_idx = insert_idx.max(pos + 1);
                }
            }
            ops.push(OofToggleOp::Show {
                d_dom: d,
                parent_tnid: p_tnid,
                insert_idx,
            });
        }
    }
    Some(ops)
}

/// Find the exact composed pre-order insertion index for a newly shown
/// ICB-parented OOF element `d` among `icb_kids` (`icb_kids[0]` is `root_node`,
/// `icb_kids[1..]` are existing ICB OOFs in composed pre-order).
pub(crate) fn find_icb_oof_insert_idx(
    tree: &DomTree,
    node_map: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    icb_kids: &[diting_taffy::tree::NodeId],
    d: NodeId,
    root_id: NodeId,
) -> Option<usize> {
    if icb_kids.is_empty() {
        return None;
    }
    if icb_kids.len() == 1 {
        return Some(1);
    }
    for (idx, &kid) in icb_kids.iter().enumerate().skip(1) {
        let &kid_dom = node_map.get(&kid)?;
        if crate::solve_fixup::composed_preorder_cmp(tree, d, kid_dom, root_id)? == Ordering::Less {
            return Some(idx);
        }
    }
    Some(icb_kids.len())
}

/// Run local static-position planning/harvest, OOF reparent slot swaps,
/// subset reparenting, warm-cache Taffy solve, and post-solve static-position
/// application for `try_incremental_solve`. Returns `Some(ran_local_harvest)`.
///
/// When `in_place_oof_shows` is non-empty (every spliced op was a pure
/// definite-inset `OofHide`/`OofShow` whose containing block supports in-place
/// OOF positioning) and no local `static_pos` or nested OOF reparenting is
/// needed, lays out and rounds ONLY the newly shown OOF subtrees via
/// [`crate::flow_tree::FlowTree::compute_oof_children_in_place_with_block_measure`],
/// skipping full-tree `re_solve_taffy` and preserving every ancestor cache.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_incremental_taffy_solve(
    tree: &DomTree,
    styles: &SharedStyleMap,
    fonts: &crate::text::FontBook,
    solved_mut: &mut SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    local_node_map: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    reparent_slot_swaps: &[(
        NodeId,
        diting_taffy::tree::NodeId,
        diting_taffy::tree::NodeId,
    )],
    new_icb_oofs: &[NodeId],
    reparent_roots: &[NodeId],
    in_place_oof_shows: &[(
        diting_taffy::tree::NodeId,
        diting_taffy::tree::NodeId,
        usize,
    )],
    icb_node: diting_taffy::tree::NodeId,
    root_id: NodeId,
    viewport: (f32, f32),
    dirty_taffy: &mut FxHashSet<diting_taffy::tree::NodeId>,
) -> Option<bool> {
    let available = diting_taffy::prelude::Size {
        width: diting_taffy::prelude::AvailableSpace::Definite(viewport.0),
        height: diting_taffy::prelude::AvailableSpace::MaxContent,
    };
    let mut ran_local_harvest = false;
    let mut in_place_tried_reparent = false;
    let (pre_fl, post_static_entries) = if local_node_map.is_empty() {
        (None, Vec::new())
    } else {
        match crate::solve_fixup::plan_static_positions(
            tree,
            styles,
            &solved_mut.taffy_tree,
            &solved_mut.node_map,
            local_node_map,
            Some(dom_to_taffy),
            icb_node,
        ) {
            crate::solve_fixup::StaticHarvestPlan::NoneNeeded => {
                if !in_place_oof_shows.is_empty() && reparent_slot_swaps.is_empty() {
                    let did_reparent = crate::solve_fixup::reparent_out_of_flow_subset(
                        tree,
                        styles,
                        &mut solved_mut.taffy_tree,
                        &solved_mut.node_map,
                        local_node_map,
                        Some(dom_to_taffy),
                        icb_node,
                        reparent_roots,
                    );
                    in_place_tried_reparent = true;
                    if !did_reparent {
                        crate::float_lines::reset();
                        if solved_mut
                            .taffy_tree
                            .compute_oof_children_in_place_with_block_measure(
                                icb_node,
                                viewport.0,
                                in_place_oof_shows,
                                |inputs, id, ctx, style, block| {
                                    crate::float_lines::measure_node(
                                        fonts, inputs, id, ctx, style, block,
                                    )
                                },
                            )
                            .ok()?
                        {
                            let delta_fl = crate::float_lines::take_slots();
                            if !delta_fl.is_empty() {
                                let fl = Rc::make_mut(&mut solved_mut.float_lines);
                                for (&t, slots) in delta_fl.iter() {
                                    fl.insert(t, slots.clone());
                                }
                            }
                            return Some(false);
                        }
                    }
                    // Fallback: an unclaimed OOF bubbled or a nested OOF reparented.
                    // Mark the affected CB parents dirty so `re_solve_taffy` runs cleanly.
                    for &(parent_tnid, _, _) in in_place_oof_shows {
                        let _ = solved_mut.taffy_tree.mark_dirty_node(parent_tnid);
                        solved_mut.taffy_tree.invalidate_round_subtree(parent_tnid);
                    }
                }
                (None, Vec::new())
            }
            crate::solve_fixup::StaticHarvestPlan::PostSolve(entries) => {
                for &(parent_tnid, _, _) in in_place_oof_shows {
                    let _ = solved_mut.taffy_tree.mark_dirty_node(parent_tnid);
                    solved_mut.taffy_tree.invalidate_round_subtree(parent_tnid);
                }
                (None, entries)
            }
            crate::solve_fixup::StaticHarvestPlan::NeedsPreSolve(needs_static) => {
                for &(parent_tnid, _, _) in in_place_oof_shows {
                    let _ = solved_mut.taffy_tree.mark_dirty_node(parent_tnid);
                    solved_mut.taffy_tree.invalidate_round_subtree(parent_tnid);
                }
                crate::float_lines::reset();
                let ran = crate::solve_fixup::harvest_needs_static_into(
                    tree,
                    styles,
                    fonts,
                    &mut solved_mut.taffy_tree,
                    &solved_mut.node_map,
                    Some(dom_to_taffy),
                    icb_node,
                    available,
                    &needs_static,
                    &mut solved_mut.static_pos,
                );
                ran_local_harvest = ran;
                (ran.then(crate::float_lines::take_slots), Vec::new())
            }
        }
    };
    for &(oof_dom, old_oof_tnid, cb_tnid) in reparent_slot_swaps {
        if let Some(&new_oof_tnid) = dom_to_taffy.get(&oof_dom)
            && new_oof_tnid != old_oof_tnid
        {
            let old_idx = solved_mut
                .taffy_tree
                .children_slice(cb_tnid)
                .iter()
                .position(|&c| c == old_oof_tnid)?;
            solved_mut
                .taffy_tree
                .replace_child_at(cb_tnid, old_idx, new_oof_tnid)
                .ok()?;
            solved_mut.taffy_tree.recycle_subtree(old_oof_tnid);
            super::mark_taffy_ancestors(&solved_mut.taffy_tree, cb_tnid, dirty_taffy);
            super::mark_taffy_ancestors(&solved_mut.taffy_tree, new_oof_tnid, dirty_taffy);
        } else {
            solved_mut.taffy_tree.recycle_subtree(old_oof_tnid);
            super::mark_taffy_ancestors(&solved_mut.taffy_tree, cb_tnid, dirty_taffy);
        }
    }
    if !new_icb_oofs.is_empty()
        && !crate::incremental_solve::ext::attach_new_icb_oofs(
            tree,
            solved_mut,
            dom_to_taffy,
            icb_node,
            root_id,
            reparent_slot_swaps,
            new_icb_oofs,
            dirty_taffy,
        )
    {
        return None;
    }
    let did_reparent = !new_icb_oofs.is_empty()
        || if !local_node_map.is_empty() && !in_place_tried_reparent {
            crate::solve_fixup::reparent_out_of_flow_subset(
                tree,
                styles,
                &mut solved_mut.taffy_tree,
                &solved_mut.node_map,
                local_node_map,
                Some(dom_to_taffy),
                icb_node,
                reparent_roots,
            )
        } else {
            in_place_tried_reparent
        };
    let delta_fl = if ran_local_harvest && reparent_slot_swaps.is_empty() && !did_reparent {
        None
    } else {
        crate::float_lines::reset();
        crate::solve_fixup::re_solve_taffy(&mut solved_mut.taffy_tree, fonts, icb_node, available)
            .ok()?;
        Some(crate::float_lines::take_slots())
    };
    if !post_static_entries.is_empty() {
        crate::solve_fixup::apply_post_solve_static_positions(
            styles,
            &solved_mut.taffy_tree,
            &solved_mut.node_map,
            icb_node,
            &post_static_entries,
            &mut solved_mut.static_pos,
        );
    }
    if pre_fl.as_ref().is_some_and(|m| !m.is_empty())
        || delta_fl.as_ref().is_some_and(|m| !m.is_empty())
    {
        let fl = Rc::make_mut(&mut solved_mut.float_lines);
        if let Some(pre) = pre_fl {
            for (&t, slots) in pre.iter() {
                fl.insert(t, slots.clone());
            }
        }
        if let Some(delta) = delta_fl {
            for (&t, slots) in delta.iter() {
                fl.insert(t, slots.clone());
            }
        }
    }
    Some(ran_local_harvest)
}

/// Purge all side-map entries (`node_map`, `dom_to_taffy`, `flattened`,
/// `static_pos`, `baseline_shifts`, `run_wrappers`, `collect_cache`,
/// `text_src`, `float_lines`) for the Taffy subtree rooted at `root_tnid`.
pub(crate) fn purge_taffy_subtree_side_maps(
    solved: &mut SolvedGeometry,
    dom_to_taffy: &mut FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    collect_cache: &mut SubtreeCollectCache,
    stale_cands: &mut Vec<NodeId>,
    root_tnid: diting_taffy::tree::NodeId,
) {
    let old_nodes = super::collect_taffy_subtree(&solved.taffy_tree, root_tnid);
    let mut old_text_src =
        (!solved.text_src.is_empty()).then(|| Rc::make_mut(&mut solved.text_src));
    let mut old_float_lines =
        (!solved.float_lines.is_empty()).then(|| Rc::make_mut(&mut solved.float_lines));
    let has_flattened = !solved.flattened.is_empty();
    let has_static_pos = !solved.static_pos.is_empty();
    let has_collapsed = !solved.collapsed_edges.is_empty();
    let has_images = !solved.images.is_empty();
    let has_baseline_shifts = !solved.baseline_shifts.is_empty();
    let has_run_wrappers = !solved.run_wrappers.is_empty();
    if has_flattened && !collect_cache.flattened_index_ready {
        let old_set: FxHashSet<diting_taffy::tree::NodeId> = old_nodes.iter().copied().collect();
        let stale_owners: Vec<NodeId> = solved
            .flattened
            .iter()
            .filter_map(|(&dom, kids)| kids.iter().any(|k| old_set.contains(k)).then_some(dom))
            .collect();
        for owner_dom in stale_owners {
            solved.flattened.remove(&owner_dom);
            stale_cands.push(owner_dom);
        }
    }
    let mut flat_owner_vec: Vec<NodeId> = Vec::new();
    for old_t in old_nodes {
        // Purge flattened inline wrappers (e.g. `<span>` moved into a
        // `display: none` parent or hidden shadow `<slot>`) whose hoisted word
        // leaves lived inside `old_t` and are absent from `solved.node_map`.
        if has_flattened
            && collect_cache.flattened_index_ready
            && let Some(owners) = collect_cache.kid_to_flattened.get(&old_t)
        {
            let mut owner_buf = [NodeId::new(0); 2];
            let owners_slice: &[NodeId] = match owners {
                FlattenedOwners::One(a) => {
                    owner_buf[0] = *a;
                    &owner_buf[..1]
                }
                FlattenedOwners::Two(a, b) => {
                    owner_buf[0] = *a;
                    owner_buf[1] = *b;
                    &owner_buf[..2]
                }
                FlattenedOwners::Many(v) => {
                    flat_owner_vec.clear();
                    flat_owner_vec.extend_from_slice(v);
                    &flat_owner_vec
                }
            };
            for &owner_dom in owners_slice {
                stale_cands.push(owner_dom);
                if let Some(old_kids) = solved.flattened.remove(&owner_dom) {
                    collect_cache.unregister_flattened(owner_dom, &old_kids);
                }
            }
        }
        if let Some(old_dom) = solved.node_map.remove(&old_t) {
            if dom_to_taffy.get(&old_dom) == Some(&old_t) {
                dom_to_taffy.remove(&old_dom);
            }
            stale_cands.push(old_dom);
            if has_flattened && let Some(old_kids) = solved.flattened.remove(&old_dom) {
                collect_cache.unregister_flattened(old_dom, &old_kids);
            }
            if has_static_pos {
                solved.static_pos.remove(&old_dom);
            }
            if has_collapsed {
                solved.collapsed_edges.remove(&old_dom);
            }
            if has_images {
                solved.images.remove(&old_dom);
            }
        }
        if has_baseline_shifts {
            solved.baseline_shifts.remove(&old_t);
        }
        if has_run_wrappers {
            solved.run_wrappers.remove(&old_t);
        }
        collect_cache.remove(old_t);
        if let Some(ref mut ts) = old_text_src {
            ts.remove(&old_t);
        }
        if let Some(ref mut fl) = old_float_lines {
            fl.remove(&old_t);
        }
    }
}

fn compute_pseudo_overflow_extent(
    solved: &SolvedGeometry,
    base: &ComputedStyle,
    tnid: diting_taffy::tree::NodeId,
    bar: Option<UsedScrollbar>,
) -> Option<[f32; 2]> {
    let (mut mr, mut mb, mut found) = (0.0f32, 0.0f32, false);
    for &c in solved.taffy_tree.children_slice(tnid) {
        if matches!(
            solved.taffy_tree.get_node_context(c),
            Some(TextLeaf::Pseudo { .. })
        ) && let Ok(cl) = solved.taffy_tree.layout(c)
        {
            (mr, mb, found) = (
                mr.max(cl.location.x + cl.size.width),
                mb.max(cl.location.y + cl.size.height),
                true,
            );
        }
    }
    if !found {
        return None;
    }
    let (bl, bt) = if base.border_style.is_some() {
        (
            side_px(base.border_width.left),
            side_px(base.border_width.top),
        )
    } else {
        (0.0, 0.0)
    };
    let u = bar.or(base.used_scrollbar).unwrap_or_default();
    Some([(mr - bl - u.left).max(0.0), (mb - bt - u.top).max(0.0)])
}

#[inline]
fn scrollbar_dedup_key(bar: Option<UsedScrollbar>) -> Option<([u32; 5], u8)> {
    bar.map(|u| {
        (
            [
                u.left.to_bits(),
                u.right.to_bits(),
                u.top.to_bits(),
                u.bottom.to_bits(),
                u.thickness.to_bits(),
            ],
            u8::from(u.vertical) | (u8::from(u.horizontal) << 1),
        )
    })
}

type OverrideDedupKey = (usize, Option<([u32; 5], u8)>, Option<[u32; 2]>);

/// Compute a fresh sparse style-override map (`used_scrollbars` +
/// `::before`/`::after` `overflow_extent`) without scanning `node_map`,
/// deduplicating identical `(base_arc, used_scrollbar, overflow_extent)`
/// outputs so hundreds of shared pseudo hosts reuse one `Arc<ComputedStyle>`.
pub(crate) fn compute_style_overrides(
    solved: Option<&SolvedGeometry>,
    shared: &SharedStyleMap,
    pseudo_nodes: &FxHashSet<NodeId>,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
) -> FxHashMap<NodeId, Arc<ComputedStyle>> {
    let Some(solved) = solved else {
        return FxHashMap::default();
    };
    let mut out = FxHashMap::default();
    let mut dedup: FxHashMap<OverrideDedupKey, Arc<ComputedStyle>> = FxHashMap::default();
    let mut insert_one = |dom_id: NodeId, bar: Option<UsedScrollbar>, ext: Option<[f32; 2]>| {
        let Some(base) = shared.get(&dom_id) else {
            return;
        };
        let ext_bits = ext.map(|[w, h]| [w.to_bits(), h.to_bits()]);
        let key = (
            Arc::as_ptr(base) as usize,
            scrollbar_dedup_key(bar),
            ext_bits,
        );
        if let Some(hit) = dedup.get(&key) {
            out.insert(dom_id, Arc::clone(hit));
            return;
        }
        let mut c = (**base).clone();
        if let Some(u) = bar {
            c.used_scrollbar = Some(u);
        }
        if let Some(e) = ext
            && let Some(pp) = c.pseudos.as_mut()
        {
            pp.overflow_extent = Some(e);
        }
        let arc = Arc::new(c);
        dedup.insert(key, Arc::clone(&arc));
        out.insert(dom_id, arc);
    };
    for (&id, &u) in &solved.used_scrollbars {
        let ext = if pseudo_nodes.contains(&id)
            && let Some(&tnid) = dom_to_taffy.get(&id)
            && let Some(base) = shared.get(&id).filter(|s| s.pseudos.is_some())
        {
            compute_pseudo_overflow_extent(solved, base, tnid, Some(u))
        } else {
            None
        };
        insert_one(id, Some(u), ext);
    }
    for &dom_id in pseudo_nodes {
        if solved.used_scrollbars.contains_key(&dom_id) {
            continue;
        }
        let Some(&tnid) = dom_to_taffy.get(&dom_id) else {
            continue;
        };
        let Some(base) = shared.get(&dom_id).filter(|s| s.pseudos.is_some()) else {
            continue;
        };
        let Some(ext) = compute_pseudo_overflow_extent(solved, base, tnid, None) else {
            continue;
        };
        insert_one(dom_id, None, Some(ext));
    }
    out
}

#[derive(Clone)]
struct OverrideStamp {
    base: Arc<ComputedStyle>,
    bar: Option<UsedScrollbar>,
    ext_bits: Option<[u32; 2]>,
}

impl PartialEq for OverrideStamp {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.base, &other.base)
            && self.bar == other.bar
            && self.ext_bits == other.ext_bits
    }
}

/// Persistent incremental sparse style-override cache (`used_scrollbars` +
/// `::before`/`::after` `overflow_extent`), avoiding O(all_pseudo_nodes)
/// 1.7 KB `ComputedStyle::clone()` calls on incremental frames.
///
/// Accumulates pending dirty/removed/size-changed/full-resync state across
/// layout frames and drains them only when [`Self::sync`] runs, so skipping
/// `sync_style_overrides()` on Frame N never loses Frame N's updates after a
/// clean Frame N+1.
#[derive(Default)]
pub(crate) struct IncrementalStyleOverrides {
    map: FxHashMap<NodeId, Arc<ComputedStyle>>,
    stamps: FxHashMap<NodeId, OverrideStamp>,
    initialized: bool,
    last_sync_revs: Option<(u64, u64)>,
    pending_dirty: Vec<NodeId>,
    pending_removed: Vec<NodeId>,
    pending_size_changed: bool,
    pending_full_resync: bool,
}

impl IncrementalStyleOverrides {
    const PENDING_CAP: usize = 4096;

    #[inline]
    pub(crate) fn as_map(&self) -> &FxHashMap<NodeId, Arc<ComputedStyle>> {
        &self.map
    }

    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.stamps.clear();
        self.initialized = false;
        self.last_sync_revs = None;
        self.pending_dirty.clear();
        self.pending_removed.clear();
        self.pending_size_changed = false;
        self.pending_full_resync = false;
    }

    pub(crate) fn mark_full_resync(&mut self) {
        self.pending_full_resync = true;
        self.pending_dirty.clear();
        self.pending_removed.clear();
        self.pending_size_changed = false;
    }

    pub(crate) fn record_incremental(
        &mut self,
        dirty_doms: &[NodeId],
        removed_doms: &[NodeId],
        size_changed: bool,
    ) {
        if !self.initialized || self.pending_full_resync {
            return;
        }
        self.pending_size_changed |= size_changed;
        self.pending_dirty.extend_from_slice(dirty_doms);
        self.pending_removed.extend_from_slice(removed_doms);
        if self.pending_dirty.len() > Self::PENDING_CAP
            || self.pending_removed.len() > Self::PENDING_CAP
        {
            self.mark_full_resync();
        }
    }

    fn refresh_one(
        &mut self,
        solved: &SolvedGeometry,
        shared: &SharedStyleMap,
        dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
        dom_id: NodeId,
        dedup: &mut FxHashMap<OverrideDedupKey, Arc<ComputedStyle>>,
    ) {
        let Some(base) = shared.get(&dom_id) else {
            self.map.remove(&dom_id);
            self.stamps.remove(&dom_id);
            return;
        };
        let bar = solved.used_scrollbars.get(&dom_id).copied();
        let pseudo_ext = if base.pseudos.is_some()
            && let Some(&tnid) = dom_to_taffy.get(&dom_id)
        {
            compute_pseudo_overflow_extent(solved, base, tnid, bar)
        } else {
            None
        };
        if bar.is_none() && pseudo_ext.is_none() {
            self.map.remove(&dom_id);
            self.stamps.remove(&dom_id);
            return;
        }
        let ext_bits = pseudo_ext.map(|[w, h]| [w.to_bits(), h.to_bits()]);
        if self.stamps.get(&dom_id).is_some_and(|prev| {
            Arc::ptr_eq(&prev.base, base) && prev.bar == bar && prev.ext_bits == ext_bits
        }) {
            return;
        }
        let key = (
            Arc::as_ptr(base) as usize,
            scrollbar_dedup_key(bar),
            ext_bits,
        );
        let arc = if let Some(hit) = dedup.get(&key) {
            Arc::clone(hit)
        } else {
            let mut c = (**base).clone();
            if let Some(u) = bar {
                c.used_scrollbar = Some(u);
            }
            if let Some(ext) = pseudo_ext
                && let Some(pp) = c.pseudos.as_mut()
            {
                pp.overflow_extent = Some(ext);
            }
            let a = Arc::new(c);
            dedup.insert(key, Arc::clone(&a));
            a
        };
        self.map.insert(dom_id, arc);
        self.stamps.insert(
            dom_id,
            OverrideStamp {
                base: Arc::clone(base),
                bar,
                ext_bits,
            },
        );
    }

    pub(crate) fn sync(
        &mut self,
        solved: Option<&SolvedGeometry>,
        shared: &SharedStyleMap,
        pseudo_nodes: &FxHashSet<NodeId>,
        dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
        revs: (u64, u64),
    ) {
        let Some(solved) = solved else {
            self.clear();
            return;
        };
        if self.initialized
            && !self.pending_full_resync
            && !self.pending_size_changed
            && self.pending_dirty.is_empty()
            && self.pending_removed.is_empty()
            && self.last_sync_revs == Some(revs)
        {
            return;
        }
        let mut dedup: FxHashMap<OverrideDedupKey, Arc<ComputedStyle>> = FxHashMap::default();
        if !self.initialized || self.pending_full_resync {
            // Cold rebuild (or first sync): still reuse unchanged `Arc` entries
            // via `stamps` when keys overlap, pruning anything no longer active.
            let mut live_keys: FxHashSet<NodeId> = FxHashSet::default();
            for &id in solved.used_scrollbars.keys() {
                live_keys.insert(id);
                self.refresh_one(solved, shared, dom_to_taffy, id, &mut dedup);
            }
            for &id in pseudo_nodes {
                if live_keys.insert(id) {
                    self.refresh_one(solved, shared, dom_to_taffy, id, &mut dedup);
                }
            }
            if self.map.len() > live_keys.len() {
                self.map.retain(|k, _| live_keys.contains(k));
                self.stamps.retain(|k, _| live_keys.contains(k));
            }
            self.initialized = true;
            self.pending_dirty.clear();
            self.pending_removed.clear();
            self.pending_size_changed = false;
            self.pending_full_resync = false;
            self.last_sync_revs = Some(revs);
            return;
        }

        let had_deltas = !self.pending_removed.is_empty() || !self.pending_dirty.is_empty();
        let mut removed_buf = std::mem::take(&mut self.pending_removed);
        for &rm in &removed_buf {
            self.map.remove(&rm);
            self.stamps.remove(&rm);
        }
        removed_buf.clear();
        self.pending_removed = removed_buf;

        let mut dirty_buf = std::mem::take(&mut self.pending_dirty);
        for &dom_id in &dirty_buf {
            self.refresh_one(solved, shared, dom_to_taffy, dom_id, &mut dedup);
        }
        dirty_buf.clear();
        self.pending_dirty = dirty_buf;

        let size_changed = std::mem::take(&mut self.pending_size_changed);
        if size_changed || (!had_deltas && self.last_sync_revs != Some(revs)) {
            // Spliced box changed size (e.g. flex/grid sibling may have resized)
            // or styles advanced without a recorded layout delta: verify each
            // pseudo/scrollbar host with zero `ComputedStyle::clone()` on
            // unchanged stamps.
            for &id in solved.used_scrollbars.keys() {
                self.refresh_one(solved, shared, dom_to_taffy, id, &mut dedup);
            }
            for &id in pseudo_nodes {
                self.refresh_one(solved, shared, dom_to_taffy, id, &mut dedup);
            }
        }
        self.last_sync_revs = Some(revs);
    }
}

/// Fast pre-check for mass subtree replacements (e.g. full-page SPA remounts):
/// returns `true` if `raw_dirty_nodes` alone already contains >75% active
/// non-SVG, non-`display: none` nodes so `try_incremental_solve` bails early.
pub(crate) fn exceeds_mass_active_dirty_budget(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    raw_dirty_nodes: &mut Vec<NodeId>,
    dirty_limit: usize,
    root_id: NodeId,
) -> bool {
    let budget_3q = dirty_limit.saturating_mul(3);
    if raw_dirty_nodes.len().saturating_mul(4) <= budget_3q
        || tree.subtree_has_shadow_roots(root_id)
    {
        return false;
    }
    raw_dirty_nodes.retain(|n| styles.contains_key(n));
    raw_dirty_nodes.sort_unstable_by_key(|n| n.raw());
    raw_dirty_nodes.dedup();
    let view = tree.read_view();
    let cap = view.node_slot_count().saturating_add(16);
    let mut guaranteed = 0usize;
    for &d in raw_dirty_nodes.iter() {
        let mut active = dom_to_taffy.contains_key(&d) || solved.flattened.contains_key(&d);
        if !active
            && !styles
                .get(&d)
                .is_some_and(|s| s.display == Some(CssDisplay::None))
        {
            let mut cur = view.get(d).and_then(|n| n.parent);
            active = true;
            for _ in 0..cap {
                let Some(c) = cur else { break };
                if dom_to_taffy.contains_key(&c) {
                    if view
                        .get(c)
                        .and_then(|n| n.as_element())
                        .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("svg"))
                    {
                        active = false;
                    }
                    break;
                }
                if solved.flattened.contains_key(&c) {
                    break;
                }
                if styles
                    .get(&c)
                    .is_some_and(|s| s.display == Some(CssDisplay::None))
                {
                    active = false;
                    break;
                }
                if c == root_id {
                    break;
                }
                cur = view.get(c).and_then(|n| n.parent);
            }
        }
        if active {
            guaranteed += 1;
            if guaranteed.saturating_mul(4) > budget_3q {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use diting_css::{CssMediaType, parse_stylesheet_full};
    use diting_dom::tree_sink::parse_html;

    #[test]
    fn incremental_style_overrides_dedup_shares_arcs() {
        let html = r#"<html><body>
            <div class="box">a</div>
            <div class="box">b</div>
            <div class="box">c</div>
            <div class="box">d</div>
        </body></html>"#;
        let tree = parse_html(html);
        let vp = (800.0, 600.0);
        let css = r#"
            .box { width: 80px; height: 20px; position: relative; }
            .box::after { content: "x"; position: absolute; right: -10px; top: 0; width: 10px; height: 10px; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = crate::diting_fonts::font_book();
        let img_cache = crate::PersistentImageCache::new();
        let mut session = crate::PersistentLayoutSession::new(None);
        let _ = session.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(77));
        let _ = session.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            crate::ImageDecodeMode::DimensionsOnly,
        );
        let overrides = session.sync_style_overrides();
        assert_eq!(
            overrides.len(),
            4,
            "all 4 pseudo-overflow boxes need overrides"
        );
        let first = overrides.values().next().unwrap();
        assert!(
            overrides.values().all(|arc| Arc::ptr_eq(arc, first)),
            "identical base Arc + pseudo overflow extent must deduplicate to a single Arc<ComputedStyle>"
        );
    }
}
