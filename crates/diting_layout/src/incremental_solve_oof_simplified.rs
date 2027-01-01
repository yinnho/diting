//! Blink LayoutNG Out-Of-Flow `SimplifiedLayout` fast paths for
//! [`crate::incremental_solve::PersistentLayoutSession`].
//!
//! When every layout-dirty DOM node in a frame belongs strictly to one or more
//! already-positioned definite-inset `position: absolute | fixed` element(s)
//! whose containing block geometry did not change (with no scrollable-overflow
//! scrollbar hazard, no `container-type`, and no escaping nested OOFs):
//! - **Tier 1A (O(1) offset-only shift)**: pure `left`/`top`/`right`/`bottom`
//!   change with invariant box size -> updates `style.inset` &
//!   `unrounded.location`, incrementally rounds ONLY the OOF subtree, and
//!   updates `rects` / `local_geom` / `dirty_visual_rects` directly with ZERO
//!   `build_element_with_flags`, ZERO Taffy solve, and ZERO full-tree collect.
//! - **Tier 1B (in-place style-only OOF re-position)**: style-only edit (e.g.
//!   auto-width wrappable text shifting near the edge, `left+right` stretch,
//!   or grid/transformed OOF) -> updates `style` in place and runs
//!   `compute_oof_children_in_place_with_block_measure` with ZERO
//!   `build_element_with_flags`, ZERO CB rebuild, and ZERO `re_solve_taffy`.
//! - **Tier 2 (isolated OOF subtree relayout)**: content / `textContent` /
//!   child / `width` / `padding` edit inside an already-visible OOF -> rebuilds
//!   ONLY that OOF subtree, swaps it in place with
//!   `replace_oof_child_preserving_caches`, and runs
//!   `compute_oof_children_in_place_with_block_measure` with ZERO CB rebuild
//!   and ZERO `re_solve_taffy`.
//!
//! All three tiers preserve every ancestor Taffy cache and keep
//! `last_size_changed = false` so callers patch packed geometry maps in O(1).

use std::cmp::Ordering;

use diting_css::{ComputedStyle, ContainerType, Display as CssDisplay, Overflow, PositionMode};
use diting_dom::tree::{DIRTY_LAYOUT_MASK, DomTree, NodeId};
use diting_taffy::geometry::Point;
use diting_taffy::prelude::{Display, LengthPercentageAuto};
use diting_taffy::style::{Direction, ExpandedLengthPercentageAuto, Position};
use rustc_hash::{FxHashMap, FxHashSet};

use super::oof_simplified_exec::{execute_tier1b, execute_tier2, try_plan_tier1b};
use crate::Rect;
use crate::incremental_solve::PersistentLayoutSession;
use crate::incremental_solve_helpers::{
    ImgHydrateCtx, collect_taffy_subtree, composed_parent_of, find_oof_cb_dom,
    has_definite_oof_insets, is_descendant_of_single, is_opaque_replaced_leaf,
    prune_nested_splice_roots, splice_ancestry_isolated, taffy_ancestor_matches,
};
use crate::layout_solve::SolvedGeometry;
use crate::replaced::pct_height_resolves_view;
use crate::style_tree::SharedStyleMap;
use crate::text::FontBook;
use crate::text_run::{TextLeaf, is_alignment_promote};

const IDENTITY_XF: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

#[inline]
pub(super) fn is_oof_pos(s: &ComputedStyle) -> bool {
    matches!(
        s.position,
        Some(PositionMode::Absolute | PositionMode::Fixed)
    )
}

#[inline]
fn is_table_display_or_tag(
    view: &diting_dom::DomReadView<'_>,
    id: NodeId,
    s: &ComputedStyle,
) -> bool {
    if matches!(
        s.display,
        Some(
            CssDisplay::Table
                | CssDisplay::TableRow
                | CssDisplay::TableCell
                | CssDisplay::TableCaption
        )
    ) {
        return true;
    }
    view.get(id).and_then(|n| n.as_element()).is_some_and(|e| {
        matches!(
            e.local.as_str(),
            "table"
                | "thead"
                | "tbody"
                | "tfoot"
                | "tr"
                | "td"
                | "th"
                | "caption"
                | "col"
                | "colgroup"
                | "button"
                | "noscript"
        )
    })
}

#[inline]
fn has_sizing_keyword(s: &ComputedStyle) -> bool {
    use diting_css::Length as L;
    matches!(s.width, Some(L::MinContent | L::MaxContent | L::FitContent))
        || matches!(
            s.min_width,
            Some(L::MinContent | L::MaxContent | L::FitContent)
        )
        || matches!(
            s.max_width,
            Some(L::MinContent | L::MaxContent | L::FitContent)
        )
        || matches!(
            s.height,
            Some(L::MinContent | L::MaxContent | L::FitContent)
        )
}

#[inline]
fn resolve_simple_inset(v: LengthPercentageAuto, basis: f32) -> Option<f32> {
    match v.expand() {
        ExpandedLengthPercentageAuto::Length(px) => Some(px),
        ExpandedLengthPercentageAuto::Percent(p) => Some(p * basis),
        ExpandedLengthPercentageAuto::Auto | ExpandedLengthPercentageAuto::Calc(_) => None,
    }
}

#[inline]
fn margin_is_fixed_non_auto(m: LengthPercentageAuto) -> bool {
    matches!(
        m.expand(),
        ExpandedLengthPercentageAuto::Length(_) | ExpandedLengthPercentageAuto::Percent(_)
    )
}

/// Build the exact `diting_taffy::Style` that `build_element_inner` would emit
/// for a simple non-replaced, non-table, non-button, definite-inset OOF box
/// without allocating a Taffy node or walking children.
pub(super) fn build_simple_oof_taffy_style(
    tree: &DomTree,
    styles: &SharedStyleMap,
    o: NodeId,
    st: &ComputedStyle,
) -> Option<diting_taffy::Style> {
    if st.pseudos.is_some()
        || has_sizing_keyword(st)
        || is_opaque_replaced_leaf(tree, o)
        || st.float_side.is_some()
    {
        return None;
    }
    let view = tree.read_view();
    if is_table_display_or_tag(&view, o, st) {
        return None;
    }
    let eff_display = if st.display == Some(CssDisplay::Inline) {
        CssDisplay::Block
    } else {
        st.display.unwrap_or(CssDisplay::Block)
    };
    let pct_h = matches!(
        st.height,
        Some(diting_css::Length::Percent(_) | diting_css::Length::Calc { .. })
    ) && pct_height_resolves_view(&view, styles, o, None);
    let mut ts = crate::style_map::to_taffy_style_with_display(st, eff_display, pct_h);
    crate::scrollbars::apply(tree, styles, o, st, &mut ts);
    if is_alignment_promote(&ts, st) || crate::style_map::is_vert_rtl_promote(&ts, st) {
        return None;
    }
    Some(ts)
}

