//! Post-solve passes of `layout_solve_rooted`.
//!
//! Static-position harvest, out-of-flow reparent, float continuation,
//! calc-width repair, box-size repair and wrap-host intrinsic repair.
//! `layout_solve_rooted` still calls them. This module names the geometry
//! and float helpers each pass reads.

use std::collections::HashMap;

use rustc_hash::FxHashMap;

use diting_css::{
    AlignMode, ComputedStyle, Display as CssDisplay, FlexDirection as CssFlexDirection,
    JustifyMode, Overflow, PositionMode, WhiteSpace,
};
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::prelude::{AvailableSpace, Dimension, LengthPercentageAuto, Size};

use crate::Rect;
use crate::abs_rects;
use crate::composed::render_children;
use crate::float_flow;
use crate::float_lines;
use crate::flow_tree::FlowTree as TaffyTree;
use crate::replaced::{bust_subtree_cache, taffy_depth};

pub(crate) trait StyleLookup {
    fn get_style(&self, id: &NodeId) -> Option<&ComputedStyle>;
    fn contains_style(&self, id: &NodeId) -> bool {
        self.get_style(id).is_some()
    }
    fn style_len(&self) -> usize;
    fn any_style(&self, f: impl FnMut(&ComputedStyle) -> bool) -> bool;
}
impl StyleLookup for HashMap<NodeId, ComputedStyle> {
    #[inline]
    fn get_style(&self, id: &NodeId) -> Option<&ComputedStyle> {
        self.get(id)
    }
    #[inline]
    fn contains_style(&self, id: &NodeId) -> bool {
        self.contains_key(id)
    }
    #[inline]
    fn style_len(&self) -> usize {
        self.len()
    }
    #[inline]
    fn any_style(&self, mut f: impl FnMut(&ComputedStyle) -> bool) -> bool {
        self.values().any(&mut f)
    }
}
impl StyleLookup for crate::style_tree::SharedStyleMap {
    #[inline]
    fn get_style(&self, id: &NodeId) -> Option<&ComputedStyle> {
        self.get(id).map(std::sync::Arc::as_ref)
    }
    #[inline]
    fn contains_style(&self, id: &NodeId) -> bool {
        self.contains_key(id)
    }
    #[inline]
    fn style_len(&self) -> usize {
        self.len()
    }
    #[inline]
    fn any_style(&self, mut f: impl FnMut(&ComputedStyle) -> bool) -> bool {
        self.values().any(|arc| f(arc.as_ref()))
    }
}
use crate::style_map::side_px;
use crate::text::{self, FontBook};
use crate::text_run::{TextLeaf, run_tokens};

/// A re-solve inside one of `layout_solve_rooted`'s passes failed; the
/// solve answers [`SolvedGeometry::aborted`].
pub(crate) struct SolveAborted;

#[derive(Clone, Copy)]
pub(crate) struct AbsNodeState {
    rect: Rect,
    child_base: (f32, f32),
    child_cb: (f32, f32),
}

#[inline]
fn translate_px_static(l: &diting_css::Length, basis: f32) -> f32 {
    match l {
        diting_css::Length::Px(v) => *v,
        diting_css::Length::Percent(p) => p / 100.0 * basis,
        diting_css::Length::Calc { percent, px } => percent / 100.0 * basis + *px,
        _ => 0.0,
    }
}

/// Resolve one Taffy node's absolute border-box rect by walking ONLY its
/// ancestor chain (`O(depth)`), memoized across calls.
pub(crate) fn resolve_abs_rect_chain<S: StyleLookup>(
    taffy_tree: &TaffyTree<TextLeaf>,
    styles: &S,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    target: diting_taffy::tree::NodeId,
    memo: &mut FxHashMap<diting_taffy::tree::NodeId, AbsNodeState>,
) -> Option<Rect> {
    if let Some(st) = memo.get(&target) {
        return Some(st.rect);
    }
    let mut chain: Vec<diting_taffy::tree::NodeId> = Vec::with_capacity(24);
    let mut cur = target;
    let mut base_state: Option<AbsNodeState> = None;
    for _ in 0..256 {
        if let Some(&st) = memo.get(&cur) {
            base_state = Some(st);
            break;
        }
        chain.push(cur);
        if cur == icb_node {
            break;
        }
        let Some(p) = taffy_tree.parent(cur) else {
            break;
        };
        cur = p;
    }
    let (mut offset, mut cb) =
        base_state.map_or(((0.0, 0.0), (0.0, 0.0)), |st| (st.child_base, st.child_cb));
    for &node in chain.iter().rev() {
        let layout = taffy_tree.layout(node).ok()?;
        let pos = taffy_tree
            .style(node)
            .map(|s| s.position)
            .unwrap_or_default();
        let origin = if pos == diting_taffy::style::Position::Absolute {
            cb
        } else {
            offset
        };
        let abs = (origin.0 + layout.location.x, origin.1 + layout.location.y);
        let rect = Rect {
            x: abs.0,
            y: abs.1,
            width: layout.size.width,
            height: layout.size.height,
        };
        let mut child_base = abs;
        if let Some(t) = node_map
            .get(&node)
            .and_then(|d| styles.get_style(d))
            .and_then(|s| s.effective_transform())
        {
            child_base.0 += translate_px_static(&t.tx, layout.size.width);
            child_base.1 += translate_px_static(&t.ty, layout.size.height);
        }
        let child_cb = if pos.is_positioned() { child_base } else { cb };
        memo.insert(
            node,
            AbsNodeState {
                rect,
                child_base,
                child_cb,
            },
        );
        offset = child_base;
        cb = child_cb;
    }
    memo.get(&target).map(|st| st.rect)
}

pub(crate) fn oof_parent_rel_rect<S: StyleLookup>(
    taffy_tree: &TaffyTree<TextLeaf>,
    styles: &S,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    p_tnid: diting_taffy::tree::NodeId,
    cb_tnid: diting_taffy::tree::NodeId,
    memo: &mut FxHashMap<diting_taffy::tree::NodeId, AbsNodeState>,
) -> Option<(f32, f32, f32, f32)> {
    let pr = resolve_abs_rect_chain(taffy_tree, styles, node_map, icb_node, p_tnid, memo)?;
    let (cx, cy) = if cb_tnid == icb_node {
        (0.0, 0.0)
    } else {
        let cr = resolve_abs_rect_chain(taffy_tree, styles, node_map, icb_node, cb_tnid, memo)?;
        (cr.x, cr.y)
    };
    Some((pr.x - cx, pr.y - cy, pr.width, pr.height))
}

