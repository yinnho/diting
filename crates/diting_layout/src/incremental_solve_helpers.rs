//! Splice-root selection, shadow/composed-tree ancestry checks, SVG-internal
//! dirty filtering, and local style collection helpers for
//! [`crate::incremental_solve::PersistentLayoutSession`].

use std::collections::HashMap;
use std::sync::Arc;

use diting_css::{ComputedStyle, Display as CssDisplay, Overflow, PositionMode};
use diting_dom::tree::{
    DIRTY_LAYOUT_DESCENDANT, DIRTY_LAYOUT_MASK, DIRTY_LAYOUT_SELF, DomTree, NodeId,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::composed::render_children;
use crate::flow_tree::FlowTree;
use crate::layout_solve::SolvedGeometry;
use crate::replaced::is_replaced_tag;
use crate::style_map::side_px;
use crate::style_tree::SharedStyleMap;
use crate::text_run::TextLeaf;

#[path = "incremental_solve_oof.rs"]
mod oof;
pub(crate) use oof::{
    IncrementalStyleOverrides, OofToggleOp, compute_style_overrides, detect_oof_child_toggles,
    exceeds_mass_active_dirty_budget, find_icb_oof_insert_idx, partition_raw_dirty_nodes,
    purge_taffy_subtree_side_maps, run_incremental_taffy_solve,
};

/// Parent-applied Taffy child style fields carried across an in-place splice
/// when the splice root's own `ComputedStyle` did not change (`collapse_adjacent_sibling_margins`,
/// `stretch_block_children_in_aligned_parent`, `fix_flex_basis_carry`, `float_flow::mark`).
#[derive(Clone, Copy)]
pub(crate) struct PreservedChildStyle {
    pub(crate) margin: diting_taffy::geometry::Rect<diting_taffy::style::LengthPercentageAuto>,
    align_self: Option<diting_taffy::style::AlignSelf>,
    flex_basis: diting_taffy::style::Dimension,
    flex_shrink: f32,
    clear: diting_taffy::style::Clear,
}

impl PreservedChildStyle {
    #[inline]
    pub(crate) fn capture(st: &diting_taffy::Style) -> Self {
        Self {
            margin: st.margin,
            align_self: st.align_self,
            flex_basis: st.flex_basis,
            flex_shrink: st.flex_shrink,
            clear: st.clear,
        }
    }

    #[inline]
    pub(crate) fn apply_to(self, st: &mut diting_taffy::Style) {
        st.margin = self.margin;
        st.align_self = self.align_self;
        st.flex_basis = self.flex_basis;
        st.flex_shrink = self.flex_shrink;
        st.clear = self.clear;
    }
}

pub(crate) fn taffy_ancestor_matches(
    taffy_tree: &FlowTree<TextLeaf>,
    mut cur: Option<diting_taffy::tree::NodeId>,
    mut pred: impl FnMut(diting_taffy::tree::NodeId) -> bool,
) -> bool {
    for _ in 0..512 {
        let Some(id) = cur else { return false };
        if pred(id) {
            return true;
        }
        cur = taffy_tree.parent(id);
    }
    false
}

pub(crate) fn mark_taffy_ancestors(
    taffy_tree: &FlowTree<TextLeaf>,
    start: diting_taffy::tree::NodeId,
    out: &mut FxHashSet<diting_taffy::tree::NodeId>,
) {
    taffy_ancestor_matches(taffy_tree, Some(start), |id| !out.insert(id));
}

/// Mark `start`, its Taffy ancestors, and any direct `TextLeaf::Pseudo`
/// children of `start` so `SubtreeCollectCache` never serves stale `PseudoHit`
/// rects when a host's `::before`/`::after` paint-only properties (such as
/// `transform`) change.
pub(crate) fn mark_taffy_ancestors_and_pseudos(
    taffy_tree: &FlowTree<TextLeaf>,
    start: diting_taffy::tree::NodeId,
    out: &mut FxHashSet<diting_taffy::tree::NodeId>,
) {
    mark_taffy_ancestors(taffy_tree, start, out);
    for &c in taffy_tree.children_slice(start) {
        if matches!(
            taffy_tree.get_node_context(c),
            Some(TextLeaf::Pseudo { .. })
        ) {
            out.insert(c);
        }
    }
}

/// Mark Taffy ancestors (and direct `TextLeaf::Pseudo` children) for every DOM
/// node in `paint_dirty_set`, optionally recording each DOM ID into `out_doms`.
pub(crate) fn mark_paint_dirty_taffy(
    tree: &DomTree,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    paint_dirty_set: &FxHashSet<NodeId>,
    dirty_taffy: &mut FxHashSet<diting_taffy::tree::NodeId>,
    mut out_doms: Option<&mut Vec<NodeId>>,
    fallback_composed_parent: bool,
) {
    for &dom_id in paint_dirty_set {
        if let Some(ref mut v) = out_doms {
            v.push(dom_id);
        }
        if let Some(&t) = dom_to_taffy.get(&dom_id) {
            mark_taffy_ancestors_and_pseudos(&solved.taffy_tree, t, dirty_taffy);
        } else if let Some(kids) = solved.flattened.get(&dom_id) {
            for &k in kids {
                mark_taffy_ancestors(&solved.taffy_tree, k, dirty_taffy);
            }
        } else if fallback_composed_parent
            && let Some(t) =
                composed_parent_of(tree, dom_id).and_then(|p| dom_to_taffy.get(&p).copied())
        {
            mark_taffy_ancestors(&solved.taffy_tree, t, dirty_taffy);
        }
    }
}

/// Snapshot previous `local_geom` transform matrices for paint-dirty DOM nodes
/// so post-collect propagation can detect `transform` / `transform-origin`
/// changes (including `transform: X -> none` under `will-change`/`filter`).
pub(crate) fn snapshot_paint_dirty_xfs(
    paint_dirty: &FxHashSet<NodeId>,
    local_geom: &FxHashMap<NodeId, (crate::Rect, [f32; 6])>,
) -> Vec<(NodeId, [f32; 6])> {
    let mut out = Vec::new();
    for &dom_id in paint_dirty {
        if let Some(&(_, xf)) = local_geom.get(&dom_id) {
            out.push((dom_id, xf));
        }
    }
    out
}

/// For any paint-dirty DOM node whose effective `local_geom` transform matrix
/// changed during `collect_into_output`, add all descendant DOM IDs (both
/// Taffy-boxed and flattened inline owners) to `dirty_doms` so
/// `IncrementalLayoutOutput::patch_packed_maps` updates every descendant rect.
pub(crate) fn propagate_transformed_subtree_doms(
    prev_xfs: &[(NodeId, [f32; 6])],
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    collect_cache: &crate::layout_collect::SubtreeCollectCache,
    local_geom: &FxHashMap<NodeId, (crate::Rect, [f32; 6])>,
    dirty_doms: &mut Vec<NodeId>,
) {
    let mut flattened_owners: FxHashSet<NodeId> = FxHashSet::default();
    for &(dom_id, old_xf) in prev_xfs {
        let changed = local_geom
            .get(&dom_id)
            .is_none_or(|&(_, new_xf)| new_xf != old_xf);
        if !changed {
            continue;
        }
        let Some(&tnid) = dom_to_taffy.get(&dom_id) else {
            continue;
        };
        for t in collect_taffy_subtree(&solved.taffy_tree, tnid) {
            if let Some(&d) = solved.node_map.get(&t)
                && d != dom_id
            {
                dirty_doms.push(d);
            }
            if collect_cache.flattened_index_ready
                && let Some(owners) = collect_cache.kid_to_flattened.get(&t)
            {
                owners.extend_into(&mut flattened_owners);
            }
        }
    }
    dirty_doms.extend(flattened_owners);
}

pub(crate) fn collect_taffy_subtree(
    taffy_tree: &FlowTree<TextLeaf>,
    root: diting_taffy::tree::NodeId,
) -> Vec<diting_taffy::tree::NodeId> {
    let (mut out, mut stack) = (Vec::new(), vec![root]);
    while let Some(cur) = stack.pop() {
        if out.len() >= 100_000 {
            break;
        }
        out.push(cur);
        stack.extend_from_slice(taffy_tree.children_slice(cur));
    }
    out
}

pub(crate) fn collect_dom_layout_dirty_nodes(tree: &DomTree, root: NodeId, out: &mut Vec<NodeId>) {
    let view = tree.read_view();
    let has_shadows = view.has_shadow_roots() && tree.subtree_has_shadow_roots(root);
    let (mut stack, cap, mut steps) = (
        vec![root],
        view.node_slot_count().saturating_add(16),
        0usize,
    );
    while let Some(nid) = stack.pop() {
        steps += 1;
        let bits = view.dirty_bits(nid);
        if steps > cap || (bits & DIRTY_LAYOUT_MASK) == 0 {
            continue;
        }
        if (bits & DIRTY_LAYOUT_SELF) != 0 {
            if view.get(nid).is_some_and(|n| n.is_element()) {
                out.push(nid);
            } else if has_shadows && let Some(host) = view.shadow_host(nid) {
                // Direct child mutation on a ShadowRoot stamps DIRTY_LAYOUT_SELF
                // on the ShadowRoot DocumentFragment; lift it to its shadow host.
                out.push(host);
            }
        }
        if (bits & DIRTY_LAYOUT_DESCENDANT) == 0 {
            continue;
        }
        if has_shadows
            && let Some(sr) = view.shadow_root(nid)
            && (view.dirty_bits(sr) & DIRTY_LAYOUT_MASK) != 0
        {
            stack.push(sr);
        }
        let mut child = view.get(nid).and_then(|n| n.first_child);
        while let Some(cid) = child {
            if (view.dirty_bits(cid) & DIRTY_LAYOUT_MASK) != 0 {
                stack.push(cid);
            }
            child = view.get(cid).and_then(|n| n.next_sibling);
        }
    }
}

pub(crate) fn parent_of(tree: &DomTree, id: NodeId) -> Option<NodeId> {
    tree.with_node(id, |n| n.parent).flatten()
}

/// Composed/flat-tree parent of `id`, matching the exact inverse of
/// [`crate::composed::render_children`]:
/// - A direct child of a `ShadowRoot` returns the shadow host.
/// - A light child of a shadow host follows its assigned `<slot>` (or falls
///   back to the host itself if unslotted so splice lifting rebuilds the host).
/// - A `<slot>` child climbs past `<slot>` (which generates no Taffy box).
#[inline]
pub(crate) fn composed_parent_of(tree: &DomTree, id: NodeId) -> Option<NodeId> {
    tree.read_view().composed_parent(id)
}

#[inline]
fn is_opaque_replaced_leaf_node(n: &diting_dom::tree::Node) -> bool {
    n.as_element().is_some_and(|e| {
        matches!(
            e.local.as_str(),
            "svg"
                | "img"
                | "input"
                | "textarea"
                | "select"
                | "canvas"
                | "video"
                | "audio"
                | "iframe"
                | "object"
                | "embed"
        )
    })
}

pub(crate) fn is_opaque_replaced_leaf(tree: &DomTree, id: NodeId) -> bool {
    tree.with_node(id, is_opaque_replaced_leaf_node)
        .unwrap_or(false)
}

fn is_table_inner_tag(tag: &str) -> bool {
    matches!(
        tag,
        "thead" | "tbody" | "tfoot" | "tr" | "td" | "th" | "caption" | "col" | "colgroup"
    )
}

fn is_table_tag(tag: &str) -> bool {
    tag == "table" || is_table_inner_tag(tag)
}

fn is_table_inner_display(d: Option<CssDisplay>) -> bool {
    matches!(
        d,
        Some(CssDisplay::TableRow | CssDisplay::TableCell | CssDisplay::TableCaption)
    )
}

fn is_table_display(d: Option<CssDisplay>) -> bool {
    d == Some(CssDisplay::Table) || is_table_inner_display(d)
}

pub(crate) fn table_ancestry_incremental_safe(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    sr: NodeId,
    root_id: NodeId,
) -> bool {
    let view = tree.read_view();
    let sr_is_table_family = is_table_display(styles.get(&sr).and_then(|s| s.display))
        || view
            .get(sr)
            .and_then(|n| n.as_element())
            .is_some_and(|e| is_table_tag(e.local.as_str()));
    if !solved.has_any_table && !sr_is_table_family {
        return true;
    }
    let mut in_cell = false;
    let mut anc = view.composed_parent(sr);
    let cap = view.node_slot_count();
    for _ in 0..cap {
        let Some(a) = anc else { break };
        let ast = styles.get(&a);
        let a_tag = view
            .get(a)
            .and_then(|n| n.as_element())
            .map(|e| e.local.as_str());
        let a_is_table_family =
            is_table_display(ast.and_then(|s| s.display)) || a_tag.is_some_and(is_table_tag);
        if a_is_table_family {
            if solved.has_table_spans || sr_is_table_family {
                return false;
            }
            let a_disp = ast.and_then(|s| s.display);
            if !in_cell {
                if a_disp == Some(CssDisplay::TableCell) || matches!(a_tag, Some("td" | "th")) {
                    in_cell = true;
                } else {
                    return false;
                }
            } else if a_disp == Some(CssDisplay::Table) || a_tag == Some("table") {
                let fixed_ok = ast.is_some_and(|s| {
                    matches!(s.table_layout, Some(diting_css::TableLayout::Fixed))
                        && s.width.is_some()
                });
                if !fixed_ok {
                    return false;
                }
                in_cell = false;
            } else if !(a_disp == Some(CssDisplay::TableRow)
                || matches!(a_tag, Some("tr" | "thead" | "tbody" | "tfoot")))
            {
                return false;
            }
        }
        if a == root_id {
            break;
        }
        anc = view.composed_parent(a);
    }
    !in_cell
}

pub(crate) fn is_flex_or_grid(s: &ComputedStyle) -> bool {
    matches!(s.display, Some(CssDisplay::Flex | CssDisplay::Grid))
}

fn is_oof_pos(s: &ComputedStyle) -> bool {
    matches!(
        s.position,
        Some(PositionMode::Absolute | PositionMode::Fixed)
    )
}

fn establishes_bfc(s: &ComputedStyle) -> bool {
    matches!(
        s.effective_overflow(),
        Overflow::Hidden | Overflow::Auto | Overflow::Scroll
    ) || matches!(
        s.display,
        Some(CssDisplay::Flex | CssDisplay::Grid | CssDisplay::Table | CssDisplay::InlineBlock)
    )
}

#[inline]
pub(crate) fn has_definite_oof_insets(s: &ComputedStyle) -> bool {
    (s.left.is_some() || s.right.is_some()) && (s.top.is_some() || s.bottom.is_some())
}

fn style_core_incremental_safe(
    s: &ComputedStyle,
    allow_abs: bool,
    allow_float: bool,
    allow_fixed: bool,
    is_pseudo: bool,
) -> bool {
    use diting_css::Length as L;
    let check_scrollbars = !is_pseudo
        && (!crate::scrollbars::active_bars_suppressed() || s.scrollbar_gutter_kw().stable);
    if (!allow_float && s.float_side.is_some())
        || s.display_contents
        || (!is_pseudo
            && (s.width_expr.is_some() || s.min_width_expr.is_some() || s.max_width_expr.is_some()))
        || (!allow_fixed && matches!(s.position, Some(PositionMode::Fixed)))
        || (!allow_abs && matches!(s.position, Some(PositionMode::Absolute)))
        || (check_scrollbars
            && (matches!(s.overflow_x, Some(Overflow::Scroll | Overflow::Auto))
                || matches!(s.overflow_y, Some(Overflow::Scroll | Overflow::Auto))))
    {
        return false;
    }
    if is_pseudo {
        return !matches!(s.width, Some(L::MinContent | L::MaxContent | L::FitContent))
            && !matches!(
                s.height,
                Some(L::MinContent | L::MaxContent | L::FitContent)
            );
    }
    let native_calc = crate::style_map::can_native_calc_width(s);
    let width_complex = |l: Option<L>| {
        matches!(l, Some(L::MinContent | L::MaxContent | L::FitContent))
            || (!native_calc && matches!(l, Some(L::Calc { .. })))
    };
    if [s.width, s.min_width, s.max_width]
        .into_iter()
        .any(width_complex)
        || matches!(
            s.height,
            Some(L::MinContent | L::MaxContent | L::FitContent)
        )
    {
        return false;
    }
    if !matches!(s.box_sizing, Some(diting_css::BoxSizing::BorderBox)) {
        let nz = |l: Option<L>| !matches!(l, None | Some(L::Px(0.0) | L::Percent(0.0)));
        let horiz_pb = nz(s.padding.left)
            || nz(s.padding.right)
            || (s.border_style.is_some() && (nz(s.border_width.left) || nz(s.border_width.right)));
        let any_pct_w = [s.width, s.min_width, s.max_width]
            .into_iter()
            .any(|l| matches!(l, Some(L::Percent(_))));
        if !native_calc && any_pct_w && horiz_pb {
            return false;
        }
        let has_pct_pad = [
            s.padding.top,
            s.padding.right,
            s.padding.bottom,
            s.padding.left,
        ]
        .into_iter()
        .any(|l| matches!(l, Some(L::Percent(_) | L::Calc { .. })));
        let has_px_dim = [
            s.width,
            s.height,
            s.min_width,
            s.max_width,
            s.min_height,
            s.max_height,
        ]
        .into_iter()
        .any(|l| matches!(l, Some(L::Px(_))));
        if has_pct_pad && has_px_dim {
            return false;
        }
    }
    true
}

fn taffy_abs_y(taffy_tree: &FlowTree<TextLeaf>, start: diting_taffy::tree::NodeId) -> Option<f32> {
    let (mut y, mut cur) = (0.0f32, Some(start));
    for _ in 0..512 {
        let id = cur?;
        y += taffy_tree.layout(id).ok()?.location.y;
        cur = taffy_tree.parent(id);
        if cur.is_none() {
            return Some(y);
        }
    }
    None
}

pub(crate) fn local_floats_overlap_later_bfc(
    tree: &DomTree,
    styles: &SharedStyleMap,
    taffy_tree: &FlowTree<TextLeaf>,
    local_node_map: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    root_id: NodeId,
) -> bool {
    for (&fnode, &float_dom) in local_node_map {
        if !styles
            .get(&float_dom)
            .is_some_and(|s| s.float_side.is_some())
        {
            continue;
        }
        let Some(parent_dom) = composed_parent_of(tree, float_dom) else {
            continue;
        };
        let (Some(fy), Ok(fl)) = (taffy_abs_y(taffy_tree, fnode), taffy_tree.layout(fnode)) else {
            return true;
        };
        let (fh, f_parent) = (fl.size.height, taffy_tree.parent(fnode));
        let (mut below, mut cur, cap) = (float_dom, parent_dom, tree.node_slot_count());
        for _ in 0..cap {
            let cur_st = styles.get(&cur);
            if cur_st.is_some_and(|s| is_flex_or_grid(s))
                || dom_to_taffy
                    .get(&cur)
                    .is_some_and(|&c| taffy_tree.parent(c) == f_parent)
            {
                break;
            }
            let check_sib = |sid: NodeId| -> bool {
                if let Some(&snid) = dom_to_taffy.get(&sid)
                    && let Some(sst) = styles.get(&sid)
                    && sst.float_side.is_none()
                    && !is_oof_pos(sst)
                    && establishes_bfc(sst)
                    && !f_parent.is_some_and(|fp| {
                        taffy_ancestor_matches(taffy_tree, taffy_tree.parent(snid), |a| a == fp)
                    })
                    && let (Some(sy), Ok(sl)) =
                        (taffy_abs_y(taffy_tree, snid), taffy_tree.layout(snid))
                    && sl.size.width > 0.0
                    && sy < fy + fh
                    && sy + sl.size.height > fy
                {
                    return true;
                }
                false
            };
            if tree.shadow_root(cur).is_some() || parent_of(tree, below) != Some(cur) {
                let kids = render_children(tree, cur);
                if let Some(pos) = kids.iter().position(|&k| k == below) {
                    for &sid in &kids[pos + 1..] {
                        if check_sib(sid) {
                            return true;
                        }
                    }
                }
            } else {
                let mut sib = tree.with_node(below, |n| n.next_sibling).flatten();
                while let Some(sid) = sib {
                    if check_sib(sid) {
                        return true;
                    }
                    sib = tree.with_node(sid, |n| n.next_sibling).flatten();
                }
            }
            if cur == root_id || cur_st.is_some_and(|s| establishes_bfc(s)) {
                break;
            }
            below = cur;
            let Some(grand) = composed_parent_of(tree, cur) else {
                break;
            };
            cur = grand;
        }
    }
    false
}

fn local_float_is_safe(tree: &DomTree, styles: &SharedStyleMap, float_dom: NodeId) -> bool {
    let Some(parent_dom) = composed_parent_of(tree, float_dom) else {
        return false;
    };
    let parent_st = styles.get(&parent_dom);
    if parent_st.is_some_and(|p| is_flex_or_grid(p)) {
        return true;
    }
    !parent_st.is_some_and(|p| {
        p.width.is_none()
            && (p.float_side.is_some()
                || is_oof_pos(p)
                || composed_parent_of(tree, parent_dom)
                    .and_then(|gp| styles.get(&gp))
                    .is_some_and(|gps| is_flex_or_grid(gps)))
    })
}

pub(crate) fn splice_ancestry_isolated(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    sr: NodeId,
    root_id: NodeId,
) -> bool {
    if !table_ancestry_incremental_safe(tree, styles, solved, sr, root_id) {
        return false;
    }
    let mut hit_bfc = styles
        .get(&sr)
        .is_some_and(|s| establishes_bfc(s) || is_oof_pos(s));
    let (mut child_below, mut anc, cap) =
        (sr, composed_parent_of(tree, sr), tree.node_slot_count());
    for _ in 0..cap {
        let Some(a) = anc else { break };
        let ast = styles.get(&a);
        if !hit_bfc {
            let fg = ast.is_some_and(|s| is_flex_or_grid(s));
            if !fg {
                let has_float = |ps: NodeId| {
                    styles.get(&ps).is_some_and(|s| {
                        s.float_side.is_some() && s.display != Some(CssDisplay::None)
                    })
                };
                if tree.shadow_root(a).is_some() || parent_of(tree, child_below) != Some(a) {
                    let kids = render_children(tree, a);
                    if let Some(pos) = kids.iter().position(|&k| k == child_below)
                        && kids[..pos].iter().copied().any(has_float)
                    {
                        return false;
                    }
                } else {
                    let mut prev = tree.with_node(child_below, |n| n.prev_sibling).flatten();
                    while let Some(ps) = prev {
                        if has_float(ps) {
                            return false;
                        }
                        prev = tree.with_node(ps, |n| n.prev_sibling).flatten();
                    }
                }
            }
            if fg || ast.is_some_and(|s| establishes_bfc(s) || is_oof_pos(s)) {
                hit_bfc = true;
            }
        }
        if a == root_id {
            break;
        }
        child_below = a;
        anc = composed_parent_of(tree, a);
    }
    true
}

fn style_is_incremental_safe(
    tree: &DomTree,
    styles: &SharedStyleMap,
    id: NodeId,
    root_id: NodeId,
    s: &ComputedStyle,
    within_sr: Option<NodeId>,
    allow_external_abs: bool,
) -> bool {
    if s.display == Some(CssDisplay::None) && !matches!(within_sr, Some(sr) if id == sr) {
        return true;
    }
    let allow_abs = s.position == Some(PositionMode::Absolute)
        && (allow_external_abs
            || match within_sr {
                Some(sr) if id != sr => find_oof_cb_dom(tree, styles, id, root_id)
                    .is_some_and(|cb| cb == sr || is_descendant_of_single(tree, cb, sr, root_id)),
                Some(_) => has_definite_oof_insets(s),
                None => {
                    has_definite_oof_insets(s)
                        || find_oof_cb_dom(tree, styles, id, root_id).is_none_or(|cb| cb != root_id)
                }
            });
    let allow_fixed = s.position == Some(PositionMode::Fixed)
        && (allow_external_abs
            || (has_definite_oof_insets(s)
                && match within_sr {
                    None => true,
                    Some(sr) => id == sr,
                }));
    let allow_float = s.float_side.is_some()
        && !matches!(within_sr, Some(sr) if id == sr)
        && local_float_is_safe(tree, styles, id);
    if !style_core_incremental_safe(s, allow_abs, allow_float, allow_fixed, false) {
        return false;
    }
    if let Some(pp) = s.pseudos.as_deref() {
        for ps in [pp.before.as_ref(), pp.after.as_ref()]
            .into_iter()
            .flatten()
        {
            if !style_core_incremental_safe(ps, true, false, false, true) {
                return false;
            }
        }
    }
    true
}

pub(crate) fn node_is_incremental_safe(
    tree: &DomTree,
    styles: &SharedStyleMap,
    id: NodeId,
    root_id: NodeId,
    within_sr: Option<NodeId>,
) -> bool {
    node_is_incremental_safe_ext(tree, styles, id, None, root_id, within_sr, false)
}

#[inline]
fn classify_incremental_tag(n: &diting_dom::tree::Node, is_sr: bool) -> u8 {
    let Some(el) = n.as_element() else {
        return 0;
    };
    let tag = el.local.as_str();
    if is_table_inner_tag(tag) {
        if is_sr {
            return 2;
        }
        if matches!(tag, "td" | "th")
            && n.get_attribute("rowspan")
                .and_then(|v| v.trim().parse::<usize>().ok())
                .is_some_and(|r| r > 1)
        {
            return 2;
        }
        return 0;
    }
    if is_replaced_tag(tag) {
        let simple = matches!(tag, "textarea" | "select" | "svg" | "canvas" | "img")
            || (tag == "input"
                && !n
                    .get_attribute("type")
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("image")));
        return if simple { 1 } else { 2 };
    }
    0
}

