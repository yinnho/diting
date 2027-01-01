//! External `static_pos` out-of-flow verification and exact rigid / subpixel
//! in-place shift helpers for [`crate::incremental_solve::PersistentLayoutSession`].
//!
//! Split out of `incremental_solve_ext.rs` to keep both modules cohesive and
//! well below the 1,500-line god-file cap.

use diting_css::{Display as CssDisplay, PositionMode};
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::CollapsibleMarginSet;
use diting_taffy::geometry::Line;
use diting_taffy::prelude::{
    AlignContent, AlignItems, Display, FlexDirection, FlexWrap, JustifyContent,
    LengthPercentageAuto, Size,
};
use diting_taffy::style::{
    AlignmentSafety, Clear, Direction, ExpandedLengthPercentageAuto, Position,
};
use diting_taffy::tree::{AxisStaticEdge, AxisStaticPosition};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::composed::render_children;
use crate::flow_tree::FlowTree;
use crate::incremental_solve_helpers::{
    composed_parent_of, find_oof_cb_dom, find_strict_ancestor_in, is_descendant_of_single,
    mark_taffy_ancestors,
};
use crate::layout_solve::SolvedGeometry;
use crate::solve_fixup::{AbsNodeState, oof_parent_rel_rect};
use crate::style_map::is_vertical_writing_mode;
use crate::style_tree::SharedStyleMap;
use crate::text_run::{TextLeaf, is_alignment_promote};

/// Snapshot of an external `static_pos` out-of-flow box captured before the
/// incremental Taffy solve so post-solve verification can either confirm zero
/// change or apply a bit-for-bit exact translation (including subpixel-aligned
/// block parents whose unrounded origin shifted by a fractional height).
pub(in crate::incremental_solve) struct ExternalOofCheck {
    pub(in crate::incremental_solve) oof_dom: NodeId,
    pub(in crate::incremental_solve) oof_tnid: diting_taffy::tree::NodeId,
    pub(in crate::incremental_solve) p_dom: NodeId,
    pub(in crate::incremental_solve) p_tnid: diting_taffy::tree::NodeId,
    pub(in crate::incremental_solve) cb_tnid: diting_taffy::tree::NodeId,
    pub(in crate::incremental_solve) old_rel: (f32, f32, f32, f32),
    pub(in crate::incremental_solve) old_cum: (f32, f32),
    pub(in crate::incremental_solve) old_p_ul_size: Size<f32>,
    pub(in crate::incremental_solve) old_oof_size: Size<f32>,
    pub(in crate::incremental_solve) old_cb_size: Size<f32>,
    pub(in crate::incremental_solve) cb_has_xf: bool,
    pub(in crate::incremental_solve) allow_p_height_change: bool,
    pub(in crate::incremental_solve) crossed_flattened: bool,
}

#[inline(always)]
fn taffy_round(value: f32) -> f32 {
    (value + 0.5).floor()
}

#[inline]
fn margin_is_simple(m: LengthPercentageAuto, allow_percent: bool) -> bool {
    match m.expand() {
        ExpandedLengthPercentageAuto::Length(_) | ExpandedLengthPercentageAuto::Auto => true,
        ExpandedLengthPercentageAuto::Percent(_) => allow_percent,
        ExpandedLengthPercentageAuto::Calc(_) => false,
    }
}

#[inline]
fn resolve_oof_auto_margin(m: LengthPercentageAuto, area_width: f32) -> f32 {
    match m.expand() {
        ExpandedLengthPercentageAuto::Length(v) => v,
        ExpandedLengthPercentageAuto::Percent(p) => p * area_width,
        ExpandedLengthPercentageAuto::Auto | ExpandedLengthPercentageAuto::Calc(_) => 0.0,
    }
}

#[inline]
fn inset_is_auto_or_zero(v: LengthPercentageAuto) -> bool {
    match v.expand() {
        ExpandedLengthPercentageAuto::Auto => true,
        ExpandedLengthPercentageAuto::Length(x) => x == 0.0,
        _ => false,
    }
}

#[inline]
fn block_prev_sibling_post_solve_ok(
    taffy_tree: &FlowTree<TextLeaf>,
    sib: diting_taffy::tree::NodeId,
) -> bool {
    let Ok(st) = taffy_tree.style(sib) else {
        return true;
    };
    st.clear == Clear::None
        && inset_is_auto_or_zero(st.inset.top)
        && inset_is_auto_or_zero(st.inset.bottom)
}

