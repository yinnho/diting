//! Single-pass post-solve static-position derivation, O(k·depth) reparent
//! ordering, and zero-alloc composed-tree image scanning for `solve_fixup` /
//! `layout_solve`.

use std::cmp::Ordering;

use diting_css::{
    AlignMode, Display as CssDisplay, FlexDirection as CssFlexDirection, JustifyMode, PositionMode,
};
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::CollapsibleMarginSet;
use diting_taffy::geometry::Line;
use diting_taffy::prelude::{
    AlignContent, AlignItems, Display, FlexDirection, FlexWrap, GridPlacement,
    LengthPercentageAuto, Position,
};
use diting_taffy::style::{
    AlignContentKeyword, AlignItemsKeyword, AlignmentSafety, Clear, Direction,
    ExpandedLengthPercentageAuto, Float,
};
use diting_taffy::tree::{AxisStaticAlign, AxisStaticEdge, AxisStaticPosition};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::composed::render_children;
use crate::flow_tree::FlowTree as TaffyTree;
use crate::incremental_solve_helpers::composed_parent_of;
use crate::solve_fixup::{AbsNodeState, StyleLookup, resolve_abs_state_chain};
use crate::style_map::is_vertical_writing_mode;
use crate::text_run::TextLeaf;

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
const MAX_WALK_DEPTH: usize = 512;

/// How a [`PostSolveStaticEntry`] derives its `static_pos` after the single
/// main Taffy solve.
pub(crate) enum PostSolveKind {
    /// Reparented OOF (`flow_parent != cb_tnid`): derive static position from
    /// `flow_parent` (+ optional preceding block in-flow sibling and optional
    /// Flex/Grid DOM parent alignment override) using exact unrounded layout +
    /// cached final margin-collapse metadata.
    Reparented {
        tnid: diting_taffy::tree::NodeId,
        prev_block_inflow: Option<diting_taffy::tree::NodeId>,
        align_parent: Option<(NodeId, diting_taffy::tree::NodeId)>,
        x_auto: bool,
        y_auto: bool,
        treat_as_flex: bool,
    },
    /// Unreparented Grid/Flex OOF child (`flow_parent == cb_tnid`):
    /// apply the `#188-2` self-alignment formula directly after the single main
    /// solve (eliminating the pre-reparent Taffy solve).
    SameCbAlign {
        tnid: diting_taffy::tree::NodeId,
        align_parent: Option<(NodeId, diting_taffy::tree::NodeId)>,
    },
}

/// One auto-inset OOF whose static position can be derived bit-for-bit after
/// the single main Taffy solve (eliminating the pre-reparent full Taffy pass).
pub(crate) struct PostSolveStaticEntry {
    pub(crate) dom_id: NodeId,
    pub(crate) flow_parent: diting_taffy::tree::NodeId,
    pub(crate) cb_tnid: diting_taffy::tree::NodeId,
    pub(crate) kind: PostSolveKind,
}