fn node_is_incremental_safe_ext(
    tree: &DomTree,
    styles: &SharedStyleMap,
    id: NodeId,
    node_opt: Option<&diting_dom::tree::Node>,
    root_id: NodeId,
    within_sr: Option<NodeId>,
    allow_external_abs: bool,
) -> bool {
    let is_sr = matches!(within_sr, Some(sr) if id == sr);
    let tag_kind = match node_opt {
        Some(n) => classify_incremental_tag(n, is_sr),
        None => tree
            .with_node(id, |n| classify_incremental_tag(n, is_sr))
            .unwrap_or(0),
    };
    if tag_kind == 2 {
        return false;
    }
    let Some(s) = styles.get(&id) else {
        return true;
    };
    if is_sr && is_table_inner_display(s.display) {
        return false;
    }
    if !style_is_incremental_safe(tree, styles, id, root_id, s, within_sr, allow_external_abs) {
        return false;
    }
    if tag_kind == 1 {
        use diting_css::Length as L;
        let in_inline_run = !is_oof_pos(s)
            && !matches!(
                s.display,
                Some(CssDisplay::Block | CssDisplay::Flex | CssDisplay::Grid)
            )
            && !composed_parent_of(tree, id)
                .and_then(|p| styles.get(&p))
                .is_some_and(|ps| is_flex_or_grid(ps));
        let needs_pct_h_repair = (in_inline_run
            && [s.height, s.min_height, s.max_height]
                .into_iter()
                .any(|l| matches!(l, Some(L::Percent(_) | L::Calc { .. }))))
            || matches!(s.height, Some(L::Calc { px, .. }) if px != 0.0);
        if needs_pct_h_repair {
            return false;
        }
        let both_auto =
            matches!(s.width, None | Some(L::Auto)) && matches!(s.height, None | Some(L::Auto));
        if both_auto
            && (s.min_width.is_some()
                || s.max_width.is_some()
                || s.min_height.is_some()
                || s.max_height.is_some())
        {
            return false;
        }
    }
    true
}