#[inline]
fn static_block_axes_are_start_unsafe(
    p_ts: &diting_taffy::prelude::Style,
    ts: &diting_taffy::prelude::Style,
    need_x: bool,
    need_y: bool,
) -> bool {
    if need_x {
        let js = ts
            .justify_self
            .unwrap_or(p_ts.justify_items)
            .resolve_self_relative(ts.direction, Direction::Ltr, true);
        let sp = AxisStaticPosition::from_alignment(
            js,
            Line {
                start: 0.0,
                end: 0.0,
            },
            false,
        );
        if sp.align.keyword != AxisStaticEdge::Start || sp.align.safety == AlignmentSafety::Safe {
            return false;
        }
    }
    if need_y {
        let as_v = ts
            .align_self
            .unwrap_or(AlignItems::NORMAL)
            .resolve_self_relative(ts.direction, Direction::Ltr, false);
        let sp = AxisStaticPosition::from_alignment(
            as_v,
            Line {
                start: 0.0,
                end: 0.0,
            },
            false,
        );
        if sp.align.keyword != AxisStaticEdge::Start || sp.align.safety == AlignmentSafety::Safe {
            return false;
        }
    }
    true
}

fn cumulative_unrounded_origin(
    taffy_tree: &FlowTree<TextLeaf>,
    icb_node: diting_taffy::tree::NodeId,
    target: diting_taffy::tree::NodeId,
) -> (f32, f32) {
    let mut chain: Vec<diting_taffy::tree::NodeId> = Vec::with_capacity(24);
    let mut cur = target;
    for _ in 0..256 {
        chain.push(cur);
        if cur == icb_node {
            break;
        }
        let Some(p) = taffy_tree.parent(cur) else {
            break;
        };
        cur = p;
    }
    let (mut cx, mut cy) = (0.0f32, 0.0f32);
    for &id in chain.iter().rev() {
        let u = taffy_tree.unrounded_layout(id);
        cx += u.location.x;
        cy += u.location.y;
    }
    (cx, cy)
}

/// True when `oof_dom` is a direct composed child of `p` and strictly precedes
/// every `sr` in `splice_roots` that lies inside `p`.
fn oof_precedes_all_splices_in_block(
    tree: &DomTree,
    p: NodeId,
    oof_dom: NodeId,
    splice_roots: &[NodeId],
    root_id: NodeId,
) -> bool {
    if composed_parent_of(tree, oof_dom) != Some(p) {
        return false;
    }
    let mut sr_branches: Vec<NodeId> = Vec::new();
    let cap = tree.node_slot_count().saturating_add(16);
    for &sr in splice_roots {
        if !is_descendant_of_single(tree, sr, p, root_id) {
            continue;
        }
        if sr == p {
            return false;
        }
        let mut cur = sr;
        let mut found = None;
        for _ in 0..cap {
            let Some(cp) = composed_parent_of(tree, cur) else {
                break;
            };
            if cp == p {
                found = Some(cur);
                break;
            }
            cur = cp;
        }
        let Some(branch) = found else {
            return false;
        };
        if branch == oof_dom {
            return false;
        }
        if !sr_branches.contains(&branch) {
            sr_branches.push(branch);
        }
    }
    if sr_branches.is_empty() {
        return true;
    }
    let kids = render_children(tree, p);
    let Some(oof_pos) = kids.iter().position(|&k| k == oof_dom) else {
        return false;
    };
    sr_branches.iter().all(|b| {
        kids.iter()
            .position(|k| k == b)
            .is_some_and(|bp| oof_pos < bp)
    })
}