pub(crate) enum StaticHarvestPlan {
    /// Zero auto-inset OOFs need static-position harvesting.
    NoneNeeded,
    /// Every auto-inset OOF can be derived bit-for-bit after reparent + main solve.
    PostSolve(Vec<PostSolveStaticEntry>),
    /// At least one OOF requires a pre-reparent Taffy solve (`needs_static`).
    NeedsPreSolve(
        Vec<(
            diting_taffy::tree::NodeId,
            NodeId,
            diting_taffy::tree::NodeId,
        )>,
    ),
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

/// True when walking from `fp` up to `cb_tnid` reaches `cb_tnid` without
/// crossing any intermediate node that itself has a pending `static_pos`
/// override (which would leave that ancestor's post-reparent Taffy location
/// un-shifted relative to its true static position).
fn fp_to_cb_no_pending_static_oof(
    taffy_tree: &TaffyTree<TextLeaf>,
    icb_node: diting_taffy::tree::NodeId,
    fp: diting_taffy::tree::NodeId,
    cb_tnid: diting_taffy::tree::NodeId,
    needs_static_tnids: &FxHashSet<diting_taffy::tree::NodeId>,
) -> bool {
    let mut cur = fp;
    for _ in 0..256 {
        if cur == cb_tnid {
            return true;
        }
        if cur == icb_node {
            return false;
        }
        if needs_static_tnids.contains(&cur) {
            return false;
        }
        let Some(p) = taffy_tree.parent(cur) else {
            return false;
        };
        cur = p;
    }
    false
}

fn cumulative_unrounded_origin(
    taffy_tree: &TaffyTree<TextLeaf>,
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

pub(crate) fn find_oof_cb_tnid<S: StyleLookup>(
    view: &diting_dom::DomReadView<'_>,
    styles: &S,
    dom_of: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    dom_id: NodeId,
    fixed: bool,
) -> diting_taffy::tree::NodeId {
    let mut cur = view.get(dom_id).and_then(|n| n.parent);
    while let Some(nid) = cur {
        if let Some(anc) = styles.get_style(&nid)
            && (anc.creates_fixed_containing_block()
                || (!fixed
                    && matches!(
                        anc.position,
                        Some(PositionMode::Relative | PositionMode::Absolute | PositionMode::Fixed)
                    )))
        {
            break;
        }
        cur = view.get(nid).and_then(|n| n.parent);
    }
    cur.and_then(|d| dom_of.get(&d).copied())
        .unwrap_or(icb_node)
}

/// Inspect `candidates` before `reparent_out_of_flow_subset` and decide whether
/// static positions are unneeded, derivable in a single post-solve pass, or
/// require a pre-reparent Taffy solve.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_static_positions<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    taffy_tree: &TaffyTree<TextLeaf>,
    node_map: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    candidates: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    dom_of_ext: Option<&FxHashMap<NodeId, diting_taffy::tree::NodeId>>,
    icb_node: diting_taffy::tree::NodeId,
) -> StaticHarvestPlan {
    let raw_candidates: Vec<(diting_taffy::tree::NodeId, NodeId)> = candidates
        .iter()
        .filter(|(_, dom_id)| {
            styles.get_style(dom_id).is_some_and(|s| {
                matches!(
                    s.position,
                    Some(PositionMode::Absolute | PositionMode::Fixed)
                ) && ((s.left.is_none() && s.right.is_none())
                    || (s.top.is_none() && s.bottom.is_none()))
            })
        })
        .map(|(t, d)| (*t, *d))
        .collect();
    if raw_candidates.is_empty() {
        return StaticHarvestPlan::NoneNeeded;
    }
    let dom_of_owned;
    let dom_of = match dom_of_ext {
        Some(m) => m,
        None => {
            dom_of_owned = node_map.iter().map(|(k, v)| (*v, *k)).collect();
            &dom_of_owned
        }
    };
    let view = tree.read_view();
    let needs_static: Vec<(
        diting_taffy::tree::NodeId,
        NodeId,
        diting_taffy::tree::NodeId,
    )> = raw_candidates
        .into_iter()
        .filter_map(|(tnid, dom_id)| {
            let fixed = styles
                .get_style(&dom_id)
                .is_some_and(|s| s.position == Some(PositionMode::Fixed));
            let cb_tnid = find_oof_cb_tnid(&view, styles, dom_of, icb_node, dom_id, fixed);
            if taffy_tree.parent(tnid) == Some(cb_tnid) {
                let parent_style = view
                    .get(dom_id)
                    .and_then(|n| n.parent)
                    .and_then(|pd| styles.get_style(&pd));
                let needs_align_fixup = match parent_style.and_then(|p| p.display) {
                    Some(CssDisplay::Grid) => true,
                    Some(CssDisplay::Flex) => styles.get_style(&dom_id).is_some_and(|st| {
                        if st.align_self.is_none() {
                            return false;
                        }
                        let column = matches!(
                            parent_style.and_then(|p| p.flex_direction),
                            Some(CssFlexDirection::Column | CssFlexDirection::ColumnReverse)
                        );
                        if column {
                            st.left.is_none() && st.right.is_none()
                        } else {
                            st.top.is_none() && st.bottom.is_none()
                        }
                    }),
                    _ => false,
                };
                if !needs_align_fixup {
                    return None;
                }
            }
            Some((tnid, dom_id, cb_tnid))
        })
        .collect();
    if needs_static.is_empty() {
        return StaticHarvestPlan::NoneNeeded;
    }

    let needs_static_tnids: FxHashSet<diting_taffy::tree::NodeId> =
        needs_static.iter().map(|&(t, _, _)| t).collect();
    let mut post_entries = Vec::with_capacity(needs_static.len());
    let mut page_has_floats: Option<bool> = None;
    for &(tnid, dom_id, cb_tnid) in &needs_static {
        let Some(entry) = try_plan_single_post_solve(
            &view,
            styles,
            taffy_tree,
            node_map,
            dom_of,
            icb_node,
            tnid,
            dom_id,
            cb_tnid,
            &needs_static_tnids,
            &mut page_has_floats,
        ) else {
            return StaticHarvestPlan::NeedsPreSolve(needs_static);
        };
        post_entries.push(entry);
    }
    StaticHarvestPlan::PostSolve(post_entries)
}

#[inline]
fn inset_is_auto_or_zero(v: LengthPercentageAuto) -> bool {
    match v.expand() {
        ExpandedLengthPercentageAuto::Auto => true,
        ExpandedLengthPercentageAuto::Length(x) => x == 0.0,
        _ => false,
    }
}

/// True when `sib` inside a `Display::Block` container has no clearance or
/// non-zero relative vertical inset, so its exact post-solve
/// `y_offset_for_absolute` matches `block.rs` via `unrounded_layout(sib)` +
/// `cached_final_margins(sib)`.
fn block_prev_sibling_post_solve_ok(
    taffy_tree: &TaffyTree<TextLeaf>,
    sib: diting_taffy::tree::NodeId,
) -> bool {
    let Ok(st) = taffy_tree.style(sib) else {
        // Word node: fixed non-collapsing inline leaf with zero margin/inset.
        return true;
    };
    st.clear == Clear::None
        && inset_is_auto_or_zero(st.inset.top)
        && inset_is_auto_or_zero(st.inset.bottom)
}

#[inline]
fn resolve_align_parent<S: StyleLookup>(
    dom_parent: Option<NodeId>,
    styles: &S,
    dom_of: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
) -> Option<(NodeId, diting_taffy::tree::NodeId)> {
    let dp = dom_parent?;
    let p = styles.get_style(&dp)?;
    if matches!(p.display, Some(CssDisplay::Flex | CssDisplay::Grid)) {
        dom_of.get(&dp).copied().map(|t| (dp, t))
    } else {
        None
    }
}

#[inline]
fn static_block_axes_are_start_unsafe(
    p_ts: &diting_taffy::prelude::Style,
    ts: &diting_taffy::prelude::Style,
    x_auto: bool,
    y_auto: bool,
) -> bool {
    if x_auto {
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
    if y_auto {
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

#[allow(clippy::too_many_arguments)]
fn try_plan_single_post_solve<S: StyleLookup>(
    view: &diting_dom::DomReadView<'_>,
    styles: &S,
    taffy_tree: &TaffyTree<TextLeaf>,
    node_map: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    dom_of: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    tnid: diting_taffy::tree::NodeId,
    dom_id: NodeId,
    cb_tnid: diting_taffy::tree::NodeId,
    needs_static_tnids: &FxHashSet<diting_taffy::tree::NodeId>,
    page_has_floats: &mut Option<bool>,
) -> Option<PostSolveStaticEntry> {
    let fp = taffy_tree.parent(tnid)?;
    let dom_parent = view.get(dom_id).and_then(|n| n.parent);
    let align_parent = resolve_align_parent(dom_parent, styles, dom_of);
    if fp == cb_tnid {
        return Some(PostSolveStaticEntry {
            dom_id,
            flow_parent: fp,
            cb_tnid,
            kind: PostSolveKind::SameCbAlign { tnid, align_parent },
        });
    }
    if !fp_to_cb_no_pending_static_oof(taffy_tree, icb_node, fp, cb_tnid, needs_static_tnids) {
        return None;
    }
    let st = styles.get_style(&dom_id)?;
    let p_ts = taffy_tree.style(fp).ok()?;
    let ts = taffy_tree.style(tnid).ok()?;
    let x_auto = st.left.is_none() && st.right.is_none();
    let y_auto = st.top.is_none() && st.bottom.is_none();

    let (allow_percent_margin, treat_as_flex) = if let Some(&fp_dom) = node_map.get(&fp) {
        let p_css = styles.get_style(&fp_dom)?;
        if is_vertical_writing_mode(p_css) {
            return None;
        }
        if !p_ts.position.is_positioned() {
            // A static-positioned `Display::Block` flow parent (e.g. TodoMVC's
            // `<div class="view">` inside `<li style="position:relative">`)
            // lays out its OOF child against `fp` before reparenting, whereas
            // after reparenting `tnid` is sized against `cb_tnid`. When `fp`
            // is a simple LTR block (`align-content: normal`, non-wrapping)
            // and every auto axis resolves to `(Start, Unsafe)`, the static
            // position offset depends ONLY on `fp`'s layout + margins (never
            // on `tnid`'s own size), so post-solve derivation using
            // `p_state.child_cb` is bit-for-bit identical to a pre-solve pass.
            if p_ts.display != Display::Block
                || p_ts.flex_wrap == FlexWrap::Wrap
                || p_ts.align_content != AlignContent::NORMAL
                || p_ts.direction != Direction::Ltr
                || align_parent.is_some()
                || !static_block_axes_are_start_unsafe(p_ts, ts, x_auto, y_auto)
            {
                return None;
            }
            (true, false)
        } else {
            let flow_wrap_flex = p_ts.display == Display::Block && p_ts.flex_wrap == FlexWrap::Wrap;
            if flow_wrap_flex {
                let has_fl = *page_has_floats
                    .get_or_insert_with(|| styles.any_style(|s| s.float_side.is_some()));
                if has_fl {
                    return None;
                }
            }
            (true, p_ts.display == Display::Flex || flow_wrap_flex)
        }
    } else if p_ts.position == Position::Static
        && p_ts.display == Display::Block
        && p_ts.flex_wrap == FlexWrap::NoWrap
        && p_ts.align_content == AlignContent::NORMAL
        && p_ts.direction == Direction::Ltr
        && align_parent.is_none()
        && static_block_axes_are_start_unsafe(p_ts, ts, x_auto, y_auto)
    {
        // Anonymous static LTR `Display::Block` wrapper (e.g. `float_zone`'s
        // flow column inside `<footer class="footer">` holding `<ul class="filters">`):
        // identical block static-position derivation to a DOM static block once
        // the nearest DOM ancestor is confirmed horizontal writing-mode.
        let mut anc = taffy_tree.parent(fp);
        let mut anc_css = None;
        for _ in 0..16 {
            let Some(a) = anc else { break };
            if let Some(&ad) = node_map.get(&a) {
                anc_css = styles.get_style(&ad);
                break;
            }
            anc = taffy_tree.parent(a);
        }
        if is_vertical_writing_mode(anc_css?) {
            return None;
        }
        (false, false)
    } else {
        // Anonymous inline run wrapper (`run_wrapper_style_dir`): laid out as a
        // wrapping flex row when no page floats trigger `inline_flow::layout`.
        let is_run_flex = p_ts.position == Position::Static
            && (p_ts.display == Display::Flex
                || (p_ts.display == Display::Block && p_ts.flex_wrap == FlexWrap::Wrap));
        if !is_run_flex {
            return None;
        }
        let gp = taffy_tree.parent(fp)?;
        let &gp_dom = node_map.get(&gp)?;
        let gp_css = styles.get_style(&gp_dom)?;
        if is_vertical_writing_mode(gp_css)
            || !taffy_tree
                .style(gp)
                .is_ok_and(|s| s.position.is_positioned())
        {
            return None;
        }
        let has_fl =
            *page_has_floats.get_or_insert_with(|| styles.any_style(|s| s.float_side.is_some()));
        if has_fl {
            return None;
        }
        (false, true)
    };

    if x_auto
        && (!margin_is_simple(ts.margin.left, allow_percent_margin)
            || !margin_is_simple(ts.margin.right, allow_percent_margin))
    {
        return None;
    }
    if y_auto
        && (!margin_is_simple(ts.margin.top, allow_percent_margin)
            || !margin_is_simple(ts.margin.bottom, allow_percent_margin))
    {
        return None;
    }

    let mut prev_block_inflow = None;
    if !treat_as_flex {
        match p_ts.display {
            Display::Block => {
                if p_ts.align_content != AlignContent::NORMAL {
                    return None;
                }
                if y_auto {
                    let mut last_inflow = None;
                    for &sib in taffy_tree.children_slice(fp) {
                        if sib == tnid {
                            break;
                        }
                        let sib_inflow = taffy_tree
                            .style(sib)
                            .map(|s| {
                                s.position != Position::Absolute
                                    && s.display != Display::None
                                    && s.float == Float::None
                            })
                            .unwrap_or(true);
                        if sib_inflow {
                            last_inflow = Some(sib);
                        }
                    }
                    if let Some(prev) = last_inflow {
                        if !block_prev_sibling_post_solve_ok(taffy_tree, prev) {
                            return None;
                        }
                        prev_block_inflow = Some(prev);
                    }
                }
            }
            Display::Grid => {
                let grid_override_covers = align_parent.is_some_and(|(_, t)| t == fp);
                let grid_lines_auto = matches!(ts.grid_row.start, GridPlacement::Auto)
                    && matches!(ts.grid_row.end, GridPlacement::Auto)
                    && matches!(ts.grid_column.start, GridPlacement::Auto)
                    && matches!(ts.grid_column.end, GridPlacement::Auto);
                if !grid_override_covers && !grid_lines_auto {
                    return None;
                }
            }
            _ => return None,
        }
    }

    Some(PostSolveStaticEntry {
        dom_id,
        flow_parent: fp,
        cb_tnid,
        kind: PostSolveKind::Reparented {
            tnid,
            prev_block_inflow,
            align_parent,
            x_auto,
            y_auto,
            treat_as_flex,
        },
    })
}

/// Resolve one auto-inset axis offset from `sp`, matching `diting_taffy::compute::oof::OofAxis::position`
/// bit-for-bit (including `Safe` IMCB overflow fallback).
#[inline]
fn post_solve_oof_axis_offset(
    sp: AxisStaticPosition,
    area_offset: f32,
    area_size: f32,
    box_size: f32,
    margin_start: f32,
    margin_end: f32,
    reversed: bool,
) -> f32 {
    let rel_area = Line {
        start: sp.area.start - area_offset,
        end: sp.area.end - area_offset,
    };
    let align_in = |line: Line<f32>, sz: f32, edge: AxisStaticEdge| match edge {
        AxisStaticEdge::Start => line.start,
        AxisStaticEdge::End => line.end - sz,
        AxisStaticEdge::Center => (line.start + line.end - sz) / 2.0,
    };
    let margin_box_size = box_size + margin_start + margin_end;
    let rel_pos = if sp.align.safety == AlignmentSafety::Safe {
        let mut imcb = match sp.align.keyword {
            AxisStaticEdge::Start => Line {
                start: rel_area.start,
                end: area_size,
            },
            AxisStaticEdge::End => Line {
                start: 0.0,
                end: rel_area.end,
            },
            AxisStaticEdge::Center => {
                let center = (rel_area.start + rel_area.end) / 2.0;
                let sd = center;
                let ed = area_size - center;
                if sd.abs() <= ed.abs() {
                    Line {
                        start: 0.0,
                        end: 2.0 * sd,
                    }
                } else {
                    Line {
                        start: area_size - 2.0 * ed,
                        end: area_size,
                    }
                }
            }
        };
        if imcb.end < imcb.start {
            if reversed {
                imcb.start = imcb.end;
            } else {
                imcb.end = imcb.start;
            }
        }
        if margin_box_size > imcb.end - imcb.start {
            let start_edge = if reversed {
                AxisStaticEdge::End
            } else {
                AxisStaticEdge::Start
            };
            align_in(imcb, margin_box_size, start_edge)
        } else {
            align_in(rel_area, margin_box_size, sp.align.keyword)
        }
    } else {
        align_in(rel_area, margin_box_size, sp.align.keyword)
    };
    area_offset + rel_pos + margin_start
}

/// Compute `(sp_x, sp_y)` for an OOF child of a Flexbox container matching
/// `diting_taffy::compute::flexbox::collect_out_of_flow_candidates` bit-for-bit.
fn flex_static_positions(
    p_ts: &diting_taffy::prelude::Style,
    ts: &diting_taffy::prelude::Style,
    x_area: Line<f32>,
    y_area: Line<f32>,
) -> (AxisStaticPosition, AxisStaticPosition) {
    let dir = p_ts.flex_direction;
    let is_row = matches!(dir, FlexDirection::Row | FlexDirection::RowReverse);
    let is_reverse = matches!(
        dir,
        FlexDirection::RowReverse | FlexDirection::ColumnReverse
    );
    let is_wrap_reverse = p_ts.flex_wrap == FlexWrap::WrapReverse;
    let p_rtl = p_ts.direction == Direction::Rtl;
    let main_is_rtl = is_row && p_rtl;
    let cross_is_rtl = !is_row && p_rtl;
    let main_rev = is_reverse ^ main_is_rtl;
    let cross_rev = is_wrap_reverse ^ cross_is_rtl;

    let main_kw = p_ts.justify_content.keyword();
    let main_start_pos = match main_kw {
        AlignContentKeyword::Start => !main_is_rtl,
        AlignContentKeyword::End => main_is_rtl,
        _ => true,
    };
    let main_edge = match (main_kw, main_rev) {
        (AlignContentKeyword::SpaceBetween, false)
        | (AlignContentKeyword::Normal | AlignContentKeyword::Stretch, false)
        | (AlignContentKeyword::FlexStart, false)
        | (AlignContentKeyword::FlexEnd, true) => AxisStaticEdge::Start,
        (AlignContentKeyword::Start | AlignContentKeyword::End, _) => {
            if main_start_pos {
                AxisStaticEdge::Start
            } else {
                AxisStaticEdge::End
            }
        }
        (AlignContentKeyword::FlexEnd, false)
        | (AlignContentKeyword::FlexStart, true)
        | (AlignContentKeyword::Normal | AlignContentKeyword::Stretch, true)
        | (AlignContentKeyword::SpaceBetween, true) => AxisStaticEdge::End,
        (AlignContentKeyword::SpaceEvenly, _)
        | (AlignContentKeyword::SpaceAround, _)
        | (AlignContentKeyword::Center, _) => AxisStaticEdge::Center,
    };

    let raw_cross = ts.align_self.unwrap_or(p_ts.align_items);
    let norm_cross = AlignItems {
        keyword: if raw_cross.keyword == AlignItemsKeyword::Normal {
            AlignItemsKeyword::Stretch
        } else {
            raw_cross.keyword
        },
        safety: raw_cross.safety,
    }
    .resolve_self_relative(ts.direction, p_ts.direction, !is_row);
    let cross_edge = match (norm_cross.keyword, cross_rev) {
        (AlignItemsKeyword::Start | AlignItemsKeyword::Baseline, _) => {
            if !cross_is_rtl {
                AxisStaticEdge::Start
            } else {
                AxisStaticEdge::End
            }
        }
        (AlignItemsKeyword::End, _) => {
            if cross_is_rtl {
                AxisStaticEdge::Start
            } else {
                AxisStaticEdge::End
            }
        }
        (AlignItemsKeyword::Stretch | AlignItemsKeyword::FlexStart, false)
        | (AlignItemsKeyword::FlexEnd, true) => AxisStaticEdge::Start,
        (AlignItemsKeyword::Stretch | AlignItemsKeyword::FlexStart, true)
        | (AlignItemsKeyword::FlexEnd, false) => AxisStaticEdge::End,
        (AlignItemsKeyword::Center, _) => AxisStaticEdge::Center,
        _ => AxisStaticEdge::Start,
    };

    let main_sp = AxisStaticPosition {
        area: if is_row { x_area } else { y_area },
        align: AxisStaticAlign::from_keyword(main_edge),
    };
    let cross_sp = AxisStaticPosition {
        area: if is_row { y_area } else { x_area },
        align: AxisStaticAlign {
            keyword: cross_edge,
            safety: norm_cross.safety,
            fallback: cross_edge,
        },
    };
    if is_row {
        (main_sp, cross_sp)
    } else {
        (cross_sp, main_sp)
    }
}

/// Apply `#188-2` Flex/Grid DOM-parent self-alignment override identically to
/// `harvest_needs_static_into`.
#[allow(clippy::too_many_arguments)]
fn apply_flex_grid_align_override<S: StyleLookup>(
    styles: &S,
    taffy_tree: &TaffyTree<TextLeaf>,
    node_map: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    dom_id: NodeId,
    tnid: diting_taffy::tree::NodeId,
    parent_dom: NodeId,
    parent_tnid: diting_taffy::tree::NodeId,
    cb_orig: (f32, f32),
    memo: &mut FxHashMap<diting_taffy::tree::NodeId, AbsNodeState>,
    sx: &mut f32,
    sy: &mut f32,
) {
    let (Some(style), Some(parent)) = (styles.get_style(&dom_id), styles.get_style(&parent_dom))
    else {
        return;
    };
    let is_flex = parent.display == Some(CssDisplay::Flex);
    let is_grid = parent.display == Some(CssDisplay::Grid);
    if !is_flex && !is_grid {
        return;
    }
    let (Some(p_state), Ok(playout), Ok(clayout)) = (
        resolve_abs_state_chain(taffy_tree, styles, node_map, icb_node, parent_tnid, memo),
        taffy_tree.layout(parent_tnid),
        taffy_tree.layout(tnid),
    ) else {
        return;
    };
    let prect = p_state.rect;
    let (pb, pp) = (playout.border, playout.padding);
    let ox = prect.x - cb_orig.0 + pb.left + pp.left;
    let oy = prect.y - cb_orig.1 + pb.top + pp.top;
    let cw = (playout.size.width - pb.left - pb.right - pp.left - pp.right).max(0.0);
    let ch = (playout.size.height - pb.top - pb.bottom - pp.top - pp.bottom).max(0.0);
    let mut m = clayout.margin;
    if let Ok(ts) = taffy_tree.style(tnid) {
        let p_u = taffy_tree.unrounded_layout(parent_tnid);
        let p_area_w =
            p_u.size.width - p_u.border.left - p_u.border.right - p_u.scrollbar_size.width;
        m.left = resolve_oof_auto_margin(ts.margin.left, p_area_w);
        m.right = resolve_oof_auto_margin(ts.margin.right, p_area_w);
        m.top = resolve_oof_auto_margin(ts.margin.top, p_area_w);
        m.bottom = resolve_oof_auto_margin(ts.margin.bottom, p_area_w);
    }
    let x_auto = style.left.is_none() && style.right.is_none();
    let y_auto = style.top.is_none() && style.bottom.is_none();
    if is_grid {
        if x_auto {
            let mode = style
                .justify_self
                .or(parent.justify_items)
                .unwrap_or(JustifyMode::FlexStart);
            *sx = ox + m.left + mode.static_offset(cw - m.left - m.right - clayout.size.width);
        }
        if y_auto {
            let mode = style
                .align_self
                .or(parent.align_items)
                .unwrap_or(AlignMode::Stretch);
            *sy = oy + m.top + mode.static_offset(ch - m.top - m.bottom - clayout.size.height);
        }
    } else {
        let column = matches!(
            parent.flex_direction,
            Some(CssFlexDirection::Column | CssFlexDirection::ColumnReverse)
        );
        if column
            && x_auto
            && let Some(mode) = style.align_self
        {
            *sx = ox + m.left + mode.static_offset(cw - m.left - m.right - clayout.size.width);
        }
        if !column
            && y_auto
            && let Some(mode) = style.align_self
        {
            *sy = oy + m.top + mode.static_offset(ch - m.top - m.bottom - clayout.size.height);
        }
    }
}

/// Populate `static_pos` after the single main Taffy solve for a validated
/// [`StaticHarvestPlan::PostSolve`] batch, matching `harvest_static_positions_into`
/// bit-for-bit (including `round_single_layout` rounding and ancestor transforms).
pub(crate) fn apply_post_solve_static_positions<S: StyleLookup>(
    styles: &S,
    taffy_tree: &TaffyTree<TextLeaf>,
    node_map: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    entries: &[PostSolveStaticEntry],
    static_pos: &mut FxHashMap<NodeId, (f32, f32)>,
) {
    let mut memo: FxHashMap<diting_taffy::tree::NodeId, AbsNodeState> = FxHashMap::default();
    for e in entries {
        let cb_orig = if e.cb_tnid == icb_node {
            (0.0, 0.0)
        } else {
            resolve_abs_state_chain(taffy_tree, styles, node_map, icb_node, e.cb_tnid, &mut memo)
                .map_or((0.0, 0.0), |st| (st.rect.x, st.rect.y))
        };
        match e.kind {
            PostSolveKind::SameCbAlign { tnid, align_parent } => {
                let Some(c_state) = resolve_abs_state_chain(
                    taffy_tree, styles, node_map, icb_node, tnid, &mut memo,
                ) else {
                    continue;
                };
                let mut sx = c_state.rect.x - cb_orig.0;
                let mut sy = c_state.rect.y - cb_orig.1;
                if let Some((ap_dom, ap_tnid)) = align_parent {
                    apply_flex_grid_align_override(
                        styles, taffy_tree, node_map, icb_node, e.dom_id, tnid, ap_dom, ap_tnid,
                        cb_orig, &mut memo, &mut sx, &mut sy,
                    );
                }
                static_pos.insert(e.dom_id, (sx, sy));
            }
            PostSolveKind::Reparented {
                tnid,
                prev_block_inflow,
                align_parent,
                x_auto,
                y_auto,
                treat_as_flex,
            } => {
                let Some(p_state) = resolve_abs_state_chain(
                    taffy_tree,
                    styles,
                    node_map,
                    icb_node,
                    e.flow_parent,
                    &mut memo,
                ) else {
                    continue;
                };
                let (Ok(p_ts), Ok(ts)) = (taffy_tree.style(e.flow_parent), taffy_tree.style(tnid))
                else {
                    continue;
                };
                let p_u = taffy_tree.unrounded_layout(e.flow_parent);
                let x_u = taffy_tree.unrounded_layout(tnid);
                let (cum_x, cum_y) =
                    cumulative_unrounded_origin(taffy_tree, icb_node, e.flow_parent);
                let p_rtl = p_ts.direction == Direction::Rtl;
                let sb_l = if p_rtl { p_u.scrollbar_size.width } else { 0.0 };
                let sb_r = if p_rtl { 0.0 } else { p_u.scrollbar_size.width };
                let sb_b = p_u.scrollbar_size.height;
                let area_off_x = p_u.border.left + sb_l;
                let area_off_y = p_u.border.top;
                let area_w =
                    p_u.size.width - p_u.border.left - p_u.border.right - p_u.scrollbar_size.width;
                let area_h = p_u.size.height - p_u.border.top - p_u.border.bottom - sb_b;
                let x_area = Line {
                    start: p_u.border.left + p_u.padding.left + sb_l,
                    end: p_u.size.width - p_u.border.right - p_u.padding.right - sb_r,
                };
                let y_area = Line {
                    start: p_u.border.top + p_u.padding.top,
                    end: p_u.size.height - p_u.border.bottom - p_u.padding.bottom - sb_b,
                };

                let (sp_x, sp_y) = if treat_as_flex {
                    flex_static_positions(p_ts, ts, x_area, y_area)
                } else if p_ts.display == Display::Grid {
                    let js = ts
                        .justify_self
                        .unwrap_or(p_ts.justify_items)
                        .resolve_self_relative(ts.direction, p_ts.direction, true);
                    let as_v = ts
                        .align_self
                        .unwrap_or(p_ts.align_items)
                        .resolve_self_relative(ts.direction, p_ts.direction, false);
                    (
                        AxisStaticPosition::from_alignment(js, x_area, p_rtl),
                        AxisStaticPosition::from_alignment(as_v, y_area, false),
                    )
                } else {
                    let js = ts
                        .justify_self
                        .unwrap_or(p_ts.justify_items)
                        .resolve_self_relative(ts.direction, p_ts.direction, true);
                    let as_v = ts
                        .align_self
                        .unwrap_or(AlignItems::NORMAL)
                        .resolve_self_relative(ts.direction, p_ts.direction, false);
                    let base_y = if y_auto {
                        match prev_block_inflow {
                            Some(prev) => {
                                let prev_u = taffy_tree.unrounded_layout(prev);
                                let (_, bot_m, can_collapse_through) =
                                    taffy_tree.cached_final_margins(prev).unwrap_or((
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
                            }
                            None => y_area.start,
                        }
                    } else {
                        0.0
                    };
                    (
                        AxisStaticPosition::from_alignment(js, x_area, p_rtl),
                        AxisStaticPosition::from_alignment(
                            as_v,
                            Line {
                                start: base_y,
                                end: base_y,
                            },
                            false,
                        ),
                    )
                };

                let loc_x = if x_auto {
                    let ml = resolve_oof_auto_margin(ts.margin.left, area_w);
                    let mr = resolve_oof_auto_margin(ts.margin.right, area_w);
                    let off_x = post_solve_oof_axis_offset(
                        sp_x,
                        area_off_x,
                        area_w,
                        x_u.size.width,
                        ml,
                        mr,
                        p_rtl,
                    );
                    taffy_round(cum_x + off_x) - taffy_round(cum_x)
                } else {
                    0.0
                };
                let loc_y = if y_auto {
                    let mt = resolve_oof_auto_margin(ts.margin.top, area_w);
                    let mb = resolve_oof_auto_margin(ts.margin.bottom, area_w);
                    let off_y = post_solve_oof_axis_offset(
                        sp_y,
                        area_off_y,
                        area_h,
                        x_u.size.height,
                        mt,
                        mb,
                        false,
                    );
                    taffy_round(cum_y + off_y) - taffy_round(cum_y)
                } else {
                    0.0
                };
                // `loc_x` / `loc_y` are computed relative to `e.flow_parent`'s
                // border-box origin (`p_state.child_base`, which equals
                // `p_state.child_cb` for positioned parents and includes the
                // flow offset from `cb_tnid` for `position: static` parents).
                let mut sx = p_state.child_base.0 + loc_x - cb_orig.0;
                let mut sy = p_state.child_base.1 + loc_y - cb_orig.1;
                if let Some((ap_dom, ap_tnid)) = align_parent {
                    apply_flex_grid_align_override(
                        styles, taffy_tree, node_map, icb_node, e.dom_id, tnid, ap_dom, ap_tnid,
                        cb_orig, &mut memo, &mut sx, &mut sy,
                    );
                }
                static_pos.insert(e.dom_id, (sx, sy));
            }
        }
    }
}

/// Build the ancestor chain `[id, ..., root_id]` in the composed/flat tree.
fn composed_ancestor_chain(
    tree: &DomTree,
    id: NodeId,
    root_id: NodeId,
    has_shadows: bool,
) -> Option<Vec<NodeId>> {
    let mut chain = Vec::with_capacity(16);
    if !has_shadows {
        let view = tree.read_view();
        let mut cur = Some(id);
        for _ in 0..MAX_WALK_DEPTH {
            let c = cur?;
            chain.push(c);
            if c == root_id {
                return Some(chain);
            }
            cur = view.get(c).and_then(|n| n.parent);
        }
        return None;
    }
    let mut cur = Some(id);
    for _ in 0..MAX_WALK_DEPTH {
        let c = cur?;
        chain.push(c);
        if c == root_id {
            return Some(chain);
        }
        cur = composed_parent_of(tree, c);
    }
    None
}

fn compare_chains_with_cache(
    tree: &DomTree,
    has_shadows: bool,
    chain_a: &[NodeId],
    chain_b: &[NodeId],
    lca_kids_cache: &mut FxHashMap<NodeId, Vec<NodeId>>,
) -> Ordering {
    let mut ia = chain_a.len();
    let mut ib = chain_b.len();
    let mut lca = None;
    while ia > 0 && ib > 0 && chain_a[ia - 1] == chain_b[ib - 1] {
        lca = Some(chain_a[ia - 1]);
        ia -= 1;
        ib -= 1;
    }
    if ia == 0 && ib == 0 {
        return Ordering::Equal;
    }
    if ia == 0 {
        return Ordering::Less;
    }
    if ib == 0 {
        return Ordering::Greater;
    }
    let (ca, cb) = (chain_a[ia - 1], chain_b[ib - 1]);
    let Some(parent) = lca else {
        return Ordering::Equal;
    };
    if !has_shadows {
        let view = tree.read_view();
        let mut cur = view.get(parent).and_then(|n| n.first_child);
        for _ in 0..view.node_slot_count().saturating_add(16) {
            let Some(cid) = cur else { break };
            if cid == ca {
                return Ordering::Less;
            }
            if cid == cb {
                return Ordering::Greater;
            }
            cur = view.get(cid).and_then(|n| n.next_sibling);
        }
        return Ordering::Equal;
    }
    let kids = lca_kids_cache
        .entry(parent)
        .or_insert_with(|| render_children(tree, parent));
    for &cid in kids.iter() {
        if cid == ca {
            return Ordering::Less;
        }
        if cid == cb {
            return Ordering::Greater;
        }
    }
    Ordering::Equal
}

/// Compare two DOM nodes in composed/flat-tree pre-order under `root_id` in
/// O(depth) without walking the entire document.
pub(crate) fn composed_preorder_cmp(
    tree: &DomTree,
    a: NodeId,
    b: NodeId,
    root_id: NodeId,
) -> Option<Ordering> {
    if a == b {
        return Some(Ordering::Equal);
    }
    let has_shadows = tree.subtree_has_shadow_roots(root_id);
    let ca = composed_ancestor_chain(tree, a, root_id, has_shadows)?;
    let cb = composed_ancestor_chain(tree, b, root_id, has_shadows)?;
    let mut cache = FxHashMap::default();
    Some(compare_chains_with_cache(
        tree,
        has_shadows,
        &ca,
        &cb,
        &mut cache,
    ))
}

/// Sort `reparents` into composed document pre-order ONLY when two or more
/// reparents share the same `target` containing block. Uses O(k·depth) LCA
/// chain comparison for small duplicate groups and falls back to an iterative
/// pre-order walk for large groups.
pub(crate) fn sort_reparents_fast(
    tree: &DomTree,
    node_map: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    roots: &[NodeId],
    reparents: &mut [(diting_taffy::tree::NodeId, diting_taffy::tree::NodeId)],
) {
    if reparents.len() <= 1 {
        return;
    }
    // Check if any target CB receives >= 2 reparented children; if all targets
    // are distinct, relative order between them has zero observable effect.
    let mut seen_targets: FxHashSet<diting_taffy::tree::NodeId> =
        FxHashSet::with_capacity_and_hasher(reparents.len(), Default::default());
    let mut dup_targets: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
    for &(_, target) in reparents.iter() {
        if !seen_targets.insert(target) {
            dup_targets.insert(target);
        }
    }
    if dup_targets.is_empty() {
        return;
    }

    // Fast path: O(k·depth) chain sort over ONLY the duplicate-target entries
    // when single-rooted and <= 32 entries share a target.
    if roots.len() == 1 {
        let root_id = roots[0];
        let dup_indices: Vec<usize> = reparents
            .iter()
            .enumerate()
            .filter_map(|(i, &(_, t))| dup_targets.contains(&t).then_some(i))
            .collect();
        if dup_indices.len() <= 32 {
            let has_shadows = tree.subtree_has_shadow_roots(root_id);
            let mut chains: Vec<(
                usize,
                (diting_taffy::tree::NodeId, diting_taffy::tree::NodeId),
                Vec<NodeId>,
            )> = Vec::with_capacity(dup_indices.len());
            let mut all_ok = true;
            for &idx in &dup_indices {
                let item = reparents[idx];
                if let Some(&dom_id) = node_map.get(&item.0)
                    && let Some(ch) = composed_ancestor_chain(tree, dom_id, root_id, has_shadows)
                {
                    chains.push((idx, item, ch));
                } else {
                    all_ok = false;
                    break;
                }
            }
            if all_ok {
                let mut lca_cache: FxHashMap<NodeId, Vec<NodeId>> = FxHashMap::default();
                chains.sort_by(|a, b| {
                    compare_chains_with_cache(tree, has_shadows, &a.2, &b.2, &mut lca_cache)
                });
                for (slot_pos, (_, item, _)) in dup_indices.iter().zip(chains) {
                    reparents[*slot_pos] = item;
                }
                return;
            }
        }
    }

    // General fallback: iterative pre-order walk over `roots`.
    let mut rank: FxHashMap<NodeId, usize> = FxHashMap::default();
    let mut ctr = 0usize;
    for &root_id in roots {
        let has_shadows = tree.subtree_has_shadow_roots(root_id);
        let cap = tree.node_slot_count().saturating_add(16);
        let mut stack: Vec<(NodeId, usize)> = Vec::with_capacity(64);
        stack.push((root_id, 0));
        let mut steps = 0usize;
        if !has_shadows {
            let view = tree.read_view();
            while let Some((id, depth)) = stack.pop() {
                steps += 1;
                if steps > cap || depth >= MAX_WALK_DEPTH {
                    continue;
                }
                rank.insert(id, ctr);
                ctr += 1;
                let mut child = view.get(id).and_then(|n| n.last_child);
                let mut csteps = 0usize;
                while let Some(cid) = child {
                    csteps += 1;
                    if csteps > cap {
                        break;
                    }
                    stack.push((cid, depth + 1));
                    child = view.get(cid).and_then(|cn| cn.prev_sibling);
                }
            }
        } else {
            while let Some((id, depth)) = stack.pop() {
                steps += 1;
                if steps > cap || depth >= MAX_WALK_DEPTH {
                    continue;
                }
                rank.insert(id, ctr);
                ctr += 1;
                let kids = render_children(tree, id);
                for cid in kids.into_iter().rev() {
                    stack.push((cid, depth + 1));
                }
            }
        }
    }
    reparents.sort_by_key(|(taffy_nid, _)| {
        node_map
            .get(taffy_nid)
            .and_then(|d| rank.get(d))
            .copied()
            .unwrap_or(usize::MAX)
    });
}

/// Zero-alloc composed-tree scan collecting `<img>` and `<input type="image">`
/// element IDs under `root_id` (handling shadow roots, `<slot>` assignment, and
/// `<noscript>` suppression without allocating `render_children` `Vec`s per node).
pub(crate) fn collect_candidate_img_nodes(
    tree: &DomTree,
    root_id: NodeId,
    has_shadows: bool,
    out: &mut Vec<NodeId>,
) {
    let cap = tree.node_slot_count().saturating_add(16);
    let mut stack: Vec<(NodeId, usize)> = Vec::with_capacity(64);
    stack.push((root_id, 0));
    let mut steps = 0usize;
    let mut pending_slots: Vec<(NodeId, usize)> = Vec::new();

    loop {
        {
            let view = tree.read_view();
            while let Some((id, depth)) = stack.pop() {
                steps += 1;
                if steps > cap || depth >= MAX_WALK_DEPTH {
                    continue;
                }
                let Some(node) = view.get(id) else {
                    continue;
                };
                if let Some(el) = node.as_element() {
                    let tag = el.local.as_str();
                    if tag == "img" {
                        out.push(id);
                        continue;
                    }
                    if tag == "input" {
                        if node
                            .get_attribute("type")
                            .is_some_and(|t| t.trim().eq_ignore_ascii_case("image"))
                        {
                            out.push(id);
                        }
                        continue;
                    }
                    // Replaced/raw-text/void subtrees never build HTML `<img>`
                    // children in `element_build` (skips thousands of `<svg>`
                    // `<path>`/`<rect>`/`<defs>`/`<style>` nodes in Complex-DOM!).
                    if matches!(
                        tag,
                        "svg"
                            | "style"
                            | "script"
                            | "textarea"
                            | "canvas"
                            | "video"
                            | "audio"
                            | "iframe"
                            | "select"
                            | "br"
                            | "hr"
                    ) || (tag == "noscript" && &*el.ns == HTML_NS)
                    {
                        continue;
                    }
                    if has_shadows && tag == "slot" && &*el.ns == HTML_NS {
                        pending_slots.push((id, depth));
                        break;
                    }
                }
                let container = if has_shadows {
                    view.shadow_root(id).unwrap_or(id)
                } else {
                    id
                };
                let mut c = view.get(container).and_then(|n| n.last_child);
                let mut csteps = 0usize;
                while let Some(cid) = c {
                    csteps += 1;
                    if csteps > cap {
                        break;
                    }
                    let Some(cn) = view.get(cid) else {
                        break;
                    };
                    c = cn.prev_sibling;
                    if cn.is_element() {
                        stack.push((cid, depth + 1));
                    }
                }
            }
        }
        let Some((slot_id, depth)) = pending_slots.pop() else {
            break;
        };
        let next_kids = match tree.assigned_nodes(slot_id) {
            Some(assigned) if !assigned.is_empty() => assigned,
            _ => tree.children(slot_id),
        };
        for cid in next_kids.into_iter().rev() {
            stack.push((cid, depth + 1));
        }
    }
}

/// Stack-buffered child slice for [`render_children_fast_view`]: avoids heap
/// allocation for elements with `<= 8` composed children (95%+ of DOM nodes).
pub(crate) enum SmallChildren {
    Inline { buf: [NodeId; 8], len: u8 },
    Heap(Vec<NodeId>),
}

impl std::ops::Deref for SmallChildren {
    type Target = [NodeId];
    #[inline]
    fn deref(&self) -> &[NodeId] {
        match self {
            SmallChildren::Inline { buf, len } => &buf[..*len as usize],
            SmallChildren::Heap(v) => v.as_slice(),
        }
    }
}

/// Fast composed children fetch: returns an empty inline slice with zero
/// allocation for childless leaves, uses a stack buffer for `<= 8` children,
/// skips non-element/non-text nodes (comments, PIs, doctypes), and only falls
/// back to `render_children` when a `<slot>` or `<noscript>` is present.
#[inline]
pub(crate) fn render_children_fast_view(
    view: &diting_dom::DomReadView<'_>,
    tree: &DomTree,
    has_shadows: bool,
    id: NodeId,
) -> SmallChildren {
    let container = if has_shadows {
        view.shadow_root(id).unwrap_or(id)
    } else {
        id
    };
    let Some(first) = view.get(container).and_then(|n| n.first_child) else {
        return SmallChildren::Inline {
            buf: [id; 8],
            len: 0,
        };
    };
    let mut buf = [id; 8];
    let mut len = 0usize;
    let mut heap: Option<Vec<NodeId>> = None;
    let mut has_special = false;
    let max_nodes = view.node_slot_count();
    let mut visited = 0usize;
    let mut child = Some(first);
    while let Some(cid) = child {
        if visited >= max_nodes {
            break;
        }
        visited += 1;
        let Some(cn) = view.get(cid) else {
            break;
        };
        child = cn.next_sibling;
        let keep = if let Some(el) = cn.as_element() {
            if &*el.ns == HTML_NS && matches!(el.local.as_str(), "slot" | "noscript") {
                has_special = true;
                break;
            }
            true
        } else {
            cn.is_text()
        };
        if !keep {
            continue;
        }
        if let Some(ref mut v) = heap {
            v.push(cid);
        } else if len < 8 {
            buf[len] = cid;
            len += 1;
        } else {
            let mut v = Vec::with_capacity(16);
            v.extend_from_slice(&buf);
            v.push(cid);
            heap = Some(v);
        }
    }
    if !has_special {
        return match heap {
            Some(v) => SmallChildren::Heap(v),
            None => SmallChildren::Inline {
                buf,
                len: len as u8,
            },
        };
    }
    SmallChildren::Heap(render_children(tree, id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diting_fonts::font_book;
    use crate::layout_solve::{ImageDecodeMode, layout_solve_rooted_core};
    use crate::{compute_styles_timed, layout_collect_geometry};
    use diting_css::{CssMediaType, parse_stylesheet_full};
    use diting_dom::tree_sink::parse_html;

    type StaticPlanResult = (
        &'static str,
        FxHashMap<NodeId, (f32, f32)>,
        FxHashMap<NodeId, (f32, f32)>,
        std::collections::HashMap<NodeId, crate::Rect>,
        std::collections::HashMap<NodeId, crate::Rect>,
    );

    fn solve_and_plan_kind(html: &str, css: &str) -> StaticPlanResult {
        let tree = parse_html(html);
        let (rules, keyframes, _) = parse_stylesheet_full(
            css,
            (800.0, 600.0),
            CssMediaType::Screen,
            &diting_css::MediaOverrides::default(),
        );
        let styles =
            compute_styles_timed(&tree, &rules, &keyframes, None, &[], (800.0, 600.0), None);
        let fonts = font_book();
        let root_id = tree
            .children(tree.document())
            .into_iter()
            .find(|&id| tree.with_node(id, |n| n.is_element()).unwrap_or(false))
            .unwrap();
        let (solved, _, _) = layout_solve_rooted_core(
            &tree,
            &styles,
            &fonts,
            800.0,
            600.0,
            None,
            None,
            Some(root_id),
            None,
            ImageDecodeMode::DimensionsOnly,
            false,
        );
        // Compare against forced pre-solve + reparent + main solve oracle.
        let mut taffy2 = crate::flow_tree::FlowTree::new();
        let mut node_map2 = FxHashMap::default();
        let mut flat2 = FxHashMap::default();
        let mut rw2 = FxHashSet::default();
        let mut tmeta2 = crate::table::TableBuildMeta::default();
        let has_fl = styles.values().any(|s| s.float_side.is_some());
        let root_t = crate::element_build::build_element_with_flags(
            &tree,
            root_id,
            &styles,
            &solved.images,
            &fonts,
            &mut taffy2,
            &mut node_map2,
            &mut flat2,
            &mut rw2,
            &mut tmeta2,
            has_fl,
        )
        .unwrap();
        let icb = taffy2
            .new_with_children(
                diting_taffy::prelude::Style {
                    display: Display::Block,
                    size: diting_taffy::prelude::Size {
                        width: diting_taffy::prelude::Dimension::length(800.0),
                        height: diting_taffy::prelude::Dimension::length(600.0),
                    },
                    ..Default::default()
                },
                &[root_t],
            )
            .unwrap();
        let plan =
            plan_static_positions(&tree, &styles, &taffy2, &node_map2, &node_map2, None, icb);
        let plan_name = match &plan {
            StaticHarvestPlan::NoneNeeded => "NoneNeeded",
            StaticHarvestPlan::PostSolve(_) => "PostSolve",
            StaticHarvestPlan::NeedsPreSolve(_) => "NeedsPreSolve",
        };
        let mut pre_static = FxHashMap::default();
        let all_needs: Vec<_> = match plan {
            StaticHarvestPlan::NoneNeeded => Vec::new(),
            StaticHarvestPlan::PostSolve(entries) => entries
                .into_iter()
                .map(|e| {
                    let tnid = match e.kind {
                        PostSolveKind::Reparented { tnid, .. }
                        | PostSolveKind::SameCbAlign { tnid, .. } => tnid,
                    };
                    (tnid, e.dom_id, e.cb_tnid)
                })
                .collect(),
            StaticHarvestPlan::NeedsPreSolve(v) => v,
        };
        let avail = diting_taffy::prelude::Size {
            width: diting_taffy::prelude::AvailableSpace::Definite(800.0),
            height: diting_taffy::prelude::AvailableSpace::MaxContent,
        };
        crate::solve_fixup::harvest_needs_static_into(
            &tree,
            &styles,
            &fonts,
            &mut taffy2,
            &node_map2,
            None,
            icb,
            avail,
            &all_needs,
            &mut pre_static,
        );
        crate::solve_fixup::reparent_out_of_flow_subset(
            &tree,
            &styles,
            &mut taffy2,
            &node_map2,
            &node_map2,
            None,
            icb,
            &[root_id],
        );
        let _ = crate::solve_fixup::re_solve_taffy(&mut taffy2, &fonts, icb, avail);
        let post_rects = layout_collect_geometry(&tree, &styles, &fonts, &solved, 800.0).0;
        let mut oracle_solved = crate::layout_solve::SolvedGeometry::aborted();
        oracle_solved.taffy_tree = taffy2;
        oracle_solved.node_map = node_map2;
        oracle_solved.flattened = flat2;
        oracle_solved.static_pos = pre_static.clone();
        oracle_solved.icb_node = Some(icb);
        oracle_solved.run_wrappers = rw2;
        oracle_solved.images = solved.images.clone();
        oracle_solved.text_src = solved.text_src.clone();
        oracle_solved.baseline_shifts = crate::layout_solve::compute_baseline_shifts(
            &tree,
            &oracle_solved.node_map,
            &styles,
            &oracle_solved.taffy_tree,
            &oracle_solved.run_wrappers,
            &fonts,
        );
        let pre_rects = layout_collect_geometry(&tree, &styles, &fonts, &oracle_solved, 800.0).0;
        (
            plan_name,
            solved.static_pos.clone(),
            pre_static,
            post_rects,
            pre_rects,
        )
    }

    #[test]
    fn post_solve_handles_todomvc_static_flow_parent_and_footer_float_column() {
        let html = r##"<html><body>
            <section class="todoapp">
                <ul class="todo-list">
                    <li><div class="view"><input class="toggle" type="checkbox"><label>Item 1</label><button class="destroy"></button></div></li>
                    <li><div class="view"><input class="toggle" type="checkbox"><label>Item 2</label><button class="destroy"></button></div></li>
                </ul>
                <footer class="footer">
                    <span class="todo-count"><strong>2</strong> items left</span>
                    <ul class="filters"><li><a href="#/">All</a></li><li><a href="#/active">Active</a></li></ul>
                    <button class="clear-completed">Clear completed</button>
                </footer>
            </section>
        </body></html>"##;
        let css = r#"
            body { margin: 0; }
            .todoapp { position: relative; width: 550px; }
            .todo-list { margin: 0; padding: 0; list-style: none; }
            .todo-list li { position: relative; font-size: 24px; border-bottom: 1px solid #ededed; }
            .todo-list li .toggle { position: absolute; top: 0; bottom: 0; margin: auto 0; width: 40px; height: 40px; }
            .todo-list li .destroy { position: absolute; top: 0; right: 10px; bottom: 0; width: 40px; height: 40px; margin: auto 0; }
            .footer { padding: 10px 15px; height: 20px; text-align: center; font-size: 15px; border-top: 1px solid #e6e6e6; }
            .footer:before { content: ""; position: absolute; right: 0; bottom: 0; left: 0; height: 50px; }
            .todo-count { float: left; text-align: left; }
            .filters { margin: 0; padding: 0; list-style: none; position: absolute; right: 0; left: 0; }
            .filters li { display: inline; }
            .clear-completed { float: right; position: relative; line-height: 19px; }
        "#;
        let (plan_name, post_static, pre_static, post_rects, pre_rects) =
            solve_and_plan_kind(html, css);
        assert_eq!(
            plan_name, "PostSolve",
            "TodoMVC static parents & float-column footer must use PostSolve"
        );
        assert_eq!(post_static.len(), pre_static.len());
        assert_eq!(
            post_rects, pre_rects,
            "PostSolve collected rects must match NeedsPreSolve oracle bit-for-bit"
        );
    }

    #[test]
    fn post_solve_bails_on_vertical_writing_mode_static_float_column() {
        let html = r#"<html><body>
            <div class="cb"><div class="vert"><span class="fl">L</span><div class="oof">hi</div></div></div>
        </body></html>"#;
        let css = r#"
            body { margin: 0; }
            .cb { position: relative; width: 400px; height: 200px; }
            .vert { writing-mode: vertical-rl; width: 200px; height: 100px; }
            .fl { float: left; width: 20px; height: 20px; }
            .oof { position: absolute; width: 50px; height: 20px; }
        "#;
        let (plan_name, post_static, pre_static, post_rects, pre_rects) =
            solve_and_plan_kind(html, css);
        assert_eq!(
            plan_name, "NeedsPreSolve",
            "vertical writing-mode parent must bail to NeedsPreSolve"
        );
        assert_eq!(post_static, pre_static);
        assert_eq!(post_rects, pre_rects);
    }
}