pub(crate) fn is_valid_splice_root(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    cur: NodeId,
    root_id: NodeId,
) -> bool {
    if cur == root_id || solved.flattened.contains_key(&cur) {
        return false;
    }
    let Some(&tnid) = dom_to_taffy.get(&cur) else {
        return false;
    };
    let expected_parent = if let Some(st) = styles.get(&cur)
        && is_oof_pos(st)
        && has_definite_oof_insets(st)
        && !solved.static_pos.contains_key(&cur)
    {
        find_oof_cb_dom(tree, styles, cur, root_id)
            .and_then(|cb| dom_to_taffy.get(&cb).copied())
            .unwrap_or(icb_node)
    } else {
        let Some(p_dom) = composed_parent_of(tree, cur) else {
            return false;
        };
        let Some(&p_tnid) = dom_to_taffy.get(&p_dom) else {
            return false;
        };
        p_tnid
    };
    solved.taffy_tree.parent(tnid) == Some(expected_parent)
        && !solved.run_wrappers.contains(&expected_parent)
        && node_is_incremental_safe(tree, styles, cur, root_id, Some(cur))
        && (expected_parent == icb_node
            || table_ancestry_incremental_safe(tree, styles, solved, cur, root_id))
}

pub(crate) fn prune_nested_splice_roots(
    tree: &DomTree,
    splice_roots: &mut Vec<NodeId>,
    root_id: NodeId,
) {
    if splice_roots.len() <= 1 {
        return;
    }
    let set: FxHashSet<NodeId> = splice_roots.iter().copied().collect();
    splice_roots.retain(|&sr| find_strict_ancestor_in(tree, sr, &set, root_id).is_none());
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn choose_splice_root(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    dirty_dom: NodeId,
    root_id: NodeId,
    structural_change: bool,
    own_style_dirty: bool,
) -> Option<NodeId> {
    if dirty_dom == root_id {
        return None;
    }
    let dirty_st = styles.get(&dirty_dom);
    let parent_dom = composed_parent_of(tree, dirty_dom)?;
    let can_direct_oof_splice = dirty_st.is_some_and(|s| {
        is_oof_pos(s)
            && has_definite_oof_insets(s)
            && !solved.static_pos.contains_key(&dirty_dom)
            && dom_to_taffy.get(&dirty_dom).is_some_and(|&t| {
                let cb_t = find_oof_cb_dom(tree, styles, dirty_dom, root_id)
                    .and_then(|c| dom_to_taffy.get(&c).copied())
                    .unwrap_or(icb_node);
                solved.taffy_tree.parent(t) == Some(cb_t)
            })
    });
    let abs_needs_cb_lift = !can_direct_oof_splice
        && dirty_st.is_some_and(|s| s.position == Some(PositionMode::Absolute));
    let can_keep_self_in_block = !own_style_dirty
        && dirty_st.is_some_and(|s| {
            matches!(
                s.display,
                None | Some(CssDisplay::Block | CssDisplay::Flex | CssDisplay::Grid)
            ) && s.float_side.is_none()
                && !is_oof_pos(s)
        })
        && dom_to_taffy.contains_key(&dirty_dom)
        && !solved.flattened.contains_key(&dirty_dom)
        && !tree
            .with_node(dirty_dom, |n| {
                n.as_element().is_some_and(|e| e.local.as_str() == "br")
            })
            .unwrap_or(false);
    let mut cur = if can_direct_oof_splice {
        dirty_dom
    } else if abs_needs_cb_lift {
        find_oof_cb_dom(tree, styles, dirty_dom, root_id)?
    } else if can_keep_self_in_block {
        dirty_dom
    } else if dirty_st
        .is_some_and(|s| s.display == Some(CssDisplay::None) || s.float_side.is_some())
        || !dom_to_taffy.contains_key(&dirty_dom)
        || solved.flattened.contains_key(&dirty_dom)
        || structural_change
    {
        parent_dom
    } else if styles.get(&parent_dom).is_some_and(|s| is_flex_or_grid(s)) {
        dirty_dom
    } else if parent_dom != root_id && dom_to_taffy.contains_key(&parent_dom) {
        parent_dom
    } else {
        dirty_dom
    };

    for _ in 0..tree.node_slot_count() {
        if cur == root_id {
            return None;
        }
        if is_valid_splice_root(tree, styles, solved, dom_to_taffy, icb_node, cur, root_id) {
            return Some(cur);
        }
        cur = composed_parent_of(tree, cur)?;
    }
    None
}

/// Validate that every element inside `sr`'s composed subtree is incremental-safe
/// and collect those element DOM IDs into `out_doms` (zero `ComputedStyle` clones).
/// When `old_sr_tnid` is supplied, pre-existing reparented `position: absolute`
/// descendants whose containing block sits outside `sr` are recorded into
/// `out_oof_swaps` (`(oof_dom, old_oof_tnid, cb_tnid)`) for exact in-place slot
/// replacement instead of lifting `sr` up to its containing block.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_and_collect_splice_doms(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    old_sr_tnid: Option<diting_taffy::tree::NodeId>,
    sr: NodeId,
    root_id: NodeId,
    out_doms: &mut Vec<NodeId>,
    out_oof_swaps: &mut Vec<(
        NodeId,
        diting_taffy::tree::NodeId,
        diting_taffy::tree::NodeId,
    )>,
) -> bool {
    let mut check_elem = |nid: NodeId, node_opt: Option<&diting_dom::tree::Node>| -> bool {
        let mut allow_ext_abs = false;
        if let Some(sr_t) = old_sr_tnid
            && nid != sr
            && let Some(&old_t) = dom_to_taffy.get(&nid)
            && !taffy_ancestor_matches(&solved.taffy_tree, Some(old_t), |a| {
                a == sr_t || out_oof_swaps.iter().any(|&(_, oof_t, _)| a == oof_t)
            })
        {
            // `nid` was previously reparented outside `old_sr_tnid` (under its CB).
            let Some(old_cb_t) = solved.taffy_tree.parent(old_t) else {
                return false;
            };
            let st = styles.get(&nid);
            if st.is_some_and(|s| s.display == Some(CssDisplay::None)) {
                out_oof_swaps.push((nid, old_t, old_cb_t));
                allow_ext_abs = true;
            } else if st.is_some_and(|s| is_oof_pos(s)) {
                let new_cb_t = find_oof_cb_dom(tree, styles, nid, root_id)
                    .and_then(|c| dom_to_taffy.get(&c).copied())
                    .unwrap_or(icb_node);
                if new_cb_t != old_cb_t {
                    return false;
                }
                out_oof_swaps.push((nid, old_t, old_cb_t));
                allow_ext_abs = true;
            } else {
                return false;
            }
        }
        node_is_incremental_safe_ext(
            tree,
            styles,
            nid,
            node_opt,
            root_id,
            Some(sr),
            allow_ext_abs,
        )
    };
    let has_shadows = tree.subtree_has_shadow_roots(sr);
    let cap = tree.node_slot_count().saturating_add(16);
    let (mut stack, mut steps) = (vec![sr], 0usize);
    if !has_shadows {
        let view = tree.read_view();
        while let Some(nid) = stack.pop() {
            steps += 1;
            if steps > cap {
                return false;
            }
            let Some(node) = view.get(nid) else {
                continue;
            };
            if node.is_element() {
                if nid != sr
                    && styles
                        .get(&nid)
                        .is_some_and(|s| s.display == Some(CssDisplay::None))
                    && !dom_to_taffy.contains_key(&nid)
                    && !solved.flattened.contains_key(&nid)
                {
                    continue;
                }
                if !check_elem(nid, Some(node)) {
                    return false;
                }
                out_doms.push(nid);
                if is_opaque_replaced_leaf_node(node) {
                    continue;
                }
            }
            let mut c = node.last_child;
            while let Some(cid) = c {
                stack.push(cid);
                c = view.get(cid).and_then(|cn| cn.prev_sibling);
            }
        }
        return true;
    }
    while let Some(nid) = stack.pop() {
        steps += 1;
        if steps > cap {
            return false;
        }
        if tree.with_node(nid, |n| n.is_element()).unwrap_or(false) {
            if nid != sr
                && styles
                    .get(&nid)
                    .is_some_and(|s| s.display == Some(CssDisplay::None))
                && !dom_to_taffy.contains_key(&nid)
                && !solved.flattened.contains_key(&nid)
            {
                continue;
            }
            if !check_elem(nid, None) {
                return false;
            }
            out_doms.push(nid);
            if is_opaque_replaced_leaf(tree, nid) {
                continue;
            }
        }
        stack.extend(render_children(tree, nid).into_iter().rev());
    }
    true
}