/// Validate every surviving `static_pos` OOF against `splice_roots`, recording
/// pre-solve tracking entries for disjoint external OOFs (or setting
/// `*verify_spliced_box_unchanged = true` when a splice sits inside a parent
/// whose OOF cannot be proven invariant). Returns `false` if incremental solve
/// must bail to cold solve.
#[allow(clippy::too_many_arguments)]
pub(in crate::incremental_solve) fn check_and_prepare_static_pos_oofs(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    splice_roots: &[NodeId],
    removed_set: &FxHashSet<NodeId>,
    root_id: NodeId,
    external_oof_checks: &mut Vec<ExternalOofCheck>,
    verify_spliced_box_unchanged: &mut bool,
) -> bool {
    if solved.static_pos.is_empty() {
        return true;
    }
    let splice_set: FxHashSet<NodeId> = splice_roots.iter().copied().collect();
    let mut pre_memo = FxHashMap::default();
    for &oof_dom in solved.static_pos.keys() {
        if removed_set.contains(&oof_dom) {
            continue;
        }
        if splice_set.contains(&oof_dom) {
            return false;
        }
        let cb_dom = find_oof_cb_dom(tree, styles, oof_dom, root_id);
        if let Some(sr) = find_strict_ancestor_in(tree, oof_dom, &splice_set, root_id) {
            let cb_inside_sr =
                cb_dom.is_some_and(|cb| cb == sr || is_descendant_of_single(tree, cb, sr, root_id));
            if !cb_inside_sr {
                let Some(&old_oof_t) = dom_to_taffy.get(&oof_dom) else {
                    return false;
                };
                let cb_t = match cb_dom {
                    Some(cb) => {
                        if splice_set.contains(&cb) {
                            return false;
                        }
                        let Some(&t) = dom_to_taffy.get(&cb) else {
                            return false;
                        };
                        t
                    }
                    None => icb_node,
                };
                if solved.taffy_tree.parent(old_oof_t) != Some(cb_t) {
                    return false;
                }
            }
            continue;
        }
        let cb_encloses = match cb_dom {
            Some(cb) => {
                if splice_set.contains(&cb)
                    || find_strict_ancestor_in(tree, cb, &splice_set, root_id).is_some()
                {
                    return false;
                }
                splice_roots
                    .iter()
                    .any(|&sr| is_descendant_of_single(tree, sr, cb, root_id))
            }
            None => true,
        };
        if !cb_encloses {
            continue;
        }
        if let Some(chk) = prepare_external_oof_check(
            tree,
            styles,
            solved,
            dom_to_taffy,
            icb_node,
            oof_dom,
            cb_dom,
            splice_roots,
            root_id,
            &mut pre_memo,
        ) {
            external_oof_checks.push(chk);
        } else {
            *verify_spliced_box_unchanged = true;
        }
    }
    true
}

/// Prepare a pre-solve tracking record for one external `static_pos` OOF whose
/// containing block encloses at least one splice root. Returns `None` when the
/// caller must enforce `verify_spliced_box_unchanged`.
#[allow(clippy::too_many_arguments)]
fn prepare_external_oof_check(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    oof_dom: NodeId,
    cb_dom: Option<NodeId>,
    splice_roots: &[NodeId],
    root_id: NodeId,
    pre_memo: &mut FxHashMap<diting_taffy::tree::NodeId, AbsNodeState>,
) -> Option<ExternalOofCheck> {
    let &oof_tnid = dom_to_taffy.get(&oof_dom)?;
    let cb_tnid = cb_dom
        .and_then(|c| dom_to_taffy.get(&c).copied())
        .unwrap_or(icb_node);
    let mut p = composed_parent_of(tree, oof_dom)?;
    let mut crossed_flattened = false;
    let cap = tree.node_slot_count().saturating_add(16);
    for _ in 0..cap {
        if !solved.flattened.contains_key(&p) {
            break;
        }
        if p == root_id {
            return None;
        }
        crossed_flattened = true;
        p = composed_parent_of(tree, p)?;
    }
    let &p_tnid = dom_to_taffy.get(&p)?;
    let sr_in_parent = splice_roots
        .iter()
        .any(|&sr| is_descendant_of_single(tree, sr, p, root_id));
    let allow_p_height_change = if !sr_in_parent {
        false
    } else {
        if crossed_flattened {
            return None;
        }
        let p_css = styles.get(&p)?;
        let p_ts = solved.taffy_tree.style(p_tnid).ok()?;
        if p_ts.display != Display::Block
            || p_ts.align_content != AlignContent::NORMAL
            || is_vertical_writing_mode(p_css)
            || is_alignment_promote(p_ts, p_css)
            || !oof_precedes_all_splices_in_block(tree, p, oof_dom, splice_roots, root_id)
        {
            return None;
        }
        true
    };
    let old_rel = oof_parent_rel_rect(
        &solved.taffy_tree,
        styles,
        &solved.node_map,
        icb_node,
        p_tnid,
        cb_tnid,
        pre_memo,
    )?;
    let old_cum = cumulative_unrounded_origin(&solved.taffy_tree, icb_node, p_tnid);
    let old_p_ul_size = solved.taffy_tree.unrounded_layout(p_tnid).size;
    let old_oof_size = solved.taffy_tree.layout(oof_tnid).ok()?.size;
    let old_cb_size = solved.taffy_tree.layout(cb_tnid).ok()?.size;
    let cb_has_xf = cb_dom
        .and_then(|c| styles.get(&c))
        .is_some_and(|s| s.effective_transform().is_some());
    Some(ExternalOofCheck {
        oof_dom,
        oof_tnid,
        p_dom: p,
        p_tnid,
        cb_tnid,
        old_rel,
        old_cum,
        old_p_ul_size,
        old_oof_size,
        old_cb_size,
        cb_has_xf,
        allow_p_height_change,
        crossed_flattened,
    })
}