/// True when `o` (and its viewport) cannot flip a viewport scrollbar across an
/// OOF move/resize.
pub(super) fn viewport_scrollbar_safe_for_oof(
    tree: &DomTree,
    styles: &SharedStyleMap,
    root_id: NodeId,
    viewport: (f32, f32),
    last_vp_sb: diting_css::UsedScrollbar,
    old_rect: Option<Rect>,
    new_rect: Option<Rect>,
) -> bool {
    if crate::scrollbars::active_bars_suppressed() {
        return true;
    }
    let Some(rs) = styles.get(&root_id) else {
        return false;
    };
    let body_ov = if rs.resolved_overflow() == (Overflow::Visible, Overflow::Visible) {
        tree.children(root_id)
            .into_iter()
            .find(|c| {
                tree.with_node(*c, |n| {
                    n.as_element()
                        .is_some_and(|e| (*e.local).eq_ignore_ascii_case("body"))
                })
                .unwrap_or(false)
            })
            .and_then(|b| styles.get(&b))
            .filter(|bs| bs.display != Some(CssDisplay::None))
            .map(|bs| bs.resolved_overflow())
            .unwrap_or((Overflow::Visible, Overflow::Visible))
    } else {
        rs.resolved_overflow()
    };
    let (ox, oy) = body_ov;
    let check_h = matches!(ox, Overflow::Visible | Overflow::Auto);
    let check_v = matches!(oy, Overflow::Visible | Overflow::Auto);
    if !check_h && !check_v {
        return true;
    }
    let lim_x = viewport.0 - last_vp_sb.right - last_vp_sb.left - 0.5;
    let lim_y = viewport.1 - last_vp_sb.bottom - last_vp_sb.top - 0.5;
    for r in [old_rect, new_rect].into_iter().flatten() {
        if check_h && r.x + r.width > lim_x {
            return false;
        }
        if check_v && r.y + r.height > lim_y {
            return false;
        }
    }
    true
}

/// Find the exact insertion index for a newly shown OOF element `d` whose
/// containing block `cb_dom` is a strict ancestor ABOVE its composed parent
/// (matching `solve_fixup::reparent_out_of_flow_subset`, which appends
/// reparented OOFs after direct children in composed pre-order).
pub(crate) fn find_reparented_oof_insert_idx(
    tree: &DomTree,
    node_map: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    cb_dom: NodeId,
    cb_kids: &[diting_taffy::tree::NodeId],
    d: NodeId,
    root_id: NodeId,
) -> Option<usize> {
    // Trailing reparented OOF children are those whose composed parent != cb_dom.
    let mut tail_start = cb_kids.len();
    while tail_start > 0 {
        let kid = cb_kids[tail_start - 1];
        let Some(&kid_dom) = node_map.get(&kid) else {
            break;
        };
        if composed_parent_of(tree, kid_dom) == Some(cb_dom) {
            break;
        }
        tail_start -= 1;
    }
    for (idx, &kid) in cb_kids.iter().enumerate().skip(tail_start) {
        let &kid_dom = node_map.get(&kid)?;
        if crate::solve_fixup::composed_preorder_cmp(tree, d, kid_dom, root_id)? == Ordering::Less {
            return Some(idx);
        }
    }
    Some(cb_kids.len())
}

/// Handle `display: none <-> visible` OOF toggles in `detect_oof_child_toggles`
/// whose containing block `cb_dom` is a strict ancestor ABOVE `d`'s direct
/// composed parent `p` (e.g., tooltip inside a `position: static` wrapper under
/// a `position: relative` container).
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_ancestor_cb_oof_toggle(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    used_parents: &mut FxHashSet<diting_taffy::tree::NodeId>,
    d: NodeId,
    p: NodeId,
    cb_dom: NodeId,
    st: &ComputedStyle,
    root_id: NodeId,
) -> Option<crate::incremental_solve_helpers::OofToggleOp> {
    use crate::incremental_solve_helpers::{OofToggleOp, is_flex_or_grid};
    if cb_dom == root_id || solved.flattened.contains_key(&cb_dom) {
        return None;
    }
    let &cb_tnid = dom_to_taffy.get(&cb_dom)?;
    if !used_parents.insert(cb_tnid) || solved.run_wrappers.contains(&cb_tnid) {
        return None;
    }
    let cb_st = styles.get(&cb_dom)?;
    if matches!(
        cb_st.display,
        Some(
            CssDisplay::Table
                | CssDisplay::TableRow
                | CssDisplay::TableCell
                | CssDisplay::TableCaption
        )
    ) {
        return None;
    }
    let cb_ts = solved.taffy_tree.style(cb_tnid).ok()?;
    if is_alignment_promote(cb_ts, cb_st) {
        return None;
    }
    if !splice_ancestry_isolated(tree, styles, solved, cb_dom, root_id) {
        return None;
    }
    if !crate::scrollbars::active_bars_suppressed()
        && !crate::scrollbars::collect_auto_scrollbar_ancestors(tree, styles, &[d], root_id)
            .is_empty()
    {
        return None;
    }
    for &bar_dom in solved.used_scrollbars.keys() {
        if bar_dom != root_id
            && (bar_dom == cb_dom
                || is_descendant_of_single(tree, bar_dom, cb_dom, root_id)
                || is_descendant_of_single(tree, cb_dom, bar_dom, root_id))
        {
            return None;
        }
    }
    // Verify `p` (direct composed parent of `d`) has no run-wrapper or
    // adjacent block margin-collapsing hazard around `d`.
    if let Some(&p_t) = dom_to_taffy.get(&p) {
        if solved
            .taffy_tree
            .children_slice(p_t)
            .iter()
            .any(|k| solved.run_wrappers.contains(k))
        {
            return None;
        }
        if styles.get(&p).is_some_and(|ps| !is_flex_or_grid(ps)) {
            let p_kids = if tree.subtree_has_shadow_roots(root_id) {
                crate::composed::render_children(tree, p)
            } else {
                tree.children(p)
            };
            let d_pos = p_kids.iter().position(|&c| c == d)?;
            let view = tree.read_view();
            let has_inflow_before = p_kids[..d_pos].iter().any(|&sib| {
                view.get(sib).is_some_and(|n| {
                    n.is_element()
                        && styles
                            .get(&sib)
                            .is_none_or(|s| s.display != Some(CssDisplay::None) && !is_oof_pos(s))
                })
            });
            let has_inflow_after = p_kids[d_pos + 1..].iter().any(|&sib| {
                view.get(sib).is_some_and(|n| {
                    n.is_element()
                        && styles
                            .get(&sib)
                            .is_none_or(|s| s.display != Some(CssDisplay::None) && !is_oof_pos(s))
                })
            });
            if has_inflow_before && has_inflow_after {
                return None;
            }
        }
    }
    if st.display == Some(CssDisplay::None) {
        let &old_tnid = dom_to_taffy.get(&d)?;
        if solved.taffy_tree.parent(old_tnid) != Some(cb_tnid) {
            return None;
        }
        for &oof_dom in solved.static_pos.keys() {
            if oof_dom == d || is_descendant_of_single(tree, oof_dom, d, root_id) {
                return None;
            }
        }
        Some(OofToggleOp::Hide {
            d_dom: d,
            old_tnid,
            parent_tnid: cb_tnid,
        })
    } else {
        let cb_kids = solved.taffy_tree.children_slice(cb_tnid);
        let insert_idx =
            find_reparented_oof_insert_idx(tree, &solved.node_map, cb_dom, cb_kids, d, root_id)?;
        Some(OofToggleOp::Show {
            d_dom: d,
            parent_tnid: cb_tnid,
            insert_idx,
        })
    }
}