/// True iff `a` strictly precedes `b` in composed document pre-order (`a != b`).
fn dom_precedes_composed(tree: &DomTree, a: NodeId, b: NodeId, root_id: NodeId) -> bool {
    if a == b {
        return false;
    }
    let cap = tree.node_slot_count().min(1024);
    let mut pa = Vec::with_capacity(16);
    let mut cur = Some(a);
    while let Some(id) = cur {
        pa.push(id);
        if id == root_id || pa.len() > cap {
            break;
        }
        cur = composed_parent_of(tree, id);
    }
    let mut pb = Vec::with_capacity(16);
    cur = Some(b);
    while let Some(id) = cur {
        pb.push(id);
        if id == root_id || pb.len() > cap {
            break;
        }
        cur = composed_parent_of(tree, id);
    }
    pa.reverse();
    pb.reverse();
    let mut i = 0;
    while i < pa.len() && i < pb.len() && pa[i] == pb[i] {
        i += 1;
    }
    if i == pa.len() {
        return true; // `a` is an ancestor of `b`
    }
    if i == pb.len() || i == 0 {
        return false; // `b` is an ancestor of `a` or disjoint trees
    }
    let lca = pa[i - 1];
    let (ca, cb) = (pa[i], pb[i]);
    for child in render_children(tree, lca) {
        if child == ca {
            return true;
        }
        if child == cb {
            return false;
        }
    }
    false
}