fn find_oof_cb_tnid<S: StyleLookup>(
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

/// Harvest static positions for `candidates` (full `node_map` on cold solve, or
/// spliced subtree nodes on incremental solve) into `static_pos`. Returns `true`
/// when a pre-reparent Taffy layout pass ran.
#[allow(clippy::too_many_arguments)]
pub(crate) fn harvest_static_positions_into<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    candidates: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    dom_of_ext: Option<&FxHashMap<NodeId, diting_taffy::tree::NodeId>>,
    icb_node: diting_taffy::tree::NodeId,
    available: Size<AvailableSpace>,
    static_pos: &mut HashMap<NodeId, (f32, f32)>,
) -> bool {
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
        return false;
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
        return false;
    }
    let laid_out = taffy_tree
        .compute_layout_with_block_measure(icb_node, available, |inputs, id, ctx, style, block| {
            float_lines::measure_node(fonts, inputs, id, ctx, style, block)
        })
        .is_ok();
    if !laid_out {
        return true;
    }
    let mut dense_now: Option<FxHashMap<diting_taffy::tree::NodeId, Rect>> = None;
    let mut chain_memo: FxHashMap<diting_taffy::tree::NodeId, AbsNodeState> = FxHashMap::default();
    if needs_static.len().saturating_mul(16) >= node_map.len() {
        let mut now = FxHashMap::with_capacity_and_hasher(node_map.len(), Default::default());
        abs_rects::collect(
            taffy_tree,
            styles,
            node_map,
            icb_node,
            (0.0, 0.0),
            (0.0, 0.0),
            &mut now,
        );
        dense_now = Some(now);
    }
    let mut rect_of = |n: diting_taffy::tree::NodeId| -> Option<Rect> {
        if let Some(ref now) = dense_now {
            now.get(&n).copied()
        } else {
            resolve_abs_rect_chain(taffy_tree, styles, node_map, icb_node, n, &mut chain_memo)
        }
    };
    for &(tnid, dom_id, cb_tnid) in &needs_static {
        if let Some(r) = rect_of(tnid) {
            let cb_orig = if cb_tnid == icb_node {
                (0.0, 0.0)
            } else {
                rect_of(cb_tnid).map_or((0.0, 0.0), |cr| (cr.x, cr.y))
            };
            static_pos.insert(dom_id, (r.x - cb_orig.0, r.y - cb_orig.1));
        }
    }
    // #188-2 (blitz#977): self-alignment of out-of-flow boxes inside flex/grid parents.
    for &(tnid, dom_id, cb_tnid) in &needs_static {
        let (Some(style), Some(parent_dom), Some(entry)) = (
            styles.get_style(&dom_id),
            view.get(dom_id).and_then(|n| n.parent),
            static_pos.get_mut(&dom_id),
        ) else {
            continue;
        };
        let parent = styles.get_style(&parent_dom);
        let is_flex = matches!(parent.and_then(|p| p.display), Some(CssDisplay::Flex));
        let is_grid = matches!(parent.and_then(|p| p.display), Some(CssDisplay::Grid));
        if !is_flex && !is_grid {
            continue;
        }
        let Some(&parent_tnid) = dom_of.get(&parent_dom) else {
            continue;
        };
        let (Some(prect), Some(crect), Ok(playout), Ok(clayout)) = (
            rect_of(parent_tnid),
            rect_of(tnid),
            taffy_tree.layout(parent_tnid),
            taffy_tree.layout(tnid),
        ) else {
            continue;
        };
        let cb_orig = if cb_tnid == icb_node {
            (0.0, 0.0)
        } else {
            rect_of(cb_tnid).map_or((0.0, 0.0), |cr| (cr.x, cr.y))
        };
        let (pb, pp) = (playout.border, playout.padding);
        let ox = prect.x - cb_orig.0 + pb.left + pp.left;
        let oy = prect.y - cb_orig.1 + pb.top + pp.top;
        let cw = (playout.size.width - pb.left - pb.right - pp.left - pp.right).max(0.0);
        let ch = (playout.size.height - pb.top - pb.bottom - pp.top - pp.bottom).max(0.0);
        let m = clayout.margin;
        let x_auto = style.left.is_none() && style.right.is_none();
        let y_auto = style.top.is_none() && style.bottom.is_none();
        if is_grid {
            if x_auto {
                let mode = style
                    .justify_self
                    .or(parent.and_then(|p| p.justify_items))
                    .unwrap_or(JustifyMode::FlexStart);
                entry.0 = ox + m.left + mode.static_offset(cw - m.left - m.right - crect.width);
            }
            if y_auto {
                let mode = style
                    .align_self
                    .or(parent.and_then(|p| p.align_items))
                    .unwrap_or(AlignMode::Stretch);
                entry.1 = oy + m.top + mode.static_offset(ch - m.top - m.bottom - crect.height);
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
                entry.0 = ox + m.left + mode.static_offset(cw - m.left - m.right - crect.width);
            }
            if !column
                && y_auto
                && let Some(mode) = style.align_self
            {
                entry.1 = oy + m.top + mode.static_offset(ch - m.top - m.bottom - crect.height);
            }
        }
    }
    true
}