pub(super) struct OofTarget {
    pub(super) o_dom: NodeId,
    pub(super) old_tnid: diting_taffy::tree::NodeId,
    pub(super) cb_dom: Option<NodeId>,
    pub(super) cb_tnid: diting_taffy::tree::NodeId,
    pub(super) child_idx: usize,
}

struct Tier1APlan {
    o_dom: NodeId,
    tnid: diting_taffy::tree::NodeId,
    cb_raw_origin: (f32, f32),
    cb_cum: (f32, f32),
    new_inset: diting_taffy::geometry::Rect<LengthPercentageAuto>,
    new_ul_loc: Point<f32>,
    sub_tnids: Vec<diting_taffy::tree::NodeId>,
}

/// Attempt Blink LayoutNG-style Out-Of-Flow `SimplifiedLayout` (Tier 1A ->
/// Tier 1B -> Tier 2) when ALL dirty layout nodes lie strictly within one or
/// more already-positioned definite-inset OOF elements whose containing blocks
/// are unchanged.
///
/// Returns `Some(true)` on success (caller clears dirty bits & finishes frame
/// immediately), or `None` to fall back cleanly with zero mutations to `self`.
#[allow(clippy::too_many_arguments)]
pub(in crate::incremental_solve) fn try_oof_simplified_layout(
    sess: &mut PersistentLayoutSession,
    tree: &DomTree,
    fonts: &FontBook,
    viewport: (f32, f32),
    img_ctx: ImgHydrateCtx<'_>,
    dirty_nodes: &[NodeId],
    pending_removed: &[NodeId],
    svg_visual_roots: &[NodeId],
    icb_node: diting_taffy::tree::NodeId,
    root_id: NodeId,
) -> Option<bool> {
    if dirty_nodes.is_empty() {
        return None;
    }
    let styles = sess.style_tree.styles();
    let solved = sess.solved.as_ref()?;
    let dom_to_taffy = &sess.dom_to_taffy;

    // Step 1: Map every dirty node to an already-boxed definite-inset OOF root.
    let mut oof_roots: Vec<NodeId> = Vec::with_capacity(dirty_nodes.len().min(8));
    let has_shadows = tree.subtree_has_shadow_roots(root_id);
    let cap = tree.node_slot_count().saturating_add(16);
    for &d in dirty_nodes {
        let mut cur = Some(d);
        let mut found = None;
        for _ in 0..cap {
            let Some(id) = cur else { break };
            if id == root_id {
                break;
            }
            if let Some(st) = styles.get(&id)
                && is_oof_pos(st)
                && st.display != Some(CssDisplay::None)
                && !st.display_contents
                && st.container_type == ContainerType::Normal
                && has_definite_oof_insets(st)
                && !solved.static_pos.contains_key(&id)
                && dom_to_taffy.get(&id).is_some_and(|&t| {
                    solved.taffy_tree.style(t).is_ok_and(|ts| {
                        ts.position == Position::Absolute && ts.display != Display::None
                    })
                })
            {
                found = Some(id);
                break;
            }
            cur = if has_shadows {
                composed_parent_of(tree, id)
            } else {
                tree.with_node(id, |n| n.parent).flatten()
            };
        }
        let o = found?;
        if !oof_roots.contains(&o) {
            oof_roots.push(o);
        }
    }
    prune_nested_splice_roots(tree, &mut oof_roots, root_id);
    if oof_roots.is_empty() {
        return None;
    }

    // Reject if any active auto-scrollbar ancestor or used_scrollbar overlaps.
    if !crate::scrollbars::active_bars_suppressed() {
        let auto_ancs =
            crate::scrollbars::collect_auto_scrollbar_ancestors(tree, styles, &oof_roots, root_id);
        if !auto_ancs.is_empty() {
            return None;
        }
    }

    let mut targets: Vec<OofTarget> = Vec::with_capacity(oof_roots.len());
    let mut old_tnids: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
    for &o_dom in &oof_roots {
        let &old_tnid = dom_to_taffy.get(&o_dom)?;
        if solved.flattened.contains_key(&o_dom) {
            return None;
        }
        let cb_dom = find_oof_cb_dom(tree, styles, o_dom, root_id);
        let cb_tnid = cb_dom
            .and_then(|c| dom_to_taffy.get(&c).copied())
            .unwrap_or(icb_node);
        if solved.taffy_tree.parent(old_tnid) != Some(cb_tnid) {
            return None;
        }
        if !solved
            .taffy_tree
            .can_solve_oof_parent_in_place(cb_tnid, icb_node)
        {
            return None;
        }
        let child_idx = solved
            .taffy_tree
            .children_slice(cb_tnid)
            .iter()
            .position(|&c| c == old_tnid)?;
        if let Some(cb) = cb_dom
            && cb != root_id
        {
            if !splice_ancestry_isolated(tree, styles, solved, o_dom, root_id) {
                return None;
            }
            for &bar_dom in solved.used_scrollbars.keys() {
                if bar_dom != root_id
                    && (bar_dom == o_dom
                        || bar_dom == cb
                        || is_descendant_of_single(tree, bar_dom, o_dom, root_id)
                        || is_descendant_of_single(tree, cb, bar_dom, root_id))
                {
                    return None;
                }
            }
        }
        for &sp_dom in solved.static_pos.keys() {
            if sp_dom == o_dom || is_descendant_of_single(tree, sp_dom, o_dom, root_id) {
                return None;
            }
        }
        old_tnids.insert(old_tnid);
        targets.push(OofTarget {
            o_dom,
            old_tnid,
            cb_dom,
            cb_tnid,
            child_idx,
        });
    }

    // Any removed boxed/flattened node must lie strictly inside one of `old_tnids`.
    for &rm in pending_removed {
        if let Some(&t) = dom_to_taffy.get(&rm)
            && !taffy_ancestor_matches(&solved.taffy_tree, Some(t), |a| old_tnids.contains(&a))
        {
            return None;
        }
        if let Some(kids) = solved.flattened.get(&rm)
            && !kids.iter().all(|&k| {
                taffy_ancestor_matches(&solved.taffy_tree, Some(k), |a| old_tnids.contains(&a))
            })
        {
            return None;
        }
    }

    // Check if every dirty node is strictly one of `oof_roots` itself with no
    // child/structural mutations (eligible for Tier 1A / Tier 1B!).
    let only_oof_roots_style_dirty = pending_removed.is_empty()
        && !sess.pending_structural_change
        && dirty_nodes.len() == oof_roots.len()
        && dirty_nodes.iter().all(|d| oof_roots.contains(d))
        && {
            let view = tree.read_view();
            oof_roots.iter().all(|&o| {
                let mut c = view.get(o).and_then(|n| n.first_child);
                while let Some(cid) = c {
                    if (view.dirty_bits(cid) & DIRTY_LAYOUT_MASK) != 0 {
                        return false;
                    }
                    c = view.get(cid).and_then(|n| n.next_sibling);
                }
                true
            })
        };

    // ------------------------------------------------------------------------
    // TIER 1A: Pure O(1) OOF offset shift (ZERO build, ZERO Taffy solve, ZERO collect!)
    // ------------------------------------------------------------------------
    if only_oof_roots_style_dirty
        && let Some(tier1a_plans) = try_plan_tier1a(
            sess, tree, styles, fonts, solved, &targets, icb_node, root_id, viewport,
        )
    {
        return Some(execute_tier1a(sess, tier1a_plans, svg_visual_roots));
    }

    // ------------------------------------------------------------------------
    // TIER 1B: Style-only in-place OOF re-position (ZERO build, ZERO re_solve_taffy!)
    // ------------------------------------------------------------------------
    if only_oof_roots_style_dirty
        && let Some(tier1b_plans) = try_plan_tier1b(
            tree,
            styles,
            fonts,
            solved,
            &targets,
            icb_node,
            root_id,
            viewport,
            sess.last_vp_scrollbar,
            &sess.output.rects,
        )
    {
        if let Some(ok) = execute_tier1b(
            sess,
            tree,
            fonts,
            viewport,
            tier1b_plans,
            svg_visual_roots,
            icb_node,
            root_id,
        ) {
            return Some(ok);
        }
        return None;
    }

    // ------------------------------------------------------------------------
    // TIER 2: Isolated OOF subtree rebuild + in-place OOF layout (ZERO CB rebuild!)
    // ------------------------------------------------------------------------
    execute_tier2(
        sess,
        tree,
        fonts,
        viewport,
        img_ctx,
        &targets,
        pending_removed,
        svg_visual_roots,
        icb_node,
        root_id,
    )
}