/// Verify that in-place external OOF slot swaps still match composed DOM
/// pre-order relative to every sibling OOF child under each containing block.
pub(crate) fn oof_slot_swaps_preserve_cb_order(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    root_id: NodeId,
    reparent_slot_swaps: &[(
        NodeId,
        diting_taffy::tree::NodeId,
        diting_taffy::tree::NodeId,
    )],
) -> bool {
    if reparent_slot_swaps.is_empty() {
        return true;
    }
    for &(oof_dom, old_oof_t, cb_t) in reparent_slot_swaps {
        if styles.get(&oof_dom).is_none_or(|s| !is_oof_pos(s)) {
            continue;
        }
        let kids = solved.taffy_tree.children_slice(cb_t);
        let Some(pos) = kids.iter().position(|&c| c == old_oof_t) else {
            return false;
        };
        let is_live_oof = |t: diting_taffy::tree::NodeId| -> Option<NodeId> {
            let &d = solved.node_map.get(&t)?;
            if d == oof_dom {
                return None;
            }
            if !styles.get(&d).is_some_and(|s| is_oof_pos(s)) {
                return None;
            }
            tree.with_node(d, |n| n.parent.is_some())
                .unwrap_or(false)
                .then_some(d)
        };
        if let Some(prev_dom) = kids[..pos].iter().rev().find_map(|&t| is_live_oof(t))
            && !dom_precedes_composed(tree, prev_dom, oof_dom, root_id)
        {
            return false;
        }
        if let Some(next_dom) = kids[pos + 1..].iter().find_map(|&t| is_live_oof(t))
            && !dom_precedes_composed(tree, oof_dom, next_dom, root_id)
        {
            return false;
        }
    }
    true
}

