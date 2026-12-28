//! Single-pass post-solve static-position derivation, O(k·depth) reparent
//! ordering, and zero-alloc composed-tree image scanning for `solve_fixup` /
//! `layout_solve`.

use std::cmp::Ordering;
use std::collections::HashMap;

use diting_css::{
    AlignMode, Display as CssDisplay, FlexDirection as CssFlexDirection, JustifyMode, PositionMode,
};
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::CollapsibleMarginSet;
use diting_taffy::prelude::{
    AlignContent, AlignItems, Display, FlexDirection, FlexWrap, JustifyContent,
    LengthPercentageAuto, Position,
};
use diting_taffy::style::{Clear, Direction, ExpandedLengthPercentageAuto, Float, Overflow};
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
    /// `flow_parent` (+ optional preceding block in-flow sibling) using exact
    /// unrounded layout + cached final margin-collapse metadata.
    Reparented {
        prev_block_inflow: Option<diting_taffy::tree::NodeId>,
        x_auto: bool,
        y_auto: bool,
        margin_left: f32,
        margin_top: f32,
    },
    /// Unreparented Grid/Flex direct OOF child (`flow_parent == cb_tnid`):
    /// apply the `#188-2` self-alignment formula directly after the single main
    /// solve (eliminating the pre-reparent Taffy solve).
    SameCbAlign { tnid: diting_taffy::tree::NodeId },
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
fn definite_px_margin(m: LengthPercentageAuto) -> Option<f32> {
    match m.expand() {
        ExpandedLengthPercentageAuto::Length(v) => Some(v),
        _ => None,
    }
}