/// Verify that `o_dom`'s current direct DOM children and baked `TextLeaf::Run`
/// / `TextLeaf::Word` leaves under `old_tnid` still match `o_dom`'s live DOM
/// text & resolved text context (so `textContent` / `Text.data` / child /
/// font-size / line-height / white-space / color / text-transform edits route
/// cleanly to Tier 2 subtree rebuild instead of reusing stale text leaves).
pub(super) fn oof_text_children_match_style(
    tree: &DomTree,
    styles: &SharedStyleMap,
    fonts: &FontBook,
    solved: &SolvedGeometry,
    o_dom: NodeId,
    old_tnid: diting_taffy::tree::NodeId,
    st: &ComputedStyle,
) -> bool {
    let kids = solved.taffy_tree.children_slice(old_tnid);
    // Verify DOM text / child shape still matches the built Taffy children so
    // an in-place `Text` mutation (even when `pending_structural_change` wasn't
    // flagged) can NEVER reuse a stale `TextLeaf::Run`.
    {
        let view = tree.read_view();
        if view.shadow_root(o_dom).is_some() {
            return false;
        }
        let mut text_count = 0usize;
        let mut elem_count = 0usize;
        let mut single_text: Option<&str> = None;
        let mut c = view.get(o_dom).and_then(|n| n.first_child);
        while let Some(cid) = c {
            let Some(cn) = view.get(cid) else {
                return false;
            };
            if let Some(t) = cn.text_content_of_text_node() {
                text_count += 1;
                if text_count == 1 {
                    single_text = Some(t);
                }
            } else if cn.is_element() {
                elem_count += 1;
            }
            c = cn.next_sibling;
        }
        if text_count == 0 && elem_count == 0 {
            if !kids.is_empty() {
                return false;
            }
        } else if elem_count == 0 && text_count == 1 {
            let t = single_text.unwrap_or("");
            let ws = st.white_space.unwrap_or(diting_css::WhiteSpace::Normal);
            if kids.is_empty() {
                if !t.trim().is_empty() || ws.preserves_spaces() || ws.preserves_newlines() {
                    return false;
                }
            } else if kids.len() == 1 {
                match solved.taffy_tree.get_node_context(kids[0]) {
                    Some(TextLeaf::Run { text, .. }) if text.as_str() == t => {}
                    _ => return false,
                }
            } else {
                return false;
            }
        } else if text_count > 0 {
            // Multiple text nodes or mixed text+element children: conservatively
            // route to Tier 2 unless every non-whitespace text is empty.
            let any_non_ws = {
                let mut cur = view.get(o_dom).and_then(|n| n.first_child);
                let mut found = false;
                while let Some(cid) = cur {
                    let Some(cn) = view.get(cid) else { break };
                    if let Some(t) = cn.text_content_of_text_node()
                        && !t.trim().is_empty()
                    {
                        found = true;
                        break;
                    }
                    cur = cn.next_sibling;
                }
                found
            };
            if any_non_ws {
                return false;
            }
        }
    }
    if kids.is_empty() {
        return true;
    }
    if st.text_transform.is_some()
        || st.text_overflow == Some(diting_css::TextOverflow::Ellipsis)
        || st.clamp_lines().is_some()
    {
        return false;
    }
    let ctx = crate::text_ctx::resolve_text_context_for_children_of(tree, o_dom, styles, fonts);
    let expected_align = st
        .physical_text_align()
        .unwrap_or(diting_css::TextAlign::Left);
    let check_leaf = |t: diting_taffy::tree::NodeId| -> bool {
        match solved.taffy_tree.get_node_context(t) {
            Some(TextLeaf::Run {
                font_size,
                bold,
                color,
                line_height,
                decorations,
                mono,
                word_spacing,
                ws,
                align,
                ellipsis,
                line_clamp,
                small_caps,
                han,
                ..
            }) => {
                font_size.to_bits() == ctx.font_size.to_bits()
                    && *bold == ctx.bold
                    && *color == ctx.color
                    && line_height.to_bits() == ctx.line_height.to_bits()
                    && *decorations == ctx.decorations
                    && *mono == ctx.mono
                    && word_spacing.to_bits() == ctx.word_spacing.to_bits()
                    && *ws == ctx.white_space
                    && *align == expected_align
                    && !*ellipsis
                    && line_clamp.is_none()
                    && *small_caps == ctx.small_caps
                    && *han == ctx.han
            }
            Some(TextLeaf::Word {
                font_size,
                bold,
                color,
                line_height,
                decorations,
                mono,
                han,
                ..
            }) => {
                font_size.to_bits() == ctx.font_size.to_bits()
                    && *bold == ctx.bold
                    && *color == ctx.color
                    && line_height.to_bits() == ctx.line_height.to_bits()
                    && *decorations == ctx.decorations
                    && *mono == ctx.mono
                    && ctx.white_space == diting_css::WhiteSpace::Normal
                    && !ctx.small_caps
                    && *han == ctx.han
            }
            _ => true,
        }
    };
    for &k in kids {
        if !check_leaf(k) {
            return false;
        }
        if solved.run_wrappers.contains(&k) {
            for &wk in solved.taffy_tree.children_slice(k) {
                if !check_leaf(wk) {
                    return false;
                }
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn try_plan_tier1a(
    sess: &PersistentLayoutSession,
    tree: &DomTree,
    styles: &SharedStyleMap,
    fonts: &FontBook,
    solved: &SolvedGeometry,
    targets: &[OofTarget],
    icb_node: diting_taffy::tree::NodeId,
    root_id: NodeId,
    viewport: (f32, f32),
) -> Option<Vec<Tier1APlan>> {
    let mut plans = Vec::with_capacity(targets.len());
    let mut all_sub_doms: FxHashSet<NodeId> = FxHashSet::default();
    let ink = sess.output.text_ink_extent;

    for tgt in targets {
        let st = styles.get(&tgt.o_dom)?;
        if st.effective_transform().is_some() {
            return None;
        }
        let cb_ts = solved.taffy_tree.style(tgt.cb_tnid).ok()?;
        if cb_ts.display == Display::Grid {
            return None;
        }
        let (area, cb_dir, cb_cum) =
            solved
                .taffy_tree
                .oof_positioning_area(tgt.cb_tnid, icb_node, viewport.0)?;
        if cb_dir != Direction::Ltr {
            return None;
        }
        let cb_raw_origin = if let Some(cb) = tgt.cb_dom {
            let &(cb_r, cb_xf) = sess.output.local_geom.get(&cb)?;
            if cb_xf != IDENTITY_XF {
                return None;
            }
            (cb_r.x, cb_r.y)
        } else {
            let icb_ul = solved.taffy_tree.unrounded_layout(icb_node);
            (icb_ul.location.x, icb_ul.location.y)
        };

        let new_ts = build_simple_oof_taffy_style(tree, styles, tgt.o_dom, st)?;
        let old_ts = solved.taffy_tree.style(tgt.old_tnid).ok()?;
        if old_ts.position != Position::Absolute
            || new_ts.position != Position::Absolute
            || old_ts.direction != Direction::Ltr
            || old_ts.justify_self.is_some()
            || old_ts.align_self.is_some()
        {
            return None;
        }
        let mut probe_ts = old_ts.clone();
        probe_ts.inset = new_ts.inset;
        if probe_ts != new_ts
            || !oof_text_children_match_style(
                tree,
                styles,
                fonts,
                solved,
                tgt.o_dom,
                tgt.old_tnid,
                st,
            )
        {
            return None;
        }
        // Reject auto margins or calc margins.
        if !margin_is_fixed_non_auto(old_ts.margin.left)
            || !margin_is_fixed_non_auto(old_ts.margin.right)
            || !margin_is_fixed_non_auto(old_ts.margin.top)
            || !margin_is_fixed_non_auto(old_ts.margin.bottom)
        {
            return None;
        }
        // Reject inset-stretched sizing on either axis.
        let horiz_stretch_old = !old_ts.inset.left.is_auto()
            && !old_ts.inset.right.is_auto()
            && old_ts.size.width.is_auto();
        let horiz_stretch_new = !new_ts.inset.left.is_auto()
            && !new_ts.inset.right.is_auto()
            && new_ts.size.width.is_auto();
        let vert_stretch_old = !old_ts.inset.top.is_auto()
            && !old_ts.inset.bottom.is_auto()
            && old_ts.size.height.is_auto();
        let vert_stretch_new = !new_ts.inset.top.is_auto()
            && !new_ts.inset.bottom.is_auto()
            && new_ts.size.height.is_auto();
        if horiz_stretch_old || horiz_stretch_new || vert_stretch_old || vert_stretch_new {
            return None;
        }

        // Verify horizontal size cannot change due to text wrapping when `left`/`right` change.
        let horiz_inset_changed =
            new_ts.inset.left != old_ts.inset.left || new_ts.inset.right != old_ts.inset.right;
        if horiz_inset_changed && new_ts.size.width.is_auto() {
            let kids = solved.taffy_tree.children_slice(tgt.old_tnid);
            let non_wrapping = kids.is_empty()
                || kids.iter().all(|&k| {
                    matches!(
                        solved.taffy_tree.get_node_context(k),
                        Some(TextLeaf::Run { ws, .. }) if ws.no_soft_wrap()
                    )
                });
            if !non_wrapping {
                return None;
            }
        }

        let ul = solved.taffy_tree.unrounded_layout(tgt.old_tnid);
        let new_x = if let Some(l) = resolve_simple_inset(new_ts.inset.left, area.size.width) {
            area.offset.x + l + ul.margin.left
        } else {
            let r = resolve_simple_inset(new_ts.inset.right, area.size.width)?;
            area.offset.x + area.size.width - r - ul.size.width - ul.margin.right
        };
        let new_y = if let Some(t) = resolve_simple_inset(new_ts.inset.top, area.size.height) {
            area.offset.y + t + ul.margin.top
        } else {
            let b = resolve_simple_inset(new_ts.inset.bottom, area.size.height)?;
            area.offset.y + area.size.height - b - ul.size.height - ul.margin.bottom
        };

        let old_rect = sess.output.rects.get(&tgt.o_dom).copied();
        let new_rect = Rect {
            x: cb_raw_origin.0 + new_x,
            y: cb_raw_origin.1 + new_y,
            width: ul.size.width,
            height: ul.size.height,
        };
        if !viewport_scrollbar_safe_for_oof(
            tree,
            styles,
            root_id,
            viewport,
            sess.last_vp_scrollbar,
            old_rect,
            Some(new_rect),
        ) {
            return None;
        }

        // Validate subtree simplicity (no pseudos, flattened owners, transforms,
        // baseline shifts, or text touching global `text_ink_extent` max).
        let sub_tnids = collect_taffy_subtree(&solved.taffy_tree, tgt.old_tnid);
        let mut has_text = false;
        for &t in &sub_tnids {
            if !solved.baseline_shifts.is_empty() && solved.baseline_shifts.contains_key(&t) {
                return None;
            }
            if sess.collect_cache.flattened_index_ready
                && sess.collect_cache.kid_to_flattened.contains_key(&t)
            {
                return None;
            }
            match solved.taffy_tree.get_node_context(t) {
                Some(TextLeaf::Pseudo { .. }) => return None,
                Some(TextLeaf::Run { .. } | TextLeaf::Word { .. }) => has_text = true,
                _ => {}
            }
            if let Some(&dom_id) = solved.node_map.get(&t) {
                if solved.flattened.contains_key(&dom_id) || solved.static_pos.contains_key(&dom_id)
                {
                    return None;
                }
                if styles
                    .get(&dom_id)
                    .is_some_and(|s| s.effective_transform().is_some())
                {
                    return None;
                }
                all_sub_doms.insert(dom_id);
            }
        }
        if has_text
            && let Some(or) = old_rect
            && ((or.x + or.width >= ink.0 - 1.0 && new_rect.x + new_rect.width < or.x + or.width)
                || (or.y + or.height >= ink.1 - 1.0
                    && new_rect.y + new_rect.height < or.y + or.height))
        {
            // Moving text inward away from the page ink boundary could shrink
            // `text_ink_extent`; let Tier 1B + collect recompute exact ink_extent.
            return None;
        }

        plans.push(Tier1APlan {
            o_dom: tgt.o_dom,
            tnid: tgt.old_tnid,
            cb_raw_origin,
            cb_cum,
            new_inset: new_ts.inset,
            new_ul_loc: Point { x: new_x, y: new_y },
            sub_tnids,
        });
    }

    // Any external paint-dirty node outside `all_sub_doms` needs `collect_into_output` (Tier 1B).
    if sess
        .pending_dirty_paint
        .iter()
        .any(|p| !all_sub_doms.contains(p))
    {
        return None;
    }

    Some(plans)
}

fn execute_tier1a(
    sess: &mut PersistentLayoutSession,
    plans: Vec<Tier1APlan>,
    svg_visual_roots: &[NodeId],
) -> bool {
    let solved_mut = sess.solved.as_mut().expect("checked Some");
    sess.output.dirty_visual_rects.clear();

    for plan in plans {
        let _ = solved_mut
            .taffy_tree
            .update_oof_inset_and_reposition_preserving_caches(
                plan.tnid,
                plan.new_inset,
                plan.new_ul_loc,
                plan.cb_cum,
            );
        // Recompute exact raw_rect top-down over the OOF subtree and invalidate
        // its `SubtreeCollectCache` entries so any future ancestor collect stays exact.
        let mut stack: Vec<(diting_taffy::tree::NodeId, (f32, f32))> =
            Vec::with_capacity(plan.sub_tnids.len());
        stack.push((plan.tnid, plan.cb_raw_origin));
        while let Some((t, parent_raw)) = stack.pop() {
            if let Some(e) = sess.collect_cache.entries.get_mut(usize::from(t)) {
                e.entry_gen = 0;
            }
            let ul = solved_mut.taffy_tree.unrounded_layout(t);
            let raw_abs = (parent_raw.0 + ul.location.x, parent_raw.1 + ul.location.y);
            if let Some(&dom_id) = solved_mut.node_map.get(&t) {
                let strut_pad = match solved_mut.taffy_tree.get_node_context(t) {
                    Some(TextLeaf::Replaced { strut_descent }) => *strut_descent,
                    _ => 0.0,
                };
                let new_r = Rect {
                    x: raw_abs.0,
                    y: raw_abs.1,
                    width: ul.size.width,
                    height: ul.size.height - strut_pad,
                };
                let prev = sess.output.rects.insert(dom_id, new_r);
                if prev != Some(new_r) || sess.pending_dirty_paint.contains(&dom_id) {
                    if let Some(old_r) = prev
                        && old_r != new_r
                        && (old_r.width > 0.0 || old_r.height > 0.0)
                    {
                        sess.output.dirty_visual_rects.push(old_r);
                    }
                    if new_r.width > 0.0 || new_r.height > 0.0 {
                        sess.output.dirty_visual_rects.push(new_r);
                    }
                }
                sess.output.local_geom.insert(dom_id, (new_r, IDENTITY_XF));
                sess.last_override_dirty_doms.push(dom_id);
            } else if matches!(
                solved_mut.taffy_tree.get_node_context(t),
                Some(TextLeaf::Run { .. } | TextLeaf::Word { .. })
            ) {
                sess.output.text_ink_extent.0 =
                    sess.output.text_ink_extent.0.max(raw_abs.0 + ul.size.width);
                sess.output.text_ink_extent.1 = sess
                    .output
                    .text_ink_extent
                    .1
                    .max(raw_abs.1 + ul.size.height);
            }
            let kids = solved_mut.taffy_tree.children_slice(t);
            for &kid in kids.iter().rev() {
                stack.push((kid, raw_abs));
            }
        }
        let _ = plan.o_dom;
    }

    for &svg_root in svg_visual_roots {
        if let Some(&r) = sess.output.rects.get(&svg_root)
            && (r.width > 0.0 || r.height > 0.0)
        {
            sess.output.dirty_visual_rects.push(r);
        }
    }
    sess.last_size_changed = false;
    #[cfg(test)]
    {
        sess.last_oof_simplified_tier = 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diting_fonts::font_book;
    use crate::image::PersistentImageCache;
    use crate::layout_solve::ImageDecodeMode;
    use crate::{
        ShadowStyleGroup, compute_styles_shadow_scoped_within_cached_shared, compute_styles_timed,
        layout_collect_geometry, layout_solve, layout_solve_rooted,
    };
    use diting_css::{CssMediaType, parse_stylesheet_full};
    use diting_dom::ShadowRootMode;
    use diting_dom::tree::NodeData;
    use diting_dom::tree_sink::parse_html;
    use diting_html5ever::{LocalName, QualName, ns};

    fn make_el(dom: &DomTree, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let id = dom.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from(tag)),
            attrs: Vec::new(),
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        for &(k, v) in attrs {
            dom.set_attribute_noted(id, k, v);
        }
        id
    }

    #[allow(clippy::too_many_arguments)]
    fn assert_layout_matches_cold(
        session: &mut PersistentLayoutSession,
        tree: &DomTree,
        rules: &[diting_css::ParsedRule],
        kf: &diting_css::KeyframesMap,
        fonts: &FontBook,
        vp: (f32, f32),
        img_cache: &PersistentImageCache,
        css_key: Option<u64>,
        label: &str,
    ) {
        let _ = session.sync_styles(tree, rules, kf, None, &[], vp, css_key);
        let inc_out = session
            .sync_layout_incremental(tree, fonts, vp, img_cache, ImageDecodeMode::DimensionsOnly)
            .clone();
        let cold_styles = compute_styles_timed(tree, rules, kf, None, &[], vp, None);
        let cold_solved = layout_solve(tree, &cold_styles, fonts, vp.0, vp.1, None, None);
        let (cold_rects, cold_order, cold_local, _) =
            layout_collect_geometry(tree, &cold_styles, fonts, &cold_solved, vp.0);

        assert_eq!(inc_out.rects.len(), cold_rects.len(), "[{label}] rect len");
        for (nid, r) in &cold_rects {
            assert_eq!(
                inc_out.rects.get(nid),
                Some(r),
                "[{label}] Rect mismatch on {nid}"
            );
        }
        assert_eq!(inc_out.paint_order, cold_order, "[{label}] paint_order");
        assert_eq!(
            inc_out.local_geom.len(),
            cold_local.len(),
            "[{label}] local_geom len"
        );
        for (nid, lg) in &cold_local {
            assert_eq!(
                inc_out.local_geom.get(nid),
                Some(lg),
                "[{label}] local_geom mismatch on {nid}"
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn assert_shadow_layout_matches_cold(
        session: &mut PersistentLayoutSession,
        tree: &DomTree,
        root: NodeId,
        outer_rules: &[diting_css::ParsedRule],
        groups: &[ShadowStyleGroup<'_>],
        kf: &diting_css::KeyframesMap,
        fonts: &FontBook,
        vp: (f32, f32),
        img_cache: &PersistentImageCache,
        label: &str,
    ) {
        let _ = session.sync_styles_shadow_scoped(
            tree,
            outer_rules,
            groups,
            kf,
            None,
            &[],
            vp,
            Some(0x25A0),
        );
        let inc_out = session
            .sync_layout_incremental(tree, fonts, vp, img_cache, ImageDecodeMode::DimensionsOnly)
            .clone();

        let mut combined = outer_rules.to_vec();
        let mut ranges = Vec::new();
        for g in groups {
            let s = combined.len();
            combined.extend_from_slice(g.rules);
            ranges.push((s, combined.len(), g.roots.to_vec()));
        }
        let cold_styles = compute_styles_shadow_scoped_within_cached_shared(
            tree,
            &combined,
            kf,
            None,
            root,
            &[],
            &ranges,
            vp,
            None,
        );
        let cold_solved = layout_solve_rooted(
            tree,
            &cold_styles,
            fonts,
            vp.0,
            vp.1,
            None,
            None,
            Some(root),
        );
        let (cold_rects, cold_order, cold_local, _) =
            layout_collect_geometry(tree, &cold_styles, fonts, &cold_solved, vp.0);

        assert_eq!(inc_out.rects.len(), cold_rects.len(), "[{label}] rect len");
        for (nid, r) in &cold_rects {
            assert_eq!(
                inc_out.rects.get(nid),
                Some(r),
                "[{label}] Rect mismatch on {nid}"
            );
        }
        assert_eq!(inc_out.paint_order, cold_order, "[{label}] paint_order");
        assert_eq!(
            inc_out.local_geom.len(),
            cold_local.len(),
            "[{label}] local_geom len"
        );
        for (nid, lg) in &cold_local {
            assert_eq!(
                inc_out.local_geom.get(nid),
                Some(lg),
                "[{label}] local_geom mismatch on {nid}"
            );
        }
    }

    #[test]
    fn wave25a_oof_simplified_layout_tier1a_offset_shift_left_top_right_bottom_bit_exact() {
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <div id="cb" class="cb">
                <div class="sib">normal flow 1</div>
                <div class="sib">normal flow 2</div>
                <div id="box" class="oof-fixed-size" style="left: 20px; top: 15px;">
                    <div class="inner">child</div>
                </div>
                <span id="tip" class="oof-nowrap" style="left: 10px; top: 30px;">42.1 ms</span>
            </div>
            <div id="fixed-badge" class="fixed-badge" style="right: 12px; bottom: 18px;">LIVE</div>
        </body></html>"#;
        let tree = parse_html(html);
        let vp = (800.0, 600.0);
        let css = r#"
            .cb { position: relative; width: 600px; height: 300px; border: 4px solid #333; padding: 8px; }
            .sib { height: 40px; }
            .oof-fixed-size { position: absolute; width: 120px; height: 50px; padding: 4px; }
            .inner { width: 80px; height: 20px; }
            .oof-nowrap { position: absolute; white-space: nowrap; font-size: 12px; }
            .fixed-badge { position: fixed; width: 60px; height: 24px; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut sess = PersistentLayoutSession::new(None);
        let box_el = tree.get_element_by_id("box").unwrap();
        let tip_el = tree.get_element_by_id("tip").unwrap();
        let fixed_el = tree.get_element_by_id("fixed-badge").unwrap();

        crate::with_scrollbars_hidden(true, || {
            assert_layout_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(1),
                "cold",
            );
            let caches_before = sess.live_taffy_cache_count();

            // 1. Definite-size OOF shift via left/top -> Tier 1A O(1)!
            tree.set_attribute_fast(box_el, "style", "left: 180px; top: 95px;", false, false);
            assert_layout_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(1),
                "left-top-shift",
            );
            assert_eq!(
                sess.last_oof_simplified_tier, 1,
                "expected Tier 1A O(1) shift"
            );
            assert!(!sess.last_size_changed());
            assert_eq!(sess.live_taffy_cache_count(), caches_before);

            // 2. Switch to right/bottom anchoring with fractional coordinates -> Tier 1A O(1)!
            tree.set_attribute_fast(
                box_el,
                "style",
                "right: 25.5px; bottom: 14.25px;",
                false,
                false,
            );
            assert_layout_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(1),
                "right-bottom-shift",
            );
            assert_eq!(sess.last_oof_simplified_tier, 1);
            assert!(!sess.last_size_changed());

            // 3. Auto-width `white-space: nowrap` tooltip moving left/top + background-color -> Tier 1A O(1)!
            tree.set_attribute_fast(
                tip_el,
                "style",
                "left: 333.4px; top: 77.6px; background-color: #ffcc00;",
                false,
                false,
            );
            assert_layout_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(1),
                "nowrap-shift-plus-bg",
            );
            assert_eq!(sess.last_oof_simplified_tier, 1);
            assert!(!sess.last_size_changed());

            // 3b. Changing text `color` on a text-bearing OOF must route to Tier 2 (rebuilds baked `TextLeaf::Run.color`).
            tree.set_attribute_fast(
                tip_el,
                "style",
                "left: 340px; top: 77.6px; color: #cc0000;",
                false,
                false,
            );
            assert_layout_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(1),
                "nowrap-shift-plus-text-color",
            );
            assert_eq!(sess.last_oof_simplified_tier, 3);
            assert!(!sess.last_size_changed());

            // 4. `position: fixed` right/bottom shift outward -> Tier 1A O(1)!
            tree.set_attribute_fast(fixed_el, "style", "right: 4px; bottom: 6px;", false, false);
            assert_layout_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(1),
                "fixed-shift-outward",
            );
            assert_eq!(sess.last_oof_simplified_tier, 1);
            assert!(!sess.last_size_changed());

            // 4b. `position: fixed` right/bottom shift inward from page text ink edge -> Tier 1B
            // recomputes shrunk `text_ink_extent` bit-exactly!
            tree.set_attribute_fast(
                fixed_el,
                "style",
                "right: 40px; bottom: 55px;",
                false,
                false,
            );
            assert_layout_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(1),
                "fixed-shift-inward",
            );
            assert_eq!(sess.last_oof_simplified_tier, 2);
            assert!(!sess.last_size_changed());
        });
    }

    #[test]
    fn wave25a_oof_simplified_layout_tier1b_wrappable_text_edge_wrap_and_stretch_bit_exact() {
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <div id="cb" class="cb">
                <div class="sib">flow</div>
                <div id="wrap-tip" class="wrap-tip" style="left: 10px; top: 20px;">alpha beta gamma delta epsilon</div>
                <div id="stretch" class="stretch" style="left: 20px; right: 20px; top: 100px; height: 30px;"></div>
            </div>
        </body></html>"#;
        let tree = parse_html(html);
        let vp = (800.0, 600.0);
        let css = r#"
            .cb { position: relative; width: 400px; height: 300px; }
            .sib { height: 24px; }
            .wrap-tip { position: absolute; font-size: 14px; }
            .stretch { position: absolute; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut sess = PersistentLayoutSession::new(None);
        let wrap_tip = tree.get_element_by_id("wrap-tip").unwrap();
        let stretch = tree.get_element_by_id("stretch").unwrap();

        crate::with_scrollbars_hidden(true, || {
            assert_layout_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(2),
                "cold",
            );

            // Move wrappable auto-width OOF near right edge so it wraps -> Tier 1B!
            tree.set_attribute_fast(wrap_tip, "style", "left: 330px; top: 20px;", false, false);
            assert_layout_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(2),
                "edge-wrap",
            );
            assert_eq!(
                sess.last_oof_simplified_tier, 2,
                "expected Tier 1B in-place OOF layout"
            );
            assert!(!sess.last_size_changed());

            // Change inset-stretched width (`left` + `right` both definite, `width: auto`) -> Tier 1B!
            tree.set_attribute_fast(
                stretch,
                "style",
                "left: 50px; right: 110px; top: 100px; height: 30px;",
                false,
                false,
            );
            assert_layout_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(2),
                "inset-stretch",
            );
            assert_eq!(sess.last_oof_simplified_tier, 2);
            assert!(!sess.last_size_changed());
        });
    }

    #[test]
    fn wave25a_oof_simplified_layout_tier2_shadow_tooltip_toggle_and_text_resize_bit_exact() {
        let dom = parse_html(
            "<!DOCTYPE html><html><body style='margin:0'><div id='app'></div></body></html>",
        );
        let root = dom.query_selector("html").unwrap().unwrap();
        let app = dom.get_element_by_id("app").unwrap();
        let chart = make_el(&dom, "time-series-chart", &[]);
        dom.append_child(app, chart);
        let chart_sr = dom.attach_shadow_root(chart, ShadowRootMode::Open).unwrap();
        let container = make_el(&dom, "div", &[("class", "chart-root")]);
        let wrapper = make_el(&dom, "div", &[("class", "chart-wrap")]);
        let canvas_stub = make_el(&dom, "div", &[("class", "plot")]);
        // Tooltip inside static `wrapper` whose containing block is grandparent `container`!
        let tooltip = make_el(
            &dom,
            "span",
            &[
                ("class", "annotation-label"),
                ("style", "display: none; left: 20px; top: 15px;"),
            ],
        );
        dom.append_text(tooltip, "init");
        dom.append_child(wrapper, canvas_stub);
        dom.append_child(wrapper, tooltip);
        dom.append_child(container, wrapper);
        dom.append_child(chart_sr, container);

        let vp = (800.0, 600.0);
        let outer_rules = parse_stylesheet_full(
            "body { margin: 0; }",
            vp,
            CssMediaType::Screen,
            &Default::default(),
        )
        .0;
        let chart_rules = parse_stylesheet_full(
            ":host { display: block; } .chart-root { position: relative; width: 640px; height: 240px; } .plot { width: 640px; height: 200px; } .annotation-label { position: absolute; white-space: nowrap; font-size: 12px; padding: 2px 4px; }",
            vp,
            CssMediaType::Screen,
            &Default::default(),
        )
        .0;
        let kf = diting_css::KeyframesMap::default();
        let chart_roots = [chart_sr];
        let groups = vec![ShadowStyleGroup {
            css_key: 901,
            rules: &chart_rules,
            roots: &chart_roots,
        }];
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut sess = PersistentLayoutSession::new(Some(root));

        crate::with_scrollbars_hidden(true, || {
            assert_shadow_layout_matches_cold(
                &mut sess,
                &dom,
                root,
                &outer_rules,
                &groups,
                &kf,
                &fonts,
                vp,
                &img_cache,
                "shadow-cold",
            );

            // Step 1: `display: none -> inline` + `textContent` under grandparent CB!
            dom.set_attribute_fast(
                tooltip,
                "style",
                "display: inline; left: 20px; top: 15px;",
                false,
                false,
            );
            let mut det = Vec::new();
            assert!(
                dom.set_element_text_single_borrow(tooltip, "12.3 ms", &|_| false, true, &mut det)
                    .is_some()
            );
            assert_shadow_layout_matches_cold(
                &mut sess,
                &dom,
                root,
                &outer_rules,
                &groups,
                &kf,
                &fonts,
                vp,
                &img_cache,
                "shadow-tooltip-show",
            );
            assert!(sess.last_used_incremental_solve());
            assert!(!sess.last_size_changed());

            // Step 2: reposition via `left`/`top` -> Tier 1A O(1)!
            dom.set_attribute_fast(
                tooltip,
                "style",
                "display: inline; left: 145px; top: 62px;",
                false,
                false,
            );
            assert_shadow_layout_matches_cold(
                &mut sess,
                &dom,
                root,
                &outer_rules,
                &groups,
                &kf,
                &fonts,
                vp,
                &img_cache,
                "shadow-tooltip-move",
            );
            assert_eq!(sess.last_oof_simplified_tier, 1);
            assert!(!sess.last_size_changed());
            assert!(sess.output().dirty_visual_rects.len() <= 2);

            // Step 3: already-visible `textContent` resize -> Tier 2 isolated OOF relayout!
            let mut det2 = Vec::new();
            assert!(
                dom.set_element_text_single_borrow(
                    tooltip,
                    "987.654 ms (peak latency)",
                    &|_| false,
                    true,
                    &mut det2,
                )
                .is_some()
            );
            assert_shadow_layout_matches_cold(
                &mut sess,
                &dom,
                root,
                &outer_rules,
                &groups,
                &kf,
                &fonts,
                vp,
                &img_cache,
                "shadow-tooltip-text-resize",
            );
            assert_eq!(
                sess.last_oof_simplified_tier, 3,
                "expected Tier 2 isolated OOF relayout"
            );
            assert!(!sess.last_size_changed());
            assert!(sess.output().dirty_visual_rects.len() <= 2);

            // Step 4: font-size + left change on text-bearing OOF -> Tier 2 (must rebuild text run)!
            dom.set_attribute_fast(
                tooltip,
                "style",
                "display: inline; left: 160px; top: 62px; font-size: 20px;",
                false,
                false,
            );
            assert_shadow_layout_matches_cold(
                &mut sess,
                &dom,
                root,
                &outer_rules,
                &groups,
                &kf,
                &fonts,
                vp,
                &img_cache,
                "shadow-tooltip-font-resize",
            );
            assert_eq!(sess.last_oof_simplified_tier, 3);
            assert!(!sess.last_size_changed());

            // Step 5: `display: inline -> none` under grandparent CB!
            dom.set_attribute_fast(
                tooltip,
                "style",
                "display: none; left: 160px; top: 62px; font-size: 20px;",
                false,
                false,
            );
            assert_shadow_layout_matches_cold(
                &mut sess,
                &dom,
                root,
                &outer_rules,
                &groups,
                &kf,
                &fonts,
                vp,
                &img_cache,
                "shadow-tooltip-hide",
            );
            assert!(sess.last_used_incremental_solve());
            assert!(!sess.last_size_changed());
        });
    }

    #[test]
    fn wave25a_oof_simplified_layout_scrollable_overflow_fallback_bit_exact() {
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <div id="scroller" class="scroller">
                <div class="fill">content</div>
                <div id="oof" class="oof" style="left: 10px; top: 10px;">tip</div>
            </div>
        </body></html>"#;
        let tree = parse_html(html);
        let vp = (800.0, 600.0);
        let css = r#"
            .scroller { position: relative; overflow: auto; width: 200px; height: 100px; }
            .fill { height: 60px; }
            .oof { position: absolute; width: 50px; height: 30px; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut sess = PersistentLayoutSession::new(None);
        let oof = tree.get_element_by_id("oof").unwrap();

        crate::with_scrollbars_hidden(false, || {
            assert_layout_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(3),
                "scroll-cold",
            );

            // Push OOF past bottom of `overflow: auto` container -> triggers vertical scrollbar!
            tree.set_attribute_fast(oof, "style", "left: 10px; top: 150px;", false, false);
            assert_layout_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(3),
                "scroll-overflow-appear",
            );
            assert_eq!(
                sess.last_oof_simplified_tier, 0,
                "overflow: auto scrollbar dependency must safely fall back"
            );

            // Pull OOF back inside -> removes vertical scrollbar!
            tree.set_attribute_fast(oof, "style", "left: 10px; top: 10px;", false, false);
            assert_layout_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(3),
                "scroll-overflow-clear",
            );
        });
    }
}