/// Collect all element DOM IDs in `root`'s composed subtree (for purging
/// flattened inline entries when hiding an OOF subtree).
pub(crate) fn collect_composed_subtree_elements(
    tree: &DomTree,
    root: NodeId,
    out: &mut Vec<NodeId>,
) {
    let cap = tree.node_slot_count().saturating_add(16);
    let (mut stack, mut steps) = (vec![root], 0usize);
    if !tree.subtree_has_shadow_roots(root) {
        let view = tree.read_view();
        while let Some(nid) = stack.pop() {
            steps += 1;
            if steps > cap {
                break;
            }
            let Some(node) = view.get(nid) else {
                continue;
            };
            if node.is_element() {
                out.push(nid);
                if is_opaque_replaced_leaf_node(node) {
                    continue;
                }
            }
            let mut c = node.first_child;
            while let Some(cid) = c {
                stack.push(cid);
                c = view.get(cid).and_then(|cn| cn.next_sibling);
            }
        }
        return;
    }
    while let Some(nid) = stack.pop() {
        steps += 1;
        if steps > cap {
            break;
        }
        if tree.with_node(nid, |n| n.is_element()).unwrap_or(false) {
            out.push(nid);
            if is_opaque_replaced_leaf(tree, nid) {
                continue;
            }
        }
        stack.extend(render_children(tree, nid));
    }
}