/// Derive exact post-solve `(adj_dx, adj_dy)` for `chk.oof_dom` relative to its
/// untouched horizontal LTR block (or `text-align`-promoted block / `float_zone`
/// flow column) parent `chk.p_tnid`, matching `solve_fixup_static` bit-for-bit.
///
/// Enables exact subpixel-rounded `static_pos` shifts when a preceding block
/// (e.g. TodoMVC-Backbone's `<ul class="todo-list">` with `line-height: 1.2`
/// producing `59.8px` rows) shifts an untouched sibling `<footer class="footer">`
/// containing floats + `<ul class="filters" style="position:absolute;left:0;right:0">`.
#[allow(clippy::too_many_arguments)]
fn exact_unrounded_oof_shift_in_block(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    chk: &ExternalOofCheck,
    new_cum: (f32, f32),
    dx: f32,
    dy: f32,
    need_x: bool,
    need_y: bool,
) -> Option<(f32, f32)> {
    if chk.crossed_flattened {
        return None;
    }
    let p_css = styles.get(&chk.p_dom)?;
    if is_vertical_writing_mode(p_css)
        || p_css.effective_transform().is_some()
        || matches!(p_css.display, Some(CssDisplay::Flex | CssDisplay::Grid))
        || p_css.display_inline_flex
    {
        return None;
    }
    let p_ts = solved.taffy_tree.style(chk.p_tnid).ok()?;
    let oof_ts = solved.taffy_tree.style(chk.oof_tnid).ok()?;
    let is_plain_block = p_ts.display == Display::Block
        && p_ts.flex_wrap == FlexWrap::NoWrap
        && p_ts.align_content == AlignContent::NORMAL
        && p_ts.direction == Direction::Ltr
        && !is_alignment_promote(p_ts, p_css);
    let is_align_promoted = is_alignment_promote(p_ts, p_css)
        && p_ts.direction == Direction::Ltr
        && p_ts.flex_wrap == FlexWrap::NoWrap
        && p_ts.justify_content == JustifyContent::NORMAL;
    if !is_plain_block && !is_align_promoted {
        return None;
    }

    // Walk `p_dom`'s rendered children up to `chk.oof_dom` to find any
    // preceding in-flow block sibling or float (ignoring OOFs, `display: none`,
    // comments, and whitespace text).
    let kids = if tree.has_shadow_roots() && tree.shadow_root(chk.p_dom).is_some() {
        render_children(tree, chk.p_dom)
    } else {
        let view = tree.read_view();
        let mut out = Vec::new();
        let mut cur = view.get(chk.p_dom).and_then(|n| n.first_child);
        let cap = view.node_slot_count().saturating_add(16);
        let mut steps = 0usize;
        while let Some(cid) = cur {
            steps += 1;
            if steps > cap {
                return None;
            }
            out.push(cid);
            cur = view.get(cid).and_then(|n| n.next_sibling);
        }
        out
    };
    let mut found_oof = false;
    let mut last_inflow_dom: Option<NodeId> = None;
    let mut last_float_dom: Option<NodeId> = None;
    {
        let view = tree.read_view();
        for &cid in &kids {
            if cid == chk.oof_dom {
                found_oof = true;
                break;
            }
            let cn = view.get(cid)?;
            match &cn.data {
                diting_dom::NodeData::Element { .. } => {
                    let cst = styles.get(&cid)?;
                    if cst.display == Some(CssDisplay::None)
                        || matches!(
                            cst.position,
                            Some(PositionMode::Absolute | PositionMode::Fixed)
                        )
                    {
                        continue;
                    }
                    if cst.display_contents {
                        return None;
                    }
                    if cst.float_side.is_some() {
                        last_float_dom = Some(cid);
                        continue;
                    }
                    if !matches!(
                        cst.display,
                        None | Some(
                            CssDisplay::Block
                                | CssDisplay::Flex
                                | CssDisplay::Grid
                                | CssDisplay::Table
                        )
                    ) {
                        return None;
                    }
                    last_inflow_dom = Some(cid);
                }
                diting_dom::NodeData::Text { contents } if !contents.trim().is_empty() => {
                    return None;
                }
                _ => {}
            }
        }
    }
    if !found_oof {
        return None;
    }

    // Check if `chk.p_tnid` holds anonymous `float_zone` row wrapper(s) for
    // `last_float_dom` (e.g. TodoMVC-Backbone's `<footer class="footer">` with
    // `float: left` `.todo-count`, `position: absolute; left: 0; right: 0`
    // `.filters`, and optional `float: right` `.clear-completed`).
    if let Some(fl_dom) = last_float_dom
        && let Some(&fl_tnid) = dom_to_taffy.get(&fl_dom)
        && let Some(row) = solved.taffy_tree.parent(fl_tnid)
        && row != chk.p_tnid
    {
        if need_x || last_inflow_dom.is_some() {
            return None;
        }
        if solved.taffy_tree.parent(row) != Some(chk.p_tnid)
            || solved.node_map.contains_key(&row)
            || solved.run_wrappers.contains(&row)
        {
            return None;
        }
        let row_ts = solved.taffy_tree.style(row).ok()?;
        if row_ts.display != Display::Flex
            || row_ts.flex_direction != FlexDirection::Row
            || row_ts.position != Position::Static
        {
            return None;
        }
        if need_y
            && (!margin_is_simple(oof_ts.margin.top, false)
                || !margin_is_simple(oof_ts.margin.bottom, false))
        {
            return None;
        }
        // Locate the unique anonymous static LTR `Display::Block` flow column
        // inside `row` (`build_float_zone` branch 8b).
        let mut flow_col: Option<diting_taffy::tree::NodeId> = None;
        for &wc in solved.taffy_tree.children_slice(row) {
            if !solved.node_map.contains_key(&wc)
                && !solved.run_wrappers.contains(&wc)
                && solved.taffy_tree.style(wc).is_ok_and(|cs| {
                    cs.display == Display::Block
                        && cs.position == Position::Static
                        && cs.flex_wrap == FlexWrap::NoWrap
                        && cs.align_content == AlignContent::NORMAL
                        && cs.direction == Direction::Ltr
                })
            {
                if flow_col.is_some() {
                    return None;
                }
                flow_col = Some(wc);
            }
        }
        let col = flow_col?;
        let col_ts = solved.taffy_tree.style(col).ok()?;
        if !static_block_axes_are_start_unsafe(col_ts, oof_ts, false, need_y) {
            return None;
        }
        // Confirm `chk.oof_dom` was not inside a `run_wrapper` in `col`.
        if solved
            .taffy_tree
            .children_slice(col)
            .iter()
            .any(|c| solved.run_wrappers.contains(c))
        {
            return None;
        }
        if !need_y {
            return Some((dx, dy));
        }
        let row_u = solved.taffy_tree.unrounded_layout(row);
        let col_u = solved.taffy_tree.unrounded_layout(col);
        let mt = resolve_oof_auto_margin(oof_ts.margin.top, 0.0);
        let off_y = col_u.border.top + col_u.padding.top + mt;
        // Exact telescoping sum matching `round_layout` + `solve_fixup_static`
        // left-associative summation order (`(p_cum + row.y) + col.y + off_y`).
        let old_col_cum_y = (chk.old_cum.1 + row_u.location.y) + col_u.location.y;
        let new_col_cum_y = (new_cum.1 + row_u.location.y) + col_u.location.y;
        let old_tot = taffy_round(old_col_cum_y + off_y) - taffy_round(chk.old_cum.1);
        let new_tot = taffy_round(new_col_cum_y + off_y) - taffy_round(new_cum.1);
        return Some((dx, dy + (new_tot - old_tot)));
    }

    // Direct child of `chk.p_tnid`: reject if `p_tnid` has anonymous wrappers
    // or `run_wrappers` that could have wrapped `chk.oof_dom`.
    for &c in solved.taffy_tree.children_slice(chk.p_tnid) {
        if solved.run_wrappers.contains(&c) {
            return None;
        }
        if matches!(
            solved.taffy_tree.get_node_context(c),
            Some(TextLeaf::Pseudo { .. })
        ) {
            continue;
        }
        if !solved.node_map.contains_key(&c) {
            return None;
        }
    }

    let p_u = solved.taffy_tree.unrounded_layout(chk.p_tnid);
    let area_w = p_u.size.width - p_u.border.left - p_u.border.right - p_u.scrollbar_size.width;
    if is_align_promoted {
        if need_x || last_inflow_dom.is_some() {
            return None;
        }
        if need_y
            && (!margin_is_simple(oof_ts.margin.top, false)
                || !margin_is_simple(oof_ts.margin.bottom, false))
        {
            return None;
        }
        let ay = if need_y {
            let off_y =
                p_u.border.top + p_u.padding.top + resolve_oof_auto_margin(oof_ts.margin.top, 0.0);
            let old_loc = taffy_round(chk.old_cum.1 + off_y) - taffy_round(chk.old_cum.1);
            let new_loc = taffy_round(new_cum.1 + off_y) - taffy_round(new_cum.1);
            dy + (new_loc - old_loc)
        } else {
            dy
        };
        return Some((dx, ay));
    }

    if !static_block_axes_are_start_unsafe(p_ts, oof_ts, need_x, need_y) {
        return None;
    }
    if need_x
        && (!margin_is_simple(oof_ts.margin.left, true)
            || !margin_is_simple(oof_ts.margin.right, true))
    {
        return None;
    }
    if need_y
        && (!margin_is_simple(oof_ts.margin.top, true)
            || !margin_is_simple(oof_ts.margin.bottom, true))
    {
        return None;
    }
    let ax = if need_x {
        let off_x = p_u.border.left
            + p_u.padding.left
            + resolve_oof_auto_margin(oof_ts.margin.left, area_w);
        let old_loc = taffy_round(chk.old_cum.0 + off_x) - taffy_round(chk.old_cum.0);
        let new_loc = taffy_round(new_cum.0 + off_x) - taffy_round(new_cum.0);
        dx + (new_loc - old_loc)
    } else {
        dx
    };
    let ay = if need_y {
        let mt = resolve_oof_auto_margin(oof_ts.margin.top, area_w);
        let base_y = if let Some(prev_dom) = last_inflow_dom {
            let &prev_tnid = dom_to_taffy.get(&prev_dom)?;
            if solved.taffy_tree.parent(prev_tnid) != Some(chk.p_tnid)
                || !block_prev_sibling_post_solve_ok(&solved.taffy_tree, prev_tnid)
            {
                return None;
            }
            let prev_u = solved.taffy_tree.unrounded_layout(prev_tnid);
            let (_, bot_m, can_collapse_through) = solved
                .taffy_tree
                .cached_final_margins(prev_tnid)
                .unwrap_or((
                    CollapsibleMarginSet::ZERO,
                    CollapsibleMarginSet::ZERO,
                    false,
                ));
            if can_collapse_through {
                prev_u.location.y + prev_u.size.height
            } else {
                prev_u.location.y
                    + prev_u.size.height
                    + bot_m.collapse_with_margin(prev_u.margin.bottom).resolve()
            }
        } else {
            p_u.border.top + p_u.padding.top
        };
        let off_y = base_y + mt;
        let old_loc = taffy_round(chk.old_cum.1 + off_y) - taffy_round(chk.old_cum.1);
        let new_loc = taffy_round(new_cum.1 + off_y) - taffy_round(new_cum.1);
        dy + (new_loc - old_loc)
    } else {
        dy
    };
    Some((ax, ay))
}