fn ancestor_chain_all_inflow(
    taffy_tree: &TaffyTree<TextLeaf>,
    icb_node: diting_taffy::tree::NodeId,
    start: diting_taffy::tree::NodeId,
) -> bool {
    let mut cur = start;
    for _ in 0..256 {
        if cur == icb_node {
            return true;
        }
        if taffy_tree
            .style(cur)
            .is_ok_and(|s| s.position == Position::Absolute)
        {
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
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    candidates: &HashMap<diting_taffy::tree::NodeId, NodeId>,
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

    let mut post_entries = Vec::with_capacity(needs_static.len());
    for &(tnid, dom_id, cb_tnid) in &needs_static {
        let Some(entry) = try_plan_single_post_solve(
            tree, &view, styles, taffy_tree, node_map, icb_node, tnid, dom_id, cb_tnid,
        ) else {
            return StaticHarvestPlan::NeedsPreSolve(needs_static);
        };
        post_entries.push(entry);
    }
    StaticHarvestPlan::PostSolve(post_entries)
}

/// True when `sib` inside a `Display::Block` container has no clearance or
/// relative vertical inset, so its exact post-solve `y_offset_for_absolute`
/// matches `block.rs` via `unrounded_layout(sib)` + `cached_final_margins(sib)`.
fn block_prev_sibling_post_solve_ok(
    taffy_tree: &TaffyTree<TextLeaf>,
    sib: diting_taffy::tree::NodeId,
) -> bool {
    let Ok(st) = taffy_tree.style(sib) else {
        // Word node: fixed non-collapsing inline leaf with zero margin/inset.
        return true;
    };
    st.clear == Clear::None && st.inset.top.is_auto() && st.inset.bottom.is_auto()
}

#[allow(clippy::too_many_arguments)]
fn try_plan_single_post_solve<S: StyleLookup>(
    tree: &DomTree,
    view: &diting_dom::DomReadView<'_>,
    styles: &S,
    taffy_tree: &TaffyTree<TextLeaf>,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    tnid: diting_taffy::tree::NodeId,
    dom_id: NodeId,
    cb_tnid: diting_taffy::tree::NodeId,
) -> Option<PostSolveStaticEntry> {
    let fp = taffy_tree.parent(tnid)?;
    let &fp_dom = node_map.get(&fp)?;
    let dom_parent = view.get(dom_id).and_then(|n| n.parent);
    if fp == cb_tnid {
        if dom_parent == Some(fp_dom) && ancestor_chain_all_inflow(taffy_tree, icb_node, fp) {
            return Some(PostSolveStaticEntry {
                dom_id,
                flow_parent: fp,
                cb_tnid,
                kind: PostSolveKind::SameCbAlign { tnid },
            });
        }
        return None;
    }
    let is_direct_or_shadow_child = dom_parent == Some(fp_dom)
        || dom_parent.is_some_and(|p| tree.shadow_host(p) == Some(fp_dom));
    if !is_direct_or_shadow_child {
        return None;
    }
    if !ancestor_chain_all_inflow(taffy_tree, icb_node, fp) {
        return None;
    }
    let st = styles.get_style(&dom_id)?;
    let p_css = styles.get_style(&fp_dom)?;
    if is_vertical_writing_mode(p_css) {
        return None;
    }
    let p_ts = taffy_tree.style(fp).ok()?;
    let ts = taffy_tree.style(tnid).ok()?;
    if p_ts.direction != Direction::Ltr
        || p_ts.overflow.x == Overflow::Scroll
        || p_ts.overflow.y == Overflow::Scroll
    {
        return None;
    }
    let x_auto = st.left.is_none() && st.right.is_none();
    let y_auto = st.top.is_none() && st.bottom.is_none();
    let mut margin_left = 0.0f32;
    let mut margin_top = 0.0f32;
    let mut prev_block_inflow = None;

    match p_ts.display {
        Display::Block => {
            if p_ts.align_content != AlignContent::NORMAL {
                return None;
            }
            if x_auto {
                let js_start = matches!(
                    ts.justify_self,
                    None | Some(
                        AlignItems::NORMAL
                            | AlignItems::START
                            | AlignItems::FLEX_START
                            | AlignItems::STRETCH
                    )
                );
                let ji_start = matches!(
                    p_ts.justify_items,
                    AlignItems::NORMAL
                        | AlignItems::START
                        | AlignItems::FLEX_START
                        | AlignItems::STRETCH
                );
                if !js_start || !ji_start {
                    return None;
                }
                margin_left = definite_px_margin(ts.margin.left)?;
            }
            if y_auto {
                let as_start = matches!(
                    ts.align_self,
                    None | Some(
                        AlignItems::NORMAL
                            | AlignItems::START
                            | AlignItems::FLEX_START
                            | AlignItems::STRETCH
                    )
                );
                if !as_start {
                    return None;
                }
                margin_top = definite_px_margin(ts.margin.top)?;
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
        Display::Flex => {
            if !matches!(
                p_ts.flex_direction,
                FlexDirection::Row | FlexDirection::Column
            ) || !matches!(p_ts.flex_wrap, FlexWrap::NoWrap | FlexWrap::Wrap)
            {
                return None;
            }
            let is_row = p_ts.flex_direction == FlexDirection::Row;
            let main_start = matches!(
                p_ts.justify_content,
                JustifyContent::NORMAL
                    | JustifyContent::START
                    | JustifyContent::FLEX_START
                    | JustifyContent::STRETCH
                    | JustifyContent::SPACE_BETWEEN
            );
            let eff_cross = ts.align_self.unwrap_or(p_ts.align_items);
            let cross_start = matches!(
                eff_cross,
                AlignItems::NORMAL
                    | AlignItems::START
                    | AlignItems::FLEX_START
                    | AlignItems::STRETCH
                    | AlignItems::BASELINE
            );
            if x_auto {
                let ok = if is_row {
                    main_start
                } else {
                    cross_start && st.align_self.is_none()
                };
                if !ok {
                    return None;
                }
                margin_left = definite_px_margin(ts.margin.left)?;
            }
            if y_auto {
                let ok = if is_row {
                    cross_start && st.align_self.is_none()
                } else {
                    main_start
                };
                if !ok {
                    return None;
                }
                margin_top = definite_px_margin(ts.margin.top)?;
            }
        }
        _ => return None,
    }

    Some(PostSolveStaticEntry {
        dom_id,
        flow_parent: fp,
        cb_tnid,
        kind: PostSolveKind::Reparented {
            prev_block_inflow,
            x_auto,
            y_auto,
            margin_left,
            margin_top,
        },
    })
}

/// Populate `static_pos` after the single main Taffy solve for a validated
/// [`StaticHarvestPlan::PostSolve`] batch, matching `harvest_static_positions_into`
/// bit-for-bit (including `round_single_layout` rounding and ancestor transforms).
pub(crate) fn apply_post_solve_static_positions<S: StyleLookup>(
    styles: &S,
    taffy_tree: &TaffyTree<TextLeaf>,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    entries: &[PostSolveStaticEntry],
    static_pos: &mut HashMap<NodeId, (f32, f32)>,
) {
    let mut memo: FxHashMap<diting_taffy::tree::NodeId, AbsNodeState> = FxHashMap::default();
    for e in entries {
        match e.kind {
            PostSolveKind::SameCbAlign { tnid } => {
                let Some(c_state) = resolve_abs_state_chain(
                    taffy_tree, styles, node_map, icb_node, tnid, &mut memo,
                ) else {
                    continue;
                };
                let cb_orig = if e.cb_tnid == icb_node {
                    (0.0, 0.0)
                } else {
                    resolve_abs_state_chain(
                        taffy_tree, styles, node_map, icb_node, e.cb_tnid, &mut memo,
                    )
                    .map_or((0.0, 0.0), |st| (st.rect.x, st.rect.y))
                };
                let mut sx = c_state.rect.x - cb_orig.0;
                let mut sy = c_state.rect.y - cb_orig.1;
                if let Some(style) = styles.get_style(&e.dom_id)
                    && let Some(&parent_dom) = node_map.get(&e.flow_parent)
                {
                    let parent = styles.get_style(&parent_dom);
                    let is_flex = matches!(parent.and_then(|p| p.display), Some(CssDisplay::Flex));
                    let is_grid = matches!(parent.and_then(|p| p.display), Some(CssDisplay::Grid));
                    if (is_flex || is_grid)
                        && let (Some(p_state), Ok(playout), Ok(clayout)) = (
                            resolve_abs_state_chain(
                                taffy_tree,
                                styles,
                                node_map,
                                icb_node,
                                e.flow_parent,
                                &mut memo,
                            ),
                            taffy_tree.layout(e.flow_parent),
                            taffy_tree.layout(tnid),
                        )
                    {
                        let prect = p_state.rect;
                        let crect = c_state.rect;
                        let (pb, pp) = (playout.border, playout.padding);
                        let ox = prect.x - cb_orig.0 + pb.left + pp.left;
                        let oy = prect.y - cb_orig.1 + pb.top + pp.top;
                        let cw =
                            (playout.size.width - pb.left - pb.right - pp.left - pp.right).max(0.0);
                        let ch = (playout.size.height - pb.top - pb.bottom - pp.top - pp.bottom)
                            .max(0.0);
                        let m = clayout.margin;
                        let x_auto = style.left.is_none() && style.right.is_none();
                        let y_auto = style.top.is_none() && style.bottom.is_none();
                        if is_grid {
                            if x_auto {
                                let mode = style
                                    .justify_self
                                    .or(parent.and_then(|p| p.justify_items))
                                    .unwrap_or(JustifyMode::FlexStart);
                                sx = ox
                                    + m.left
                                    + mode.static_offset(cw - m.left - m.right - crect.width);
                            }
                            if y_auto {
                                let mode = style
                                    .align_self
                                    .or(parent.and_then(|p| p.align_items))
                                    .unwrap_or(AlignMode::Stretch);
                                sy = oy
                                    + m.top
                                    + mode.static_offset(ch - m.top - m.bottom - crect.height);
                            }
                        } else {
                            let column = matches!(
                                parent.and_then(|p| p.flex_direction),
                                Some(CssFlexDirection::Column | CssFlexDirection::ColumnReverse)
                            );
                            if column
                                && x_auto
                                && let Some(mode) = style.align_self
                            {
                                sx = ox
                                    + m.left
                                    + mode.static_offset(cw - m.left - m.right - crect.width);
                            }
                            if !column
                                && y_auto
                                && let Some(mode) = style.align_self
                            {
                                sy = oy
                                    + m.top
                                    + mode.static_offset(ch - m.top - m.bottom - crect.height);
                            }
                        }
                    }
                }
                static_pos.insert(e.dom_id, (sx, sy));
            }
            PostSolveKind::Reparented {
                prev_block_inflow,
                x_auto,
                y_auto,
                margin_left,
                margin_top,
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
                let p_u = taffy_tree.unrounded_layout(e.flow_parent);
                let (cum_x, cum_y) =
                    cumulative_unrounded_origin(taffy_tree, icb_node, e.flow_parent);
                let loc_x = if x_auto {
                    let off_x = p_u.border.left + p_u.padding.left + margin_left;
                    taffy_round(cum_x + off_x) - taffy_round(cum_x)
                } else {
                    0.0
                };
                let loc_y = if y_auto {
                    let base_y = match prev_block_inflow {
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
                        None => p_u.border.top + p_u.padding.top,
                    };
                    let off_y = base_y + margin_top;
                    taffy_round(cum_y + off_y) - taffy_round(cum_y)
                } else {
                    0.0
                };
                let cb_orig = if e.cb_tnid == icb_node {
                    (0.0, 0.0)
                } else {
                    resolve_abs_state_chain(
                        taffy_tree, styles, node_map, icb_node, e.cb_tnid, &mut memo,
                    )
                    .map_or((0.0, 0.0), |st| (st.rect.x, st.rect.y))
                };
                static_pos.insert(
                    e.dom_id,
                    (
                        p_state.child_base.0 + loc_x - cb_orig.0,
                        p_state.child_base.1 + loc_y - cb_orig.1,
                    ),
                );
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
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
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
                    if tag == "noscript" && &*el.ns == HTML_NS {
                        continue;
                    }
                    if tag == "img"
                        || (tag == "input"
                            && node
                                .get_attribute("type")
                                .is_some_and(|t| t.trim().eq_ignore_ascii_case("image")))
                    {
                        out.push(id);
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
                    stack.push((cid, depth + 1));
                    c = view.get(cid).and_then(|cn| cn.prev_sibling);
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

/// Fast composed children fetch: returns an empty `Vec` with zero allocation
/// for childless non-shadow leaves, and collects plain light children in one
/// `DomReadView` borrow without touching `render_children` unless a `<slot>` or
/// `<noscript>` is present.
#[inline]
pub(crate) fn render_children_fast(tree: &DomTree, id: NodeId) -> Vec<NodeId> {
    let (raw, has_special) = {
        let view = tree.read_view();
        let container = view.shadow_root(id).unwrap_or(id);
        let Some(first) = view.get(container).and_then(|n| n.first_child) else {
            return Vec::new();
        };
        let mut raw = Vec::with_capacity(4);
        let mut has_special = false;
        let max_nodes = view.node_slot_count();
        let mut child = Some(first);
        while let Some(cid) = child {
            if raw.len() >= max_nodes {
                break;
            }
            if let Some(cn) = view.get(cid) {
                if let Some(el) = cn.as_element()
                    && &*el.ns == HTML_NS
                    && matches!(el.local.as_str(), "slot" | "noscript")
                {
                    has_special = true;
                }
                raw.push(cid);
                child = cn.next_sibling;
            } else {
                break;
            }
        }
        (raw, has_special)
    };
    if !has_special {
        return raw;
    }
    render_children(tree, id)
}