fn find_composed_ancestor_matching(
    tree: &DomTree,
    mut cur: Option<NodeId>,
    root_id: NodeId,
    mut pred: impl FnMut(NodeId) -> bool,
) -> Option<NodeId> {
    let view = tree.read_view();
    let has_shadows = view.has_shadow_roots() && tree.subtree_has_shadow_roots(root_id);
    let cap = view.node_slot_count().saturating_add(16);
    if !has_shadows {
        for _ in 0..cap {
            let c = cur?;
            if pred(c) {
                return Some(c);
            }
            if c == root_id {
                return None;
            }
            cur = view.get(c).and_then(|n| n.parent);
        }
        return None;
    }
    for _ in 0..cap {
        let c = cur?;
        if pred(c) {
            return Some(c);
        }
        if c == root_id {
            return None;
        }
        cur = view.composed_parent(c);
    }
    None
}

pub(crate) fn find_strict_ancestor_in(
    tree: &DomTree,
    node: NodeId,
    ancs: &FxHashSet<NodeId>,
    root_id: NodeId,
) -> Option<NodeId> {
    let start = if !tree.subtree_has_shadow_roots(root_id) {
        parent_of(tree, node)
    } else {
        composed_parent_of(tree, node)
    };
    find_composed_ancestor_matching(tree, start, root_id, |c| ancs.contains(&c))
}