/// Verify all external `static_pos` OOF parents after the incremental Taffy
/// solve. If an untouched parent translated rigidly relative to its containing
/// block (either by an exact integer delta or by a fractional unrounded delta
/// whose block-static-position rounding delta is proven bit-for-bit exact),
/// shift its `static_pos` entry in-place and mark `oof_tnid` dirty for
/// geometry collection instead of bailing to cold.
#[allow(clippy::too_many_arguments)]
pub(in crate::incremental_solve) fn verify_or_shift_external_oofs(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved_mut: &mut SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    checks: &[ExternalOofCheck],
    dirty_taffy: &mut FxHashSet<diting_taffy::tree::NodeId>,
    any_size_changed: &mut bool,
) -> bool {
    if checks.is_empty() {
        return true;
    }
    let mut post_memo = FxHashMap::default();
    let mut shifts: Vec<(NodeId, diting_taffy::tree::NodeId, f32, f32)> = Vec::new();
    for chk in checks {
        let Some(rel) = oof_parent_rel_rect(
            &solved_mut.taffy_tree,
            styles,
            &solved_mut.node_map,
            icb_node,
            chk.p_tnid,
            chk.cb_tnid,
            &mut post_memo,
        ) else {
            return false;
        };
        let new_cum = cumulative_unrounded_origin(&solved_mut.taffy_tree, icb_node, chk.p_tnid);
        if rel == chk.old_rel && new_cum == chk.old_cum {
            continue;
        }
        // Reject width change, or height change / dirty state on disjoint parents.
        if rel.2 != chk.old_rel.2 {
            return false;
        }
        if !chk.allow_p_height_change
            && (rel.3 != chk.old_rel.3 || dirty_taffy.contains(&chk.p_tnid))
        {
            return false;
        }
        let new_p_ul_size = solved_mut.taffy_tree.unrounded_layout(chk.p_tnid).size;
        if new_p_ul_size.width != chk.old_p_ul_size.width
            || (!chk.allow_p_height_change && new_p_ul_size.height != chk.old_p_ul_size.height)
        {
            return false;
        }
        if solved_mut.taffy_tree.parent(chk.oof_tnid) != Some(chk.cb_tnid) {
            return false;
        }
        let Ok(new_oof_l) = solved_mut.taffy_tree.layout(chk.oof_tnid) else {
            return false;
        };
        if new_oof_l.size != chk.old_oof_size {
            return false;
        }
        if chk.cb_has_xf {
            let Ok(new_cb_l) = solved_mut.taffy_tree.layout(chk.cb_tnid) else {
                return false;
            };
            if new_cb_l.size != chk.old_cb_size {
                return false;
            }
        }
        // Ensure no strict ancestor of `p_tnid` before `cb_tnid` carries its
        // own `static_pos` override (which could decouple `p_tnid`'s origin).
        let mut anc = solved_mut.taffy_tree.parent(chk.p_tnid);
        let mut steps = 0usize;
        while let Some(a) = anc {
            steps += 1;
            if a == chk.cb_tnid || a == icb_node || steps > 256 {
                break;
            }
            if solved_mut
                .node_map
                .get(&a)
                .is_some_and(|d| solved_mut.static_pos.contains_key(d))
            {
                return false;
            }
            anc = solved_mut.taffy_tree.parent(a);
        }
        let dx = rel.0 - chk.old_rel.0;
        let dy = rel.1 - chk.old_rel.1;
        let cum_dx = new_cum.0 - chk.old_cum.0;
        let cum_dy = new_cum.1 - chk.old_cum.1;
        if !dx.is_finite()
            || !dy.is_finite()
            || !cum_dx.is_finite()
            || !cum_dy.is_finite()
            || dx.fract() != 0.0
            || dy.fract() != 0.0
        {
            return false;
        }
        let (adj_dx, adj_dy) = if cum_dx == dx && cum_dy == dy {
            (dx, dy)
        } else {
            let Some(oof_css) = styles.get(&chk.oof_dom) else {
                return false;
            };
            let x_auto = oof_css.left.is_none() && oof_css.right.is_none();
            let y_auto = oof_css.top.is_none() && oof_css.bottom.is_none();
            let need_x = cum_dx != dx && x_auto;
            let need_y = cum_dy != dy && y_auto;
            if !need_x && !need_y {
                (dx, dy)
            } else {
                let Some(shifted) = exact_unrounded_oof_shift_in_block(
                    tree,
                    styles,
                    solved_mut,
                    dom_to_taffy,
                    chk,
                    new_cum,
                    dx,
                    dy,
                    need_x,
                    need_y,
                ) else {
                    return false;
                };
                shifted
            }
        };
        shifts.push((chk.oof_dom, chk.oof_tnid, adj_dx, adj_dy));
    }
    for (oof_dom, oof_tnid, dx, dy) in shifts {
        if let Some(sp) = solved_mut.static_pos.get_mut(&oof_dom) {
            sp.0 += dx;
            sp.1 += dy;
        }
        mark_taffy_ancestors(&solved_mut.taffy_tree, oof_tnid, dirty_taffy);
        *any_size_changed = true;
    }
    true
}