/// Reparent out-of-flow nodes within `candidates` (full `node_map` or spliced
/// subtrees) under their containing blocks in document pre-order.
#[allow(clippy::too_many_arguments)]
pub(crate) fn reparent_out_of_flow_subset<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    candidates: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    dom_of_ext: Option<&FxHashMap<NodeId, diting_taffy::tree::NodeId>>,
    icb_node: diting_taffy::tree::NodeId,
    roots: &[NodeId],
) {
    let has_oof = candidates.values().any(|dom_id| {
        styles.get_style(dom_id).is_some_and(|s| {
            matches!(
                s.position,
                Some(PositionMode::Absolute | PositionMode::Fixed)
            )
        })
    });
    if !has_oof {
        return;
    }
    let dom_of_owned;
    let dom_of = match dom_of_ext {
        Some(m) => m,
        None => {
            dom_of_owned = node_map.iter().map(|(k, v)| (*v, *k)).collect();
            &dom_of_owned
        }
    };
    let mut reparents: Vec<(diting_taffy::tree::NodeId, diting_taffy::tree::NodeId)> = {
        let view = tree.read_view();
        candidates
            .iter()
            .filter_map(|(taffy_nid, dom_id)| {
                let style = styles.get_style(dom_id)?;
                let fixed = style.position == Some(PositionMode::Fixed);
                if style.position != Some(PositionMode::Absolute) && !fixed {
                    return None;
                }
                let target = find_oof_cb_tnid(&view, styles, dom_of, icb_node, *dom_id, fixed);
                let current = taffy_tree.parent(*taffy_nid)?;
                (current != target).then_some((*taffy_nid, target))
            })
            .collect()
    };
    if reparents.is_empty() {
        return;
    }
    if reparents.len() > 1 {
        let mut rank: FxHashMap<NodeId, usize> = FxHashMap::default();
        const MAX_FIXUP_WALK_DEPTH: usize = 512;
        fn preorder_plain(
            view: &diting_dom::DomReadView<'_>,
            id: NodeId,
            rank: &mut FxHashMap<NodeId, usize>,
            ctr: &mut usize,
            depth: usize,
        ) {
            if depth >= MAX_FIXUP_WALK_DEPTH {
                return;
            }
            rank.insert(id, *ctr);
            *ctr += 1;
            let mut child = view.get(id).and_then(|n| n.first_child);
            while let Some(cid) = child {
                preorder_plain(view, cid, rank, ctr, depth + 1);
                child = view.get(cid).and_then(|n| n.next_sibling);
            }
        }
        fn preorder_composed(
            tree: &DomTree,
            id: NodeId,
            rank: &mut FxHashMap<NodeId, usize>,
            ctr: &mut usize,
            depth: usize,
        ) {
            if depth >= MAX_FIXUP_WALK_DEPTH {
                return;
            }
            rank.insert(id, *ctr);
            *ctr += 1;
            for child in render_children(tree, id) {
                preorder_composed(tree, child, rank, ctr, depth + 1);
            }
        }
        let mut ctr = 0usize;
        for &root_id in roots {
            if !tree.subtree_has_shadow_roots(root_id) {
                let view = tree.read_view();
                preorder_plain(&view, root_id, &mut rank, &mut ctr, 0);
            } else {
                preorder_composed(tree, root_id, &mut rank, &mut ctr, 0);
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
    for (node, target) in reparents {
        if let Some(old) = taffy_tree.parent(node) {
            let _ = taffy_tree.remove_child(old, node);
        }
        let _ = taffy_tree.add_child(target, node);
    }
}

/// Pre-filtered candidate lists collected in one pass over `node_map` after the
/// main Taffy solve so each post-solve fixup skips untouched subtrees in O(1).
pub(crate) struct FixupCandidates {
    pub(crate) floats: Vec<(diting_taffy::tree::NodeId, NodeId)>,
    pub(crate) calc_cands: Vec<(diting_taffy::tree::NodeId, NodeId)>,
    pub(crate) box_cands: Vec<(diting_taffy::tree::NodeId, NodeId)>,
    pub(crate) replaced_cands: Vec<(diting_taffy::tree::NodeId, NodeId)>,
}

#[inline]
fn has_calc_width(s: &ComputedStyle) -> bool {
    let is_pct = |l: Option<diting_css::Length>| matches!(l, Some(diting_css::Length::Percent(_)));
    matches!(s.width, Some(diting_css::Length::Calc { .. }))
        || matches!(s.min_width, Some(diting_css::Length::Calc { .. }))
        || matches!(s.max_width, Some(diting_css::Length::Calc { .. }))
        || ((is_pct(s.width) || is_pct(s.min_width) || is_pct(s.max_width))
            && !matches!(s.box_sizing, Some(diting_css::BoxSizing::BorderBox))
            && horiz_pb(s) > 0.0)
}

#[inline]
fn needs_box_repair(s: &ComputedStyle) -> bool {
    let pct = |l: Option<diting_css::Length>| {
        matches!(
            l,
            Some(diting_css::Length::Percent(_)) | Some(diting_css::Length::Calc { .. })
        )
    };
    let px = |l: Option<diting_css::Length>| matches!(l, Some(diting_css::Length::Px(_)));
    (pct(s.padding.top) || pct(s.padding.right) || pct(s.padding.bottom) || pct(s.padding.left))
        && !matches!(s.box_sizing, Some(diting_css::BoxSizing::BorderBox))
        && (px(s.width)
            || px(s.height)
            || px(s.min_width)
            || px(s.max_width)
            || px(s.min_height)
            || px(s.max_height))
}

pub(crate) fn scan_fixup_candidates<S: StyleLookup>(
    styles: &S,
    taffy_tree: &TaffyTree<TextLeaf>,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    pre_resolved: &rustc_hash::FxHashSet<diting_taffy::tree::NodeId>,
    repaired: &HashMap<diting_taffy::tree::NodeId, f32>,
) -> FixupCandidates {
    let mut out = FixupCandidates {
        floats: Vec::new(),
        calc_cands: Vec::new(),
        box_cands: Vec::new(),
        replaced_cands: Vec::new(),
    };
    for (&tnid, &dom_id) in node_map {
        let Some(st) = styles.get_style(&dom_id) else {
            continue;
        };
        if st.float_side.is_some() {
            out.floats.push((tnid, dom_id));
        }
        if !pre_resolved.contains(&tnid)
            && !repaired.contains_key(&tnid)
            && has_calc_width(st)
            && !taffy_tree
                .style(tnid)
                .is_ok_and(|ts| crate::style_map::is_native_calc_width_done(st, ts))
        {
            out.calc_cands.push((tnid, dom_id));
        }
        if needs_box_repair(st) {
            out.box_cands.push((tnid, dom_id));
        }
        if matches!(
            taffy_tree.get_node_context(tnid),
            Some(TextLeaf::Replaced { .. })
        ) && crate::replaced::replaced_needs_repair_candidate(st)
        {
            out.replaced_cands.push((tnid, dom_id));
        }
    }
    out
}

#[inline]
fn is_dodging_sibling(s: &ComputedStyle) -> bool {
    s.float_side.is_none()
        && !matches!(
            s.position,
            Some(PositionMode::Absolute | PositionMode::Fixed)
        )
        && (matches!(
            s.effective_overflow(),
            Overflow::Hidden | Overflow::Auto | Overflow::Scroll
        ) || matches!(
            s.display,
            Some(CssDisplay::Flex | CssDisplay::Grid | CssDisplay::Table | CssDisplay::InlineBlock)
        ))
}

/// Lazily compute plain parent-offset absolute rect for `target` in exact
/// parent-to-child addition order, memoized across lookups.
fn plain_abs_rect(
    taffy_tree: &TaffyTree<TextLeaf>,
    icb_node: diting_taffy::tree::NodeId,
    target: diting_taffy::tree::NodeId,
    memo: &mut FxHashMap<diting_taffy::tree::NodeId, Rect>,
) -> Option<Rect> {
    if let Some(&r) = memo.get(&target) {
        return Some(r);
    }
    let mut chain = Vec::with_capacity(24);
    let mut cur = target;
    let mut origin = (0.0f32, 0.0f32);
    for _ in 0..512 {
        if let Some(&r) = memo.get(&cur) {
            origin = (r.x, r.y);
            break;
        }
        chain.push(cur);
        if cur == icb_node {
            break;
        }
        let Some(p) = taffy_tree.parent(cur) else {
            break;
        };
        cur = p;
    }
    for &n in chain.iter().rev() {
        let l = taffy_tree.layout(n).ok()?;
        let abs = (origin.0 + l.location.x, origin.1 + l.location.y);
        memo.insert(
            n,
            Rect {
                x: abs.0,
                y: abs.1,
                width: l.size.width,
                height: l.size.height,
            },
        );
        origin = abs;
    }
    memo.get(&target).copied()
}

/// Float continuation of `layout_solve_rooted` (batch 8g): a float excludes
/// later in-flow BFC siblings beyond its direct siblings.
#[allow(clippy::too_many_arguments)]
pub(crate) fn continue_floats<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    floats: &[(diting_taffy::tree::NodeId, NodeId)],
    dom_of: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    available: Size<AvailableSpace>,
) -> Result<bool, SolveAborted> {
    if floats.is_empty() {
        return Ok(false);
    }
    let mut changed = false;
    {
        let view = tree.read_view();
        let mut rect_memo: FxHashMap<diting_taffy::tree::NodeId, Rect> = FxHashMap::default();
        let mut dodgers_by_parent: FxHashMap<
            NodeId,
            Vec<(u32, NodeId, diting_taffy::tree::NodeId)>,
        > = FxHashMap::default();
        let mut child_ord: FxHashMap<NodeId, u32> = FxHashMap::default();

        for &(fnode, float_dom) in floats {
            let side = styles
                .get_style(&float_dom)
                .and_then(|s| s.float_side)
                .unwrap_or(diting_css::FloatSide::Left);
            let Some(parent_dom) = view.get(float_dom).and_then(|n| n.parent) else {
                continue;
            };
            let float_taffy_parent = taffy_tree.parent(fnode);
            let mut fr_opt: Option<Rect> = None;
            let mut below = float_dom;
            let mut cur = parent_dom;
            loop {
                if styles.get_style(&cur).is_some_and(|s| {
                    matches!(s.display, Some(CssDisplay::Grid) | Some(CssDisplay::Flex))
                }) {
                    break;
                }
                if let Some(&cnid) = dom_of.get(&cur)
                    && taffy_tree.parent(cnid) == float_taffy_parent
                {
                    break;
                }
                let dodgers = dodgers_by_parent.entry(cur).or_insert_with(|| {
                    let mut list = Vec::new();
                    let mut idx = 0u32;
                    let mut c = view.get(cur).and_then(|n| n.first_child);
                    while let Some(cid) = c {
                        if let Some(&snid) = dom_of.get(&cid)
                            && styles.get_style(&cid).is_some_and(is_dodging_sibling)
                        {
                            list.push((idx, cid, snid));
                        }
                        idx = idx.saturating_add(1);
                        c = view.get(cid).and_then(|n| n.next_sibling);
                    }
                    if !list.is_empty() {
                        let mut ord = 0u32;
                        let mut c = view.get(cur).and_then(|n| n.first_child);
                        while let Some(cid) = c {
                            child_ord.insert(cid, ord);
                            ord = ord.saturating_add(1);
                            c = view.get(cid).and_then(|n| n.next_sibling);
                        }
                    }
                    list
                });
                if !dodgers.is_empty() {
                    let start = child_ord
                        .get(&below)
                        .map_or(0, |&b| dodgers.partition_point(|(idx, _, _)| *idx <= b));
                    if start < dodgers.len() {
                        let fr = match fr_opt {
                            Some(r) => r,
                            None => {
                                match plain_abs_rect(taffy_tree, icb_node, fnode, &mut rect_memo) {
                                    Some(r) => {
                                        fr_opt = Some(r);
                                        r
                                    }
                                    None => break,
                                }
                            }
                        };
                        for &(_, _, snid) in &dodgers[start..] {
                            let Some(sr) =
                                plain_abs_rect(taffy_tree, icb_node, snid, &mut rect_memo)
                            else {
                                continue;
                            };
                            if !(sr.y < fr.y + fr.height && sr.y + sr.height > fr.y)
                                || sr.width <= 0.0
                            {
                                continue;
                            }
                            let mut anc = taffy_tree.parent(snid);
                            let mut inside_zone_row = false;
                            while let Some(a) = anc {
                                if Some(a) == float_taffy_parent {
                                    inside_zone_row = true;
                                    break;
                                }
                                anc = taffy_tree.parent(a);
                            }
                            if inside_zone_row {
                                continue;
                            }
                            match side {
                                diting_css::FloatSide::Left => {
                                    let avail =
                                        (sr.width - (fr.x + fr.width - sr.x).max(0.0)).max(0.0);
                                    if avail < sr.width - 0.5
                                        && taffy_tree
                                            .with_style_mut(snid, |st| {
                                                st.max_size.width =
                                                    LengthPercentageAuto::length(avail);
                                            })
                                            .is_ok()
                                    {
                                        changed = true;
                                    }
                                }
                                diting_css::FloatSide::Right => {
                                    let avail =
                                        (sr.width - (sr.x + sr.width - fr.x).max(0.0)).max(0.0);
                                    if avail < sr.width - 0.5
                                        && taffy_tree
                                            .with_style_mut(snid, |st| {
                                                st.margin.left =
                                                    LengthPercentageAuto::length(fr.x - sr.x);
                                                st.max_size.width =
                                                    LengthPercentageAuto::length(avail);
                                            })
                                            .is_ok()
                                    {
                                        changed = true;
                                    }
                                }
                            }
                        }
                    }
                }
                if styles.get_style(&cur).is_some_and(|s| {
                    matches!(
                        s.effective_overflow(),
                        Overflow::Hidden | Overflow::Auto | Overflow::Scroll
                    ) || matches!(
                        s.display,
                        Some(CssDisplay::Table) | Some(CssDisplay::InlineBlock)
                    )
                }) {
                    break;
                }
                below = cur;
                let Some(grand) = view.get(cur).and_then(|n| n.parent) else {
                    break;
                };
                cur = grand;
            }
        }
    }
    if changed {
        re_solve_taffy(taffy_tree, fonts, icb_node, available)?;
    }
    Ok(changed)
}

pub(crate) fn re_solve_taffy(
    taffy_tree: &mut TaffyTree<TextLeaf>,
    fonts: &FontBook,
    icb_node: diting_taffy::tree::NodeId,
    available: Size<AvailableSpace>,
) -> Result<(), SolveAborted> {
    taffy_tree
        .compute_layout_with_block_measure(icb_node, available, |inputs, id, ctx, style, block| {
            float_lines::measure_node(fonts, inputs, id, ctx, style, block)
        })
        .map_err(|_| SolveAborted)
}

fn horiz_pb(s: &ComputedStyle) -> f32 {
    side_px(s.padding.left)
        + side_px(s.padding.right)
        + if s.border_style.is_some() {
            side_px(s.border_width.left) + side_px(s.border_width.right)
        } else {
            0.0
        }
}

fn parent_content_width(
    taffy_tree: &TaffyTree<TextLeaf>,
    tnid: diting_taffy::tree::NodeId,
    repaired: &HashMap<diting_taffy::tree::NodeId, f32>,
) -> Option<f32> {
    taffy_tree.parent(tnid).and_then(|p| {
        if let Some(w) = repaired.get(&p) {
            return Some(*w);
        }
        let l = taffy_tree.layout(p).ok()?;
        Some(l.size.width - l.padding.left - l.padding.right - l.border.left - l.border.right)
    })
}

/// Pre-resolve `calc()` / content-box `%` widths for nodes whose direct Taffy
/// parent is `icb_node` right after `reparent_out_of_flow` (before the main
/// `compute_layout` pass), because the ICB's content width is already exact.
/// Avoiding a post-solve width mutation eliminates an entire extra full-tree
/// Taffy re-solve when only ICB-parented out-of-flow boxes use `calc()` widths.
pub(crate) fn pre_resolve_icb_calc_widths<S: StyleLookup>(
    styles: &S,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    icb_content_w: f32,
) -> rustc_hash::FxHashSet<diting_taffy::tree::NodeId> {
    let mut pre_resolved: rustc_hash::FxHashSet<diting_taffy::tree::NodeId> =
        rustc_hash::FxHashSet::default();
    let icb_calc_kids: Vec<(diting_taffy::tree::NodeId, NodeId)> = taffy_tree
        .children_slice(icb_node)
        .iter()
        .filter_map(|&tnid| {
            let &dom_id = node_map.get(&tnid)?;
            let st = styles.get_style(&dom_id)?;
            has_calc_width(st).then_some((tnid, dom_id))
        })
        .collect();
    if icb_calc_kids.is_empty() {
        return pre_resolved;
    }
    let cbw = icb_content_w.max(0.0);
    for (tnid, dom_id) in icb_calc_kids {
        let Some(st) = styles.get_style(&dom_id) else {
            continue;
        };
        let pb = horiz_pb(st);
        let border_box = matches!(st.box_sizing, Some(diting_css::BoxSizing::BorderBox));
        let infl = if border_box { 0.0 } else { pb };
        let as_calc = |l: Option<diting_css::Length>| match l {
            Some(diting_css::Length::Calc { percent, px }) => Some((percent, px)),
            Some(diting_css::Length::Percent(p)) if infl > 0.0 => Some((p, 0.0)),
            _ => None,
        };
        let calc_px = |e: Option<&str>, percent: f32, px: f32| {
            e.and_then(|e| diting_css::eval_width_expr(e, cbw))
                .unwrap_or(cbw * percent / 100.0 + px)
                .max(0.0)
        };
        if taffy_tree
            .with_style_mut(tnid, |ts| {
                if let Some((percent, px)) = as_calc(st.width) {
                    let content = calc_px(st.width_expr.as_deref(), percent, px);
                    ts.size.width = Dimension::length(content + infl);
                }
                if let Some((percent, px)) = as_calc(st.min_width) {
                    let content = calc_px(st.min_width_expr.as_deref(), percent, px);
                    ts.min_size.width = LengthPercentageAuto::length(content + infl);
                }
                if let Some((percent, px)) = as_calc(st.max_width) {
                    let content = calc_px(st.max_width_expr.as_deref(), percent, px);
                    ts.max_size.width = LengthPercentageAuto::length(content + infl);
                }
            })
            .is_ok()
        {
            pre_resolved.insert(tnid);
        }
    }
    pre_resolved
}

/// calc() width repair of `layout_solve_rooted`: resolved shallow-first so a
/// calc width inside a calc-width parent cascades; merges into `repaired`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn repair_calc_widths<S: StyleLookup>(
    styles: &S,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    candidates: &[(diting_taffy::tree::NodeId, NodeId)],
    icb_node: diting_taffy::tree::NodeId,
    available: Size<AvailableSpace>,
    repaired: &mut HashMap<diting_taffy::tree::NodeId, f32>,
) -> Result<(), SolveAborted> {
    if candidates.is_empty() {
        return Ok(());
    }
    let mut fixups: Vec<(usize, diting_taffy::tree::NodeId, NodeId)> = candidates
        .iter()
        .map(|&(t, d)| (taffy_depth(taffy_tree, t, icb_node), t, d))
        .collect();
    fixups.sort_by_key(|(depth, _, _)| *depth);
    let mut float_fixups = false;
    let mut any_changed = false;
    for (_, tnid, dom_id) in fixups {
        let Some(st) = styles.get_style(&dom_id) else {
            continue;
        };
        float_fixups |= st.float_side.is_some();
        let Some(cbw) = parent_content_width(taffy_tree, tnid, repaired) else {
            continue;
        };
        let pb = horiz_pb(st);
        let border_box = matches!(st.box_sizing, Some(diting_css::BoxSizing::BorderBox));
        let infl = if border_box { 0.0 } else { pb };
        let Ok(ts_ref) = taffy_tree.style(tnid) else {
            continue;
        };
        let (orig_w, orig_min_w, orig_max_w) = (
            ts_ref.size.width,
            ts_ref.min_size.width,
            ts_ref.max_size.width,
        );
        let (mut new_w, mut new_min_w, mut new_max_w) = (orig_w, orig_min_w, orig_max_w);
        let as_calc = |l: Option<diting_css::Length>| match l {
            Some(diting_css::Length::Calc { percent, px }) => Some((percent, px)),
            Some(diting_css::Length::Percent(p)) if infl > 0.0 => Some((p, 0.0)),
            _ => None,
        };
        let calc_px = |e: Option<&str>, percent: f32, px: f32| {
            e.and_then(|e| diting_css::eval_width_expr(e, cbw))
                .unwrap_or(cbw * percent / 100.0 + px)
                .max(0.0)
        };
        if let Some((percent, px)) = as_calc(st.width) {
            let content = calc_px(st.width_expr.as_deref(), percent, px);
            new_w = Dimension::length(content + infl);
            repaired.insert(
                tnid,
                if border_box {
                    (content - pb).max(0.0)
                } else {
                    content
                },
            );
        }
        if let Some((percent, px)) = as_calc(st.min_width) {
            let content = calc_px(st.min_width_expr.as_deref(), percent, px);
            new_min_w = LengthPercentageAuto::length(content + infl);
        }
        if let Some((percent, px)) = as_calc(st.max_width) {
            let content = calc_px(st.max_width_expr.as_deref(), percent, px);
            new_max_w = LengthPercentageAuto::length(content + infl);
        }
        if new_w != orig_w || new_min_w != orig_min_w || new_max_w != orig_max_w {
            let _ = taffy_tree.with_style_mut(tnid, |ts| {
                ts.size.width = new_w;
                ts.min_size.width = new_min_w;
                ts.max_size.width = new_max_w;
            });
            any_changed = true;
        }
    }
    if any_changed {
        if float_fixups {
            bust_subtree_cache(icb_node, taffy_tree);
        }
        re_solve_taffy(taffy_tree, fonts, icb_node, available)?;
    }
    Ok(())
}

/// #245 repair pass of `layout_solve_rooted`: content-box px sizes and percent
/// padding resolved against the settled containing block width.
#[allow(clippy::too_many_arguments)]
pub(crate) fn repair_box_sizes<S: StyleLookup>(
    styles: &S,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    candidates: &[(diting_taffy::tree::NodeId, NodeId)],
    icb_node: diting_taffy::tree::NodeId,
    available: Size<AvailableSpace>,
    repaired: &mut HashMap<diting_taffy::tree::NodeId, f32>,
) -> Result<bool, SolveAborted> {
    if candidates.is_empty() {
        return Ok(false);
    }
    let side_used = |l: Option<diting_css::Length>, cbw: f32| -> f32 {
        match l {
            Some(diting_css::Length::Px(v)) => v,
            Some(diting_css::Length::Percent(p)) => cbw * p / 100.0,
            Some(diting_css::Length::Calc { percent, px }) => cbw * percent / 100.0 + px,
            _ => 0.0,
        }
    };
    let mut fixups: Vec<(usize, diting_taffy::tree::NodeId, NodeId)> = candidates
        .iter()
        .map(|&(t, d)| (taffy_depth(taffy_tree, t, icb_node), t, d))
        .collect();
    fixups.sort_by_key(|(depth, _, _)| *depth);
    let mut float_fixups = false;
    for (_, tnid, dom_id) in fixups {
        let Some(st) = styles.get_style(&dom_id) else {
            continue;
        };
        float_fixups |= st.float_side.is_some();
        let Some(cbw) = parent_content_width(taffy_tree, tnid, repaired) else {
            continue;
        };
        let (pt, pr, pb, pl) = (
            side_used(st.padding.top, cbw),
            side_used(st.padding.right, cbw),
            side_used(st.padding.bottom, cbw),
            side_used(st.padding.left, cbw),
        );
        let (bt, br, bb, bl) = if st.border_style.is_some() {
            (
                side_px(st.border_width.top),
                side_px(st.border_width.right),
                side_px(st.border_width.bottom),
                side_px(st.border_width.left),
            )
        } else {
            (0.0, 0.0, 0.0, 0.0)
        };
        if let Some(diting_css::Length::Px(w)) = st.width {
            repaired.insert(tnid, w);
        }
        let _ = taffy_tree.with_style_mut(tnid, |ts| {
            if let Some(diting_css::Length::Px(w)) = st.width {
                ts.size.width = Dimension::length(w + pl + pr + bl + br);
            }
            if let Some(diting_css::Length::Px(h)) = st.height {
                ts.size.height = Dimension::length(h + pt + pb + bt + bb);
            }
            if let Some(diting_css::Length::Px(w)) = st.min_width {
                ts.min_size.width = LengthPercentageAuto::length(w + pl + pr + bl + br);
            }
            if let Some(diting_css::Length::Px(w)) = st.max_width {
                ts.max_size.width = LengthPercentageAuto::length(w + pl + pr + bl + br);
            }
            if let Some(diting_css::Length::Px(h)) = st.min_height {
                ts.min_size.height = LengthPercentageAuto::length(h + pt + pb + bt + bb);
            }
            if let Some(diting_css::Length::Px(h)) = st.max_height {
                ts.max_size.height = LengthPercentageAuto::length(h + pt + pb + bt + bb);
            }
        });
    }
    if float_fixups {
        bust_subtree_cache(icb_node, taffy_tree);
    }
    re_solve_taffy(taffy_tree, fonts, icb_node, available)?;
    Ok(true)
}

/// #315 intrinsic repair of `layout_solve_rooted`: content-sized wrap hosts
/// get the float+text sums the solve settled.
#[allow(clippy::too_many_arguments)]
pub(crate) fn repair_wrap_host_intrinsics<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    floats: &[(diting_taffy::tree::NodeId, NodeId)],
    dom_of: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    has_shadows: bool,
    icb_node: diting_taffy::tree::NodeId,
    available: Size<AvailableSpace>,
) -> Result<bool, SolveAborted> {
    let wrap_all = float_flow::wrap_all();
    if !wrap_all && floats.is_empty() {
        return Ok(false);
    }
    let mut did_repair = false;
    {
        let content_sized = |s: &diting_css::ComputedStyle, dom_id: NodeId| {
            if s.width.is_some() {
                return false;
            }
            if s.float_side.is_some()
                || matches!(
                    s.position,
                    Some(diting_css::PositionMode::Absolute)
                        | Some(diting_css::PositionMode::Fixed)
                )
            {
                return true;
            }
            tree.with_node(dom_id, |n| n.parent)
                .flatten()
                .and_then(|p| styles.get_style(&p))
                .is_some_and(|ps| {
                    matches!(
                        ps.display.unwrap_or(diting_css::Display::Block),
                        diting_css::Display::Flex | diting_css::Display::Grid
                    )
                })
        };
        let mut fixups: Vec<(usize, diting_taffy::tree::NodeId, NodeId)> = if !wrap_all
            && !has_shadows
        {
            let mut seen_hosts: rustc_hash::FxHashSet<NodeId> = rustc_hash::FxHashSet::default();
            let mut out = Vec::new();
            let view = tree.read_view();
            for &(_, fdom) in floats {
                let Some(host_dom) = view.get(fdom).and_then(|n| n.parent) else {
                    continue;
                };
                if !seen_hosts.insert(host_dom) {
                    continue;
                }
                let (Some(&tnid), Some(st)) = (dom_of.get(&host_dom), styles.get_style(&host_dom))
                else {
                    continue;
                };
                if content_sized(st, host_dom)
                    && float_flow::eligible(
                        tree,
                        styles,
                        host_dom,
                        st,
                        &render_children(tree, host_dom),
                    )
                {
                    out.push((taffy_depth(taffy_tree, tnid, icb_node), tnid, host_dom));
                }
            }
            out
        } else {
            node_map
                .iter()
                .filter(|(_, d)| {
                    let Some(st) = styles.get_style(d) else {
                        return false;
                    };
                    content_sized(st, **d)
                        && float_flow::eligible(tree, styles, **d, st, &render_children(tree, **d))
                })
                .map(|(t, d)| (taffy_depth(taffy_tree, *t, icb_node), *t, *d))
                .collect()
        };
        if !fixups.is_empty() {
            fixups.sort_by_key(|(depth, _, _)| *depth);
            let mut float_fixups = false;
            let mut sized: HashMap<diting_taffy::tree::NodeId, f32> = HashMap::new();
            let dom_of_tnid = |t: diting_taffy::tree::NodeId| node_map.get(&t).copied();
            for (_, tnid, dom_id) in fixups {
                let Some(st) = styles.get_style(&dom_id) else {
                    continue;
                };
                float_fixups |= st.float_side.is_some();
                let Some(avail) = taffy_tree.parent(tnid).and_then(|p| {
                    let l = taffy_tree.layout(p).ok()?;
                    Some(
                        l.size.width
                            - l.padding.left
                            - l.padding.right
                            - l.border.left
                            - l.border.right,
                    )
                }) else {
                    continue;
                };
                let mut floats_sum = 0.0f32;
                let mut widest_float = 0.0f32;
                let mut text_max = 0.0f32;
                let mut longest_word = 0.0f32;
                // Walk host children (and anonymous run wrappers): floats and
                // shaped runs sum as before; an inline-block/flex/grid box
                // contributes its preferred width (definite px, else the
                // max-content of runs under it + padding/border) — Chrome
                // places those BFCs beside the float on the preferred line
                // (#315). A plain block contributes nothing.
                #[allow(clippy::too_many_arguments)] // shape mirrors run_tokens'
                fn run_pref(
                    text: &str,
                    font_size: f32,
                    bold: bool,
                    fonts: &FontBook,
                    mono: bool,
                    word_spacing: f32,
                    ws: WhiteSpace,
                    tokens: &std::cell::RefCell<Option<std::sync::Arc<[text::Token]>>>,
                    small_caps: bool,
                    han: Option<text::HanSlot>,
                ) -> (f32, f32) {
                    let shaped = run_tokens(
                        text,
                        font_size,
                        bold,
                        fonts,
                        mono,
                        word_spacing,
                        ws,
                        tokens,
                        small_caps,
                        han,
                    );
                    let (mut line, mut widest_line) = (0.0f32, 0.0f32);
                    for tok in shaped.iter() {
                        if tok.is_break {
                            widest_line = widest_line.max(line);
                            line = 0.0;
                        } else {
                            line += tok.width;
                        }
                    }
                    let longest = shaped
                        .iter()
                        .filter(|tok| !tok.is_space && !tok.is_break)
                        .map(|tok| tok.width)
                        .fold(0.0, f32::max);
                    (widest_line.max(line), longest)
                }
                const MAX_FIXUP_WALK_DEPTH: usize = 512;
                fn runs_under(
                    taffy_tree: &TaffyTree<TextLeaf>,
                    node: diting_taffy::tree::NodeId,
                    fonts: &FontBook,
                    depth: usize,
                ) -> (f32, f32) {
                    if depth >= MAX_FIXUP_WALK_DEPTH {
                        return (0.0, 0.0);
                    }
                    if let Some(TextLeaf::Run {
                        text,
                        font_size,
                        bold,
                        mono,
                        word_spacing,
                        ws,
                        tokens,
                        small_caps,
                        han,
                        ..
                    }) = taffy_tree.get_node_context(node)
                    {
                        return run_pref(
                            text,
                            *font_size,
                            *bold,
                            fonts,
                            *mono,
                            *word_spacing,
                            *ws,
                            tokens,
                            *small_caps,
                            *han,
                        );
                    }
                    let (mut max_c, mut min_c) = (0.0f32, 0.0f32);
                    for &c in taffy_tree.children_slice(node) {
                        let (a, b) = runs_under(taffy_tree, c, fonts, depth + 1);
                        max_c += a;
                        min_c = min_c.max(b);
                    }
                    (max_c, min_c)
                }
                #[allow(clippy::too_many_arguments)] // one &mut per tracked min/max
                fn contribute<S: StyleLookup>(
                    taffy_tree: &TaffyTree<TextLeaf>,
                    node: diting_taffy::tree::NodeId,
                    fonts: &FontBook,
                    styles: &S,
                    dom_of: &dyn Fn(diting_taffy::tree::NodeId) -> Option<NodeId>,
                    sized: &HashMap<diting_taffy::tree::NodeId, f32>,
                    floats_sum: &mut f32,
                    widest_float: &mut f32,
                    text_max: &mut f32,
                    longest_word: &mut f32,
                    depth: usize,
                ) {
                    if depth >= MAX_FIXUP_WALK_DEPTH {
                        return;
                    }
                    let is_float = taffy_tree
                        .style(node)
                        .ok()
                        .is_some_and(|s| s.float != diting_taffy::Float::None);
                    if let Some(TextLeaf::Run {
                        text,
                        font_size,
                        bold,
                        mono,
                        word_spacing,
                        ws,
                        tokens,
                        small_caps,
                        han,
                        ..
                    }) = taffy_tree.get_node_context(node)
                    {
                        let (mx, lw) = run_pref(
                            text,
                            *font_size,
                            *bold,
                            fonts,
                            *mono,
                            *word_spacing,
                            *ws,
                            tokens,
                            *small_caps,
                            *han,
                        );
                        *text_max += mx;
                        *longest_word = longest_word.max(lw);
                        return;
                    }
                    if is_float {
                        let outer = sized.get(&node).copied().unwrap_or_else(|| {
                            taffy_tree
                                .layout(node)
                                .ok()
                                .map(|l| l.size.width)
                                .unwrap_or(0.0)
                        }) + dom_of(node)
                            .and_then(|d| styles.get_style(&d))
                            .map(|s| side_px(s.margin.left) + side_px(s.margin.right))
                            .unwrap_or(0.0);
                        *floats_sum += outer;
                        *widest_float = widest_float.max(outer);
                        return;
                    }
                    if let Some(dom) = dom_of(node)
                        && let Some(st) = styles.get_style(&dom)
                    {
                        let display = st.display.unwrap_or(CssDisplay::Block);
                        if matches!(
                            display,
                            CssDisplay::InlineBlock | CssDisplay::Flex | CssDisplay::Grid
                        ) {
                            let margins = side_px(st.margin.left) + side_px(st.margin.right);
                            let pb = side_px(st.padding.left)
                                + side_px(st.padding.right)
                                + if st.border_style.is_some() {
                                    side_px(st.border_width.left) + side_px(st.border_width.right)
                                } else {
                                    0.0
                                };
                            let border_box =
                                matches!(st.box_sizing, Some(diting_css::BoxSizing::BorderBox));
                            let (pref, min_w) = match st.width {
                                Some(diting_css::Length::Px(w)) => {
                                    let border = if border_box { w } else { w + pb };
                                    (border, border)
                                }
                                _ => {
                                    let (mx, lw) = runs_under(taffy_tree, node, fonts, depth + 1);
                                    (mx + pb, lw + pb)
                                }
                            };
                            *text_max += pref + margins;
                            *longest_word = longest_word.max(min_w + margins);
                            return;
                        }
                        if matches!(display, CssDisplay::Block) {
                            // Plain block: Chrome's shrink-to-fit ignores
                            // it (auto width fills the host → circular).
                            return;
                        }
                    }
                    for &c in taffy_tree.children_slice(node) {
                        contribute(
                            taffy_tree,
                            c,
                            fonts,
                            styles,
                            dom_of,
                            sized,
                            floats_sum,
                            widest_float,
                            text_max,
                            longest_word,
                            depth + 1,
                        );
                    }
                }
                for &c in taffy_tree.children_slice(tnid) {
                    contribute(
                        taffy_tree,
                        c,
                        fonts,
                        styles,
                        &dom_of_tnid,
                        &sized,
                        &mut floats_sum,
                        &mut widest_float,
                        &mut text_max,
                        &mut longest_word,
                        0,
                    );
                }
                let min_c = longest_word.max(widest_float);
                // Ceil the preferred sum: an atomic ib/flex/grid beside the
                // float is unbreakable, and a band that matches max-content
                // only to the fraction drops it (§9.5 / nowrap face). Chrome
                // fits on the exact sum; we land a sub-pixel short. Existing
                // figure-idiom pins allow ±1px.
                let max_c = (floats_sum + text_max).ceil();
                let content = min_c.max(avail).min(max_c);
                let pb = horiz_pb(st);
                let border_box = matches!(st.box_sizing, Some(diting_css::BoxSizing::BorderBox));
                let infl = if border_box { 0.0 } else { pb };
                sized.insert(tnid, content + infl);
                let _ = taffy_tree.with_style_mut(tnid, |ts| {
                    ts.size.width = Dimension::length(content + infl);
                });
            }
            if float_fixups {
                bust_subtree_cache(icb_node, taffy_tree);
            }
            re_solve_taffy(taffy_tree, fonts, icb_node, available)?;
            did_repair = true;
        }
    }
    Ok(did_repair)
}