pub(crate) fn is_descendant_of_single(
    tree: &DomTree,
    node: NodeId,
    anc: NodeId,
    root_id: NodeId,
) -> bool {
    find_composed_ancestor_matching(tree, Some(node), root_id, |c| c == anc).is_some()
}

/// Walks plain DOM `parent_of` (NOT `composed_parent_of`) to match
/// `solve_fixup::find_oof_cb_tnid` bit-for-bit on both light and shadow trees.
pub(crate) fn find_oof_cb_dom(
    tree: &DomTree,
    styles: &SharedStyleMap,
    dom_id: NodeId,
    root_id: NodeId,
) -> Option<NodeId> {
    let fixed = styles
        .get(&dom_id)
        .is_some_and(|s| s.position == Some(PositionMode::Fixed));
    let view = tree.read_view();
    let mut cur = view.get(dom_id).and_then(|n| n.parent);
    for _ in 0..view.node_slot_count().saturating_add(16) {
        let nid = cur?;
        if styles.get(&nid).is_some_and(|anc| {
            anc.creates_fixed_containing_block()
                || (!fixed
                    && matches!(
                        anc.position,
                        Some(PositionMode::Relative | PositionMode::Absolute | PositionMode::Fixed)
                    ))
        }) {
            return Some(nid);
        }
        if nid == root_id {
            return None;
        }
        cur = view.get(nid).and_then(|n| n.parent);
    }
    None
}

impl SolvedGeometry {
    /// Sparse per-node style overrides (scrollbars + pseudo overflow) without cloning `shared`.
    pub fn style_overrides(
        &self,
        shared: &SharedStyleMap,
    ) -> FxHashMap<NodeId, Arc<ComputedStyle>> {
        let mut out = FxHashMap::default();
        for (&id, &u) in &self.used_scrollbars {
            if let Some(arc) = shared.get(&id) {
                let mut c = (**arc).clone();
                c.used_scrollbar = Some(u);
                out.insert(id, Arc::new(c));
            }
        }
        for (&tnid, &dom_id) in &self.node_map {
            let Some(base) = shared.get(&dom_id).filter(|s| s.pseudos.is_some()) else {
                continue;
            };
            let (mut mr, mut mb, mut found) = (0.0f32, 0.0f32, false);
            for &c in self.taffy_tree.children_slice(tnid) {
                if matches!(
                    self.taffy_tree.get_node_context(c),
                    Some(TextLeaf::Pseudo { .. })
                ) && let Ok(cl) = self.taffy_tree.layout(c)
                {
                    (mr, mb, found) = (
                        mr.max(cl.location.x + cl.size.width),
                        mb.max(cl.location.y + cl.size.height),
                        true,
                    );
                }
            }
            if !found {
                continue;
            }
            let s = Arc::make_mut(out.entry(dom_id).or_insert_with(|| Arc::clone(base)));
            let (bl, bt) = if s.border_style.is_some() {
                (side_px(s.border_width.left), side_px(s.border_width.top))
            } else {
                (0.0, 0.0)
            };
            let u = s.used_scrollbar.unwrap_or_default();
            if let Some(pp) = s.pseudos.as_mut() {
                pp.overflow_extent =
                    Some([(mr - bl - u.left).max(0.0), (mb - bt - u.top).max(0.0)]);
            }
        }
        out
    }
}

/// Bundled image-hydration inputs forwarded from `sync_layout_incremental_with_network`.
#[derive(Clone, Copy)]
pub(crate) struct ImgHydrateCtx<'a> {
    pub(crate) image_cache: &'a crate::image::PersistentImageCache,
    pub(crate) decode_mode: crate::layout_solve::ImageDecodeMode,
    pub(crate) network_bytes: Option<&'a HashMap<String, Arc<Vec<u8>>>>,
    pub(crate) base_url: Option<&'a str>,
}

/// Hydrate `solved.images` (and `solved.img_srcs` for lazy RGBA upgrade) for
/// any `<img>` nodes inside `subtree_doms` before incremental subtree rebuild,
/// matching `solve_pass`'s image pre-pass bit-for-bit.
pub(crate) fn hydrate_subtree_imgs(
    tree: &DomTree,
    subtree_doms: &[NodeId],
    viewport_width: f32,
    img_ctx: ImgHydrateCtx<'_>,
    solved: &mut SolvedGeometry,
) {
    let mut img_nodes: Vec<NodeId> = Vec::new();
    {
        let view = tree.read_view();
        for &dom_id in subtree_doms {
            if view
                .get(dom_id)
                .and_then(|n| n.as_element())
                .is_some_and(|e| e.local.as_str() == "img")
            {
                img_nodes.push(dom_id);
            }
        }
    }
    if img_nodes.is_empty() {
        return;
    }
    let dims_only = img_ctx.decode_mode == crate::layout_solve::ImageDecodeMode::DimensionsOnly;
    for id in img_nodes {
        let Some(src) =
            crate::replaced::resolve_img_source(tree, id, viewport_width, img_ctx.base_url)
        else {
            solved.images.remove(&id);
            continue;
        };
        if dims_only {
            if let Some((w, h)) = img_ctx
                .image_cache
                .resolve_dimensions(&src, img_ctx.network_bytes)
            {
                solved
                    .images
                    .insert(id, crate::image::DecodedImage::dimensions_only(w, h));
            } else {
                solved.images.remove(&id);
            }
            if solved.images_dims_only {
                if let Some(slot) = solved.img_srcs.iter_mut().find(|(k, _)| *k == id) {
                    slot.1 = src;
                } else {
                    solved.img_srcs.push((id, src));
                }
            }
        } else if let Some(img) = img_ctx
            .image_cache
            .resolve_rgba(&src, img_ctx.network_bytes)
        {
            solved.images.insert(id, (*img).clone());
        } else if let Some((w, h)) = img_ctx
            .image_cache
            .resolve_dimensions(&src, img_ctx.network_bytes)
        {
            solved
                .images
                .insert(id, crate::image::DecodedImage::dimensions_only(w, h));
        } else {
            solved.images.remove(&id);
        }
    }
}
