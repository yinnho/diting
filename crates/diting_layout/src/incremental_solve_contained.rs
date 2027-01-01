//! Blink LayoutNG-style relayout-boundary isolated solve for definite-size
//! contained subtrees (e.g. Perf-Dashboard `.chart-pane-header`,
//! `.chart-pane-details`, fixed-size ShadowRoot hosts), plus paint-only
//! in-place text-leaf color synchronization.
//!
//! When every layout-dirty DOM node and removed node in a frame lies strictly
//! inside one or more clean definite-size container(s) `B` whose outer border
//! box cannot change, we rebuild ONLY `B`, swap it in place via
//! [`crate::flow_tree::FlowTree::replace_child_preserving_caches`], and solve
//! and round ONLY `B` via
//! [`crate::flow_tree::FlowTree::compute_contained_subtree_in_place_with_block_measure`].
//! Every ancestor and sibling Taffy cache stays warm, `last_size_changed` stays
//! `false`, and `SubtreeCollectCache` replays every clean sibling in O(1).

use std::rc::Rc;
use std::sync::Arc;

use diting_css::{ComputedStyle, ContainerType, Display as CssDisplay, Overflow, PositionMode};
use diting_dom::tree::{DomTree, NodeId};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::composed::render_children;
use crate::element_build::build_element_with_flags;
use crate::incremental_solve::PersistentLayoutSession;
use crate::incremental_solve_helpers::{
    ImgHydrateCtx, PreservedChildStyle, composed_parent_of, find_oof_cb_dom,
    has_definite_oof_insets, hydrate_subtree_imgs, is_descendant_of_single, is_flex_or_grid,
    is_opaque_replaced_leaf, local_floats_overlap_later_bfc, mark_taffy_ancestors,
    node_is_incremental_safe, prune_nested_splice_roots, purge_taffy_subtree_side_maps,
    splice_ancestry_isolated, taffy_ancestor_matches,
};
use crate::layout_solve::{SolvedGeometry, compute_baseline_shifts};
use crate::solve_fixup::{
    PostSolveStaticEntry, StaticHarvestPlan, apply_post_solve_static_positions,
    plan_static_positions,
};
use crate::style_tree::SharedStyleMap;
use crate::table::TableBuildMeta;
use crate::text::FontBook;
use crate::text_run::TextLeaf;
use crate::text_src;

type DeltaTextSrc = Rc<FxHashMap<diting_taffy::tree::NodeId, Arc<[(NodeId, i32, u32)]>>>;

#[inline]
fn css_color_rgba(style: Option<&Arc<ComputedStyle>>) -> [u8; 4] {
    style
        .and_then(|s| s.color)
        .map_or([0, 0, 0, 255], |c| [c.0, c.1, c.2, c.3])
}

/// Update baked `TextLeaf::Run.color` and `TextLeaf::Word.color` in-place for
/// every `paint_dirty_set` element during paint-only frames (Case 1 and
/// no-op Case 2), so visual-only `color` updates (whether from class toggles or
/// inline `el.style.color = ...`) stay paint-exact with zero layout re-solve.
pub(crate) fn refresh_paint_dirty_text_colors(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &mut SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    paint_dirty_set: &FxHashSet<NodeId>,
) {
    if paint_dirty_set.is_empty() {
        return;
    }
    let mut visited_leaves: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
    let mut candidate_leaves: Vec<(diting_taffy::tree::NodeId, Option<NodeId>)> = Vec::new();
    let mut pseudo_updates: Vec<(diting_taffy::tree::NodeId, [u8; 4])> = Vec::new();

    for &dom_id in paint_dirty_set {
        if let Some(&tnid) = dom_to_taffy.get(&dom_id) {
            let kids = solved.taffy_tree.children_slice(tnid);
            for &c in kids {
                if solved.run_wrappers.contains(&c) {
                    for &wc in solved.taffy_tree.children_slice(c) {
                        if visited_leaves.insert(wc) {
                            candidate_leaves.push((wc, Some(dom_id)));
                        }
                    }
                    continue;
                }
                match solved.taffy_tree.get_node_context(c) {
                    Some(TextLeaf::Run { .. } | TextLeaf::Word { .. }) => {
                        if visited_leaves.insert(c) {
                            candidate_leaves.push((c, Some(dom_id)));
                        }
                    }
                    Some(TextLeaf::Pseudo { before, .. }) => {
                        if let Some(pp) = styles.get(&dom_id).and_then(|s| s.pseudos.as_deref()) {
                            let ps = if *before {
                                pp.before.as_ref()
                            } else {
                                pp.after.as_ref()
                            };
                            if let Some(p) = ps {
                                let col = p.color.map_or([0, 0, 0, 255], |c| [c.0, c.1, c.2, c.3]);
                                for &pc in solved.taffy_tree.children_slice(c) {
                                    pseudo_updates.push((pc, col));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(flat_kids) = solved.flattened.get(&dom_id) {
            for &k in flat_kids {
                if visited_leaves.insert(k) {
                    candidate_leaves.push((k, Some(dom_id)));
                }
            }
        }
    }

    for (leaf_t, fallback_owner) in candidate_leaves {
        let src_owner = solved
            .text_src
            .get(&leaf_t)
            .and_then(|segs| segs.first())
            .and_then(|&(text_nid, _, _)| composed_parent_of(tree, text_nid));
        let Some(ctx) = solved.taffy_tree.get_node_context_mut(leaf_t) else {
            continue;
        };
        match ctx {
            TextLeaf::Run {
                clip_src, color, ..
            } => {
                let owner = clip_src
                    .and_then(|tn| composed_parent_of(tree, tn))
                    .or(src_owner)
                    .or(fallback_owner);
                if let Some(ow) = owner {
                    *color = css_color_rgba(styles.get(&ow));
                }
            }
            TextLeaf::Word { color, .. } => {
                if let Some(ow) = src_owner.or(fallback_owner) {
                    *color = css_color_rgba(styles.get(&ow));
                }
            }
            _ => {}
        }
    }
    for (leaf_t, col) in pseudo_updates {
        if let Some(TextLeaf::Run { color, .. }) = solved.taffy_tree.get_node_context_mut(leaf_t) {
            *color = col;
        }
    }
}

#[inline]
fn is_oof_pos(s: &ComputedStyle) -> bool {
    matches!(
        s.position,
        Some(PositionMode::Absolute | PositionMode::Fixed)
    )
}

#[inline]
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
fn is_table_or_button_tag(tree: &DomTree, id: NodeId) -> bool {
    tree.with_node(id, |n| {
        n.as_element().is_some_and(|e| {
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
    })
    .unwrap_or(false)
}

#[inline]
fn has_intrinsic_sizing_keyword(s: &ComputedStyle) -> bool {
    use diting_css::Length as L;
    [
        s.width,
        s.min_width,
        s.max_width,
        s.height,
        s.min_height,
        s.max_height,
    ]
    .into_iter()
    .any(|l| matches!(l, Some(L::MinContent | L::MaxContent | L::FitContent)))
}

#[allow(clippy::too_many_arguments)]
fn is_contained_boundary_candidate(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    style_dirty_layout_set: &FxHashSet<NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    b: NodeId,
    root_id: NodeId,
) -> bool {
    if b == root_id
        || style_dirty_layout_set.contains(&b)
        || solved.flattened.contains_key(&b)
        || is_opaque_replaced_leaf(tree, b)
        || is_table_or_button_tag(tree, b)
    {
        return false;
    }
    let Some(st) = styles.get(&b) else {
        return false;
    };
    if is_oof_pos(st)
        || st.float_side.is_some()
        || st.display_contents
        || st.pseudos.is_some()
        || st.container_type != ContainerType::Normal
        || st.width_expr.is_some()
        || st.min_width_expr.is_some()
        || st.max_width_expr.is_some()
        || has_intrinsic_sizing_keyword(st)
        || !matches!(
            st.display,
            None | Some(CssDisplay::Block | CssDisplay::Flex | CssDisplay::Grid)
        )
    {
        return false;
    }
    let Some(&b_tnid) = dom_to_taffy.get(&b) else {
        return false;
    };
    if solved.run_wrappers.contains(&b_tnid) {
        return false;
    }
    let Some(p_tnid) = solved.taffy_tree.parent(b_tnid) else {
        return false;
    };
    if p_tnid == icb_node || solved.run_wrappers.contains(&p_tnid) {
        return false;
    }
    let Some(p_dom) = composed_parent_of(tree, b) else {
        return false;
    };
    if dom_to_taffy.get(&p_dom) != Some(&p_tnid) {
        return false;
    }
    if !solved
        .taffy_tree
        .can_solve_contained_subtree_in_place(p_tnid, b_tnid)
    {
        return false;
    }
    splice_ancestry_isolated(tree, styles, solved, b, root_id)
}

#[allow(clippy::too_many_arguments)]
fn find_contained_boundary_for(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    style_dirty_layout_set: &FxHashSet<NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    dirty_dom: NodeId,
    root_id: NodeId,
) -> Option<NodeId> {
    if dirty_dom == root_id {
        return None;
    }
    // If `dirty_dom` itself is a definite-inset OOF box (e.g. tooltip or zoom
    // button shifting `left`/`top`), defer to `try_oof_simplified_layout`
    // Tier 1A/1B/2 rather than lifting to an enclosing container!
    if styles
        .get(&dirty_dom)
        .is_some_and(|s| is_oof_pos(s) && has_definite_oof_insets(s))
    {
        return None;
    }
    // Start at `dirty_dom` itself if its own layout style didn't change (e.g.
    // text/child mutation inside a definite-size container), otherwise climb to
    // its composed parent so the boundary's own outer style is strictly clean.
    let mut cur = if style_dirty_layout_set.contains(&dirty_dom) {
        composed_parent_of(tree, dirty_dom)?
    } else {
        dirty_dom
    };
    let cap = tree.node_slot_count().min(512);
    for _ in 0..cap {
        if cur == root_id {
            return None;
        }
        // Do not climb past a definite-inset OOF ancestor: `oof_simplified`
        // Tier 2 solves that OOF directly without rebuilding its enclosing CB.
        if styles
            .get(&cur)
            .is_some_and(|s| is_oof_pos(s) && has_definite_oof_insets(s))
        {
            return None;
        }
        if is_contained_boundary_candidate(
            tree,
            styles,
            solved,
            dom_to_taffy,
            style_dirty_layout_set,
            icb_node,
            cur,
            root_id,
        ) {
            return Some(cur);
        }
        cur = composed_parent_of(tree, cur)?;
    }
    None
}

/// Validate all strict descendants of contained boundary `b_dom` (allowing
/// `b_dom` itself to have `overflow: scroll | auto` since its own Taffy `Style`
/// including `used_scrollbar` reservation is preserved verbatim) and collect
/// all element DOM IDs in `b_dom`'s composed subtree into `out_doms`.
#[allow(clippy::too_many_arguments)]
fn validate_and_collect_contained_doms(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    old_b_tnid: diting_taffy::tree::NodeId,
    b_dom: NodeId,
    in_same_bfc: bool,
    root_id: NodeId,
    out_doms: &mut Vec<NodeId>,
) -> bool {
    let has_shadows = tree.subtree_has_shadow_roots(b_dom);
    let cap = tree.node_slot_count().saturating_add(16);
    out_doms.push(b_dom);
    let mut stack: Vec<NodeId> = if has_shadows {
        render_children(tree, b_dom).into_iter().rev().collect()
    } else {
        let view = tree.read_view();
        let mut kids = Vec::new();
        let mut c = view.get(b_dom).and_then(|n| n.last_child);
        while let Some(cid) = c {
            kids.push(cid);
            c = view.get(cid).and_then(|cn| cn.prev_sibling);
        }
        kids
    };
    let mut steps = 0usize;
    while let Some(nid) = stack.pop() {
        steps += 1;
        if steps > cap {
            return false;
        }
        if tree.with_node(nid, |n| n.is_element()).unwrap_or(false) {
            let st = styles.get(&nid);
            if st.is_some_and(|s| s.display == Some(CssDisplay::None))
                && !dom_to_taffy.contains_key(&nid)
                && !solved.flattened.contains_key(&nid)
            {
                continue;
            }
            if st.is_some_and(|s| {
                s.container_type != ContainerType::Normal || (in_same_bfc && s.float_side.is_some())
            }) {
                return false;
            }
            if let Some(&old_t) = dom_to_taffy.get(&nid)
                && !taffy_ancestor_matches(&solved.taffy_tree, Some(old_t), |a| a == old_b_tnid)
            {
                // Pre-existing reparented OOF sitting outside `old_b_tnid`: let
                // regular Case 2 handle external OOF slot swaps.
                return false;
            }
            if !node_is_incremental_safe(tree, styles, nid, root_id, Some(b_dom)) {
                return false;
            }
            out_doms.push(nid);
            if is_opaque_replaced_leaf(tree, nid) {
                continue;
            }
        }
        if has_shadows {
            stack.extend(render_children(tree, nid).into_iter().rev());
        } else {
            let view = tree.read_view();
            let mut c = view.get(nid).and_then(|n| n.last_child);
            while let Some(cid) = c {
                stack.push(cid);
                c = view.get(cid).and_then(|cn| cn.prev_sibling);
            }
        }
    }
    true
}

struct ContainedStage {
    old_tnid: diting_taffy::tree::NodeId,
    new_tnid: diting_taffy::tree::NodeId,
    parent_tnid: diting_taffy::tree::NodeId,
    child_idx: usize,
    old_ul: diting_taffy::prelude::Layout,
    old_margins: Option<(
        diting_taffy::CollapsibleMarginSet,
        diting_taffy::CollapsibleMarginSet,
        bool,
    )>,
    in_same_bfc: bool,
    subtree_doms: Vec<NodeId>,
    sub_node_map: FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    sub_flattened: FxHashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    sub_run_wrappers: FxHashSet<diting_taffy::tree::NodeId>,
    sub_has_any_table: bool,
    sub_collapsed_edges: FxHashMap<NodeId, [bool; 4]>,
    delta_src: DeltaTextSrc,
    post_static_entries: Vec<PostSolveStaticEntry>,
}

/// Attempt a Blink LayoutNG-style definite-size relayout-boundary solve when
/// ALL dirty/removed nodes lie strictly within clean definite-size container(s)
/// whose outer geometry is invariant.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_contained_subtree_layout(
    sess: &mut PersistentLayoutSession,
    tree: &DomTree,
    fonts: &FontBook,
    viewport: (f32, f32),
    img_ctx: ImgHydrateCtx<'_>,
    dirty_nodes: &[NodeId],
    style_dirty_layout_set: &FxHashSet<NodeId>,
    pending_removed: &[NodeId],
    svg_visual_roots: &[NodeId],
    icb_node: diting_taffy::tree::NodeId,
    root_id: NodeId,
) -> Option<bool> {
    if dirty_nodes.is_empty() {
        return None;
    }
    let styles = sess.style_tree.styles();
    let solved_ref = sess.solved.as_ref()?;

    let mut boundaries: Vec<NodeId> = Vec::with_capacity(4);
    for &d in dirty_nodes {
        let b = find_contained_boundary_for(
            tree,
            styles,
            solved_ref,
            &sess.dom_to_taffy,
            style_dirty_layout_set,
            icb_node,
            d,
            root_id,
        )?;
        if !boundaries.contains(&b) {
            boundaries.push(b);
            if boundaries.len() > 8 {
                return None;
            }
        }
    }
    if boundaries.is_empty() {
        return None;
    }
    prune_nested_splice_roots(tree, &mut boundaries, root_id);

    let mut old_b_tnids: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
    for &b in &boundaries {
        let &bt = sess.dom_to_taffy.get(&b)?;
        old_b_tnids.insert(bt);
    }

    // Every dirty and removed boxed/flattened node must lie strictly inside
    // `old_b_tnids` (no leaking reparented OOFs or outside removals).
    for &d in dirty_nodes {
        if let Some(&t) = sess.dom_to_taffy.get(&d)
            && !taffy_ancestor_matches(&solved_ref.taffy_tree, Some(t), |a| {
                old_b_tnids.contains(&a)
            })
        {
            return None;
        }
    }
    for &rm in pending_removed {
        if let Some(&t) = sess.dom_to_taffy.get(&rm)
            && !taffy_ancestor_matches(&solved_ref.taffy_tree, Some(t), |a| {
                old_b_tnids.contains(&a)
            })
        {
            return None;
        }
        if let Some(kids) = solved_ref.flattened.get(&rm)
            && !kids.iter().all(|&k| {
                taffy_ancestor_matches(&solved_ref.taffy_tree, Some(k), |a| {
                    old_b_tnids.contains(&a)
                })
            })
        {
            return None;
        }
    }

    // Element scrollbars strictly inside a boundary require cold re-detection;
    // scrollbars ON a boundary itself are preserved via `old_b_ts.border` and
    // checked post-solve by `verify_auto_ancestors_unchanged`.
    for &bar_dom in solved_ref.used_scrollbars.keys() {
        if bar_dom != root_id
            && boundaries
                .iter()
                .any(|&b| bar_dom != b && is_descendant_of_single(tree, bar_dom, b, root_id))
        {
            return None;
        }
    }

    let mut auto_scrollbar_ancs =
        crate::scrollbars::collect_auto_scrollbar_ancestors(tree, styles, &boundaries, root_id);
    if !crate::scrollbars::active_bars_suppressed() {
        for &b in &boundaries {
            if let Some(st) = styles.get(&b) {
                let (ox, oy) = st.resolved_overflow();
                if (ox == Overflow::Auto || oy == Overflow::Auto)
                    && !auto_scrollbar_ancs.contains(&b)
                {
                    auto_scrollbar_ancs.push(b);
                }
            }
        }
    }

    // Pre-validate every boundary and gather its metadata before mutating.
    struct BoundaryMeta {
        b_dom: NodeId,
        old_tnid: diting_taffy::tree::NodeId,
        parent_tnid: diting_taffy::tree::NodeId,
        child_idx: usize,
        old_ul: diting_taffy::prelude::Layout,
        old_margins: Option<(
            diting_taffy::CollapsibleMarginSet,
            diting_taffy::CollapsibleMarginSet,
            bool,
        )>,
        old_preserved: PreservedChildStyle,
        old_border: diting_taffy::geometry::Rect<diting_taffy::LengthPercentage>,
        old_display: diting_taffy::style::Display,
        old_flex_dir: diting_taffy::style::FlexDirection,
        old_flex_wrap: diting_taffy::style::FlexWrap,
        old_justify: diting_taffy::style::JustifyContent,
        old_align: diting_taffy::style::AlignItems,
        old_size: diting_taffy::geometry::Size<diting_taffy::style::Dimension>,
        old_min_size: diting_taffy::geometry::Size<diting_taffy::style::LengthPercentageAuto>,
        old_max_size: diting_taffy::geometry::Size<diting_taffy::style::LengthPercentageAuto>,
        in_same_bfc: bool,
        b_creates_fixed_cb: bool,
        subtree_doms: Vec<NodeId>,
    }

    let mut metas: Vec<BoundaryMeta> = Vec::with_capacity(boundaries.len());
    for &b_dom in &boundaries {
        let &old_tnid = sess.dom_to_taffy.get(&b_dom)?;
        let parent_tnid = solved_ref.taffy_tree.parent(old_tnid)?;
        let child_idx = solved_ref
            .taffy_tree
            .children_slice(parent_tnid)
            .iter()
            .position(|&c| c == old_tnid)?;
        let old_ts = solved_ref.taffy_tree.style(old_tnid).ok()?;
        let old_ul = *solved_ref.taffy_tree.unrounded_layout(old_tnid);
        let old_margins = solved_ref.taffy_tree.cached_final_margins(old_tnid);
        let b_st = styles.get(&b_dom)?;
        let p_is_flex_or_grid = solved_ref
            .node_map
            .get(&parent_tnid)
            .and_then(|pd| styles.get(pd))
            .is_some_and(|ps| is_flex_or_grid(ps));
        let in_same_bfc = !p_is_flex_or_grid && !establishes_bfc(b_st);
        let mut subtree_doms = Vec::new();
        if !validate_and_collect_contained_doms(
            tree,
            styles,
            solved_ref,
            &sess.dom_to_taffy,
            old_tnid,
            b_dom,
            in_same_bfc,
            root_id,
            &mut subtree_doms,
        ) {
            return None;
        }
        metas.push(BoundaryMeta {
            b_dom,
            old_tnid,
            parent_tnid,
            child_idx,
            old_ul,
            old_margins,
            old_preserved: PreservedChildStyle::capture(old_ts),
            old_border: old_ts.border,
            old_display: old_ts.display,
            old_flex_dir: old_ts.flex_direction,
            old_flex_wrap: old_ts.flex_wrap,
            old_justify: old_ts.justify_content,
            old_align: old_ts.align_items,
            old_size: old_ts.size,
            old_min_size: old_ts.min_size,
            old_max_size: old_ts.max_size,
            in_same_bfc,
            b_creates_fixed_cb: b_st.creates_fixed_containing_block(),
            subtree_doms,
        });
    }

    // Stage all newly built boundary subtrees while detached so any bailout
    // leaves the persistent `FlowTree` 100% untouched.
    let mut stages: Vec<ContainedStage> = Vec::with_capacity(metas.len());
    let mut stage_ok = true;
    {
        let solved_mut = sess.solved.as_mut()?;
        for m in metas {
            text_src::reset();
            let mut sub_node_map: FxHashMap<diting_taffy::tree::NodeId, NodeId> =
                FxHashMap::default();
            let mut sub_flattened: FxHashMap<NodeId, Vec<diting_taffy::tree::NodeId>> =
                FxHashMap::default();
            let mut sub_run_wrappers: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
            let mut sub_table_meta = TableBuildMeta::default();

            let sub_has_floats = m
                .subtree_doms
                .iter()
                .any(|d| styles.get(d).is_some_and(|s| s.float_side.is_some()));
            let sub_has_table = m.subtree_doms.iter().any(|&d| {
                styles
                    .get(&d)
                    .is_some_and(|s| s.display == Some(CssDisplay::Table))
                    || tree
                        .with_node(d, |n| {
                            n.as_element().is_some_and(|e| e.local.as_str() == "table")
                        })
                        .unwrap_or(false)
            });
            let clean_round_snap =
                sub_has_table.then(|| solved_mut.taffy_tree.snapshot_clean_round_flags());
            hydrate_subtree_imgs(tree, &m.subtree_doms, viewport.0, img_ctx, solved_mut);
            let build_res = build_element_with_flags(
                tree,
                m.b_dom,
                styles,
                &solved_mut.images,
                fonts,
                &mut solved_mut.taffy_tree,
                &mut sub_node_map,
                &mut sub_flattened,
                &mut sub_run_wrappers,
                &mut sub_table_meta,
                sub_has_floats,
            );
            if let Some((cn, cw)) = clean_round_snap {
                solved_mut.taffy_tree.restore_clean_round_flags(&cn, &cw);
            }
            let Some(new_tnid) = build_res else {
                stage_ok = false;
                break;
            };
            let delta_src = text_src::take();
            if !sub_table_meta.span_jobs.is_empty() {
                solved_mut.taffy_tree.recycle_detached_oof_subtree(new_tnid);
                stage_ok = false;
                break;
            }
            // Verify `b_dom`'s own layout mode didn't flip (e.g. inline-block
            // alignment promote) and preserve parent-applied style + exact
            // scrollbar-adjusted `border` and definite `size`.
            let mode_matches = solved_mut.taffy_tree.style(new_tnid).is_ok_and(|ns| {
                ns.display == m.old_display
                    && ns.flex_direction == m.old_flex_dir
                    && ns.flex_wrap == m.old_flex_wrap
                    && ns.justify_content == m.old_justify
                    && ns.align_items == m.old_align
            });
            if !mode_matches {
                solved_mut.taffy_tree.recycle_detached_oof_subtree(new_tnid);
                stage_ok = false;
                break;
            }
            let _ = solved_mut.taffy_tree.with_style_mut(new_tnid, |ns| {
                m.old_preserved.apply_to(ns);
                ns.border = m.old_border;
                ns.size = m.old_size;
                ns.min_size = m.old_min_size;
                ns.max_size = m.old_max_size;
            });

            // Reject if any inner OOF escapes `b_dom` to an outside CB.
            let mut has_inner_oof = false;
            let has_escaping_oof = sub_node_map.values().any(|&d| {
                d != m.b_dom
                    && styles.get(&d).is_some_and(|s| {
                        if !is_oof_pos(s) {
                            return false;
                        }
                        has_inner_oof = true;
                        if s.position == Some(PositionMode::Fixed) && !m.b_creates_fixed_cb {
                            return true;
                        }
                        find_oof_cb_dom(tree, styles, d, root_id).is_none_or(|cb| {
                            cb != m.b_dom && !is_descendant_of_single(tree, cb, m.b_dom, root_id)
                        })
                    })
            });
            if has_escaping_oof {
                solved_mut.taffy_tree.recycle_detached_oof_subtree(new_tnid);
                stage_ok = false;
                break;
            }

            // Plan static positions and reparent strictly-contained inner OOFs
            // while `new_tnid` is still detached (zero touch to `parent_tnid`!).
            let post_static_entries = if has_inner_oof {
                match plan_static_positions(
                    tree,
                    styles,
                    &solved_mut.taffy_tree,
                    &sub_node_map,
                    &sub_node_map,
                    None,
                    icb_node,
                ) {
                    StaticHarvestPlan::NoneNeeded => Vec::new(),
                    StaticHarvestPlan::PostSolve(entries)
                        if entries
                            .iter()
                            .all(|e| sub_node_map.contains_key(&e.cb_tnid)) =>
                    {
                        entries
                    }
                    _ => {
                        solved_mut.taffy_tree.recycle_detached_oof_subtree(new_tnid);
                        stage_ok = false;
                        break;
                    }
                }
            } else {
                Vec::new()
            };
            if has_inner_oof {
                let _ = crate::solve_fixup::reparent_out_of_flow_subset(
                    tree,
                    styles,
                    &mut solved_mut.taffy_tree,
                    &sub_node_map,
                    &sub_node_map,
                    None,
                    icb_node,
                    &[m.b_dom],
                );
            }

            stages.push(ContainedStage {
                old_tnid: m.old_tnid,
                new_tnid,
                parent_tnid: m.parent_tnid,
                child_idx: m.child_idx,
                old_ul: m.old_ul,
                old_margins: m.old_margins,
                in_same_bfc: m.in_same_bfc,
                subtree_doms: m.subtree_doms,
                sub_node_map,
                sub_flattened,
                sub_run_wrappers,
                sub_has_any_table: sub_table_meta.has_any_table,
                sub_collapsed_edges: sub_table_meta.collapsed_edges,
                delta_src,
                post_static_entries,
            });
        }
        if !stage_ok {
            for stg in stages {
                solved_mut
                    .taffy_tree
                    .recycle_detached_oof_subtree(stg.new_tnid);
            }
            return None;
        }
    }

    // Commit staged boundary swaps in place without disturbing ancestor caches.
    let solved_mut = sess.solved.as_mut()?;
    let mut dirty_taffy: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
    let mut local_node_map: FxHashMap<diting_taffy::tree::NodeId, NodeId> = FxHashMap::default();
    let mut stale_cands: Vec<NodeId> = Vec::new();
    let mut newly_flattened: Vec<NodeId> = Vec::new();
    let mut affected_wrappers: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
    let mut post_static_all: Vec<PostSolveStaticEntry> = Vec::new();
    struct ContainedSolveJob {
        parent_tnid: diting_taffy::tree::NodeId,
        new_tnid: diting_taffy::tree::NodeId,
        old_ul: diting_taffy::prelude::Layout,
        old_margins: Option<(
            diting_taffy::CollapsibleMarginSet,
            diting_taffy::CollapsibleMarginSet,
            bool,
        )>,
        in_same_bfc: bool,
    }

    let mut solve_jobs: Vec<ContainedSolveJob> = Vec::with_capacity(stages.len());

    for stg in stages {
        solved_mut
            .taffy_tree
            .replace_child_preserving_caches(
                stg.parent_tnid,
                stg.child_idx,
                stg.old_tnid,
                stg.new_tnid,
            )
            .ok()?;
        purge_taffy_subtree_side_maps(
            solved_mut,
            &mut sess.dom_to_taffy,
            &mut sess.collect_cache,
            &mut stale_cands,
            stg.old_tnid,
        );
        let (hf, hs, hc) = (
            !solved_mut.flattened.is_empty(),
            !solved_mut.static_pos.is_empty(),
            !solved_mut.collapsed_edges.is_empty(),
        );
        for dom_k in stg.subtree_doms {
            stale_cands.push(dom_k);
            if hf && let Some(k) = solved_mut.flattened.remove(&dom_k) {
                sess.collect_cache.unregister_flattened(dom_k, &k);
            }
            if hs {
                solved_mut.static_pos.remove(&dom_k);
            }
            if hc {
                solved_mut.collapsed_edges.remove(&dom_k);
            }
        }
        solved_mut.has_any_table |= stg.sub_has_any_table;
        solved_mut.collapsed_edges.extend(stg.sub_collapsed_edges);
        solved_mut
            .taffy_tree
            .recycle_detached_oof_subtree(stg.old_tnid);

        for (t, d) in stg.sub_node_map {
            solved_mut.node_map.insert(t, d);
            sess.dom_to_taffy.insert(d, t);
            local_node_map.insert(t, d);
        }
        for (dom, kids) in stg.sub_flattened {
            newly_flattened.push(dom);
            sess.collect_cache.register_flattened(dom, &kids);
            solved_mut.flattened.insert(dom, kids);
        }
        affected_wrappers.extend(stg.sub_run_wrappers.iter().copied());
        solved_mut.run_wrappers.extend(stg.sub_run_wrappers);
        if !stg.delta_src.is_empty() {
            let old_text_src = Rc::make_mut(&mut solved_mut.text_src);
            for (&t, segs) in stg.delta_src.iter() {
                old_text_src.insert(t, Arc::clone(segs));
            }
        }
        mark_taffy_ancestors(&solved_mut.taffy_tree, stg.new_tnid, &mut dirty_taffy);
        post_static_all.extend(stg.post_static_entries);
        solve_jobs.push(ContainedSolveJob {
            parent_tnid: stg.parent_tnid,
            new_tnid: stg.new_tnid,
            old_ul: stg.old_ul,
            old_margins: stg.old_margins,
            in_same_bfc: stg.in_same_bfc,
        });
    }
    for &rm in pending_removed {
        stale_cands.push(rm);
        if let Some(old_kids) = solved_mut.flattened.remove(&rm) {
            sess.collect_cache.unregister_flattened(rm, &old_kids);
        }
        solved_mut.static_pos.remove(&rm);
        solved_mut.collapsed_edges.remove(&rm);
    }

    // Solve each boundary strictly in place; fall back to `re_solve_taffy`
    // only if a containment invariant fails (e.g. unexpected margin collapse).
    crate::float_lines::reset();
    let mut all_in_place = true;
    for job in &solve_jobs {
        let ok = solved_mut
            .taffy_tree
            .compute_contained_subtree_in_place_with_block_measure(
                job.parent_tnid,
                job.new_tnid,
                job.old_ul,
                job.old_margins,
                job.in_same_bfc,
                |inputs, id, ctx, style, block| {
                    crate::float_lines::measure_node(fonts, inputs, id, ctx, style, block)
                },
            )
            .ok()?;
        if !ok {
            all_in_place = false;
            break;
        }
    }
    let mut any_size_changed = false;
    if !all_in_place {
        for job in &solve_jobs {
            let _ = solved_mut.taffy_tree.mark_dirty_node(job.parent_tnid);
            solved_mut
                .taffy_tree
                .invalidate_round_subtree(job.parent_tnid);
        }
        let available = diting_taffy::prelude::Size {
            width: diting_taffy::prelude::AvailableSpace::Definite(viewport.0),
            height: diting_taffy::prelude::AvailableSpace::MaxContent,
        };
        crate::float_lines::reset();
        crate::solve_fixup::re_solve_taffy(&mut solved_mut.taffy_tree, fonts, icb_node, available)
            .ok()?;
        any_size_changed = true;
    }
    let delta_fl = crate::float_lines::take_slots();
    if !delta_fl.is_empty() {
        let fl = Rc::make_mut(&mut solved_mut.float_lines);
        for (&t, slots) in delta_fl.iter() {
            fl.insert(t, slots.clone());
        }
    }
    if !post_static_all.is_empty() {
        apply_post_solve_static_positions(
            styles,
            &solved_mut.taffy_tree,
            &solved_mut.node_map,
            icb_node,
            &post_static_all,
            &mut solved_mut.static_pos,
        );
    }

    if local_floats_overlap_later_bfc(
        tree,
        styles,
        &solved_mut.taffy_tree,
        &local_node_map,
        &sess.dom_to_taffy,
        root_id,
    ) {
        return None;
    }
    if !crate::scrollbars::verify_auto_ancestors_unchanged(
        solved_mut,
        styles,
        &sess.dom_to_taffy,
        &auto_scrollbar_ancs,
    ) {
        return None;
    }

    // Recompute baseline shifts strictly for affected inline run wrappers inside `B`.
    if solved_mut.run_wrappers.is_empty() {
        solved_mut.baseline_shifts.clear();
    } else if !affected_wrappers.is_empty() {
        let nested_wrappers: Vec<diting_taffy::tree::NodeId> = affected_wrappers
            .iter()
            .flat_map(|&w| solved_mut.taffy_tree.children_slice(w).iter().copied())
            .filter(|c| solved_mut.run_wrappers.contains(c))
            .collect();
        affected_wrappers.extend(nested_wrappers);
        for &w in &affected_wrappers {
            for &c in solved_mut.taffy_tree.children_slice(w) {
                solved_mut.baseline_shifts.remove(&c);
            }
        }
        let delta_shifts = compute_baseline_shifts(
            tree,
            &solved_mut.node_map,
            styles,
            &solved_mut.taffy_tree,
            &affected_wrappers,
            fonts,
        );
        solved_mut.baseline_shifts.extend(delta_shifts);
    }

    let paint_dirty_set: FxHashSet<NodeId> = sess.pending_dirty_paint.iter().copied().collect();
    if !paint_dirty_set.is_empty() {
        refresh_paint_dirty_text_colors(
            tree,
            styles,
            solved_mut,
            &sess.dom_to_taffy,
            &paint_dirty_set,
        );
    }
    crate::incremental_solve::ext::mark_ext_paint_dirty_and_collect_override_doms(
        solved_mut,
        &sess.dom_to_taffy,
        &local_node_map,
        &paint_dirty_set,
        &newly_flattened,
        &mut dirty_taffy,
        &mut sess.last_override_dirty_doms,
    );
    sess.last_override_removed_doms
        .extend_from_slice(pending_removed);
    sess.last_override_removed_doms
        .extend_from_slice(&stale_cands);
    sess.last_size_changed = any_size_changed;
    sess.collect_into_output(
        tree,
        fonts,
        viewport.0,
        Some(&dirty_taffy),
        &paint_dirty_set,
        pending_removed,
        &newly_flattened,
        Some(&stale_cands),
        !any_size_changed,
    );
    for &svg_root in svg_visual_roots {
        if let Some(&r) = sess.output.rects.get(&svg_root)
            && (r.width > 0.0 || r.height > 0.0)
        {
            sess.output.dirty_visual_rects.push(r);
        }
    }
    #[cfg(test)]
    {
        sess.last_contained_boundary_used = all_in_place;
    }
    Some(true)
}

#[cfg(test)]
mod tests {
    use diting_css::{CssMediaType, parse_stylesheet_full};
    use diting_dom::tree::{DIRTY_LAYOUT_MASK, NodeData, ShadowRootMode};
    use diting_dom::tree_sink::parse_html;
    use diting_html5ever::{LocalName, QualName, ns};

    use crate::diting_fonts::font_book;
    use crate::image::PersistentImageCache;
    use crate::incremental_solve::PersistentLayoutSession;
    use crate::layout_collect::layout_collect_geometry;
    use crate::layout_solve::{ImageDecodeMode, layout_solve_rooted};
    use crate::text_run::TextLeaf;
    use crate::{ShadowStyleGroup, compute_styles_shadow_scoped, compute_styles_timed};

    #[allow(clippy::too_many_arguments)]
    fn assert_output_matches_cold(
        sess: &PersistentLayoutSession,
        tree: &diting_dom::tree::DomTree,
        outer_rules: &[diting_css::ParsedRule],
        shadow_groups: &[ShadowStyleGroup<'_>],
        kf: &diting_css::KeyframesMap,
        fonts: &crate::text::FontBook,
        vp: (f32, f32),
        label: &str,
    ) {
        let cold_styles = if shadow_groups.is_empty() {
            compute_styles_timed(tree, outer_rules, kf, None, &[], vp, None)
        } else {
            let mut combined: Vec<diting_css::ParsedRule> = outer_rules.to_vec();
            let mut ranges: Vec<(usize, usize, Vec<diting_dom::tree::NodeId>)> = Vec::new();
            for g in shadow_groups {
                let start = combined.len();
                combined.extend_from_slice(g.rules);
                let end = combined.len();
                ranges.push((start, end, g.roots.to_vec()));
            }
            compute_styles_shadow_scoped(tree, &combined, kf, None, &[], &ranges, None, vp)
        };
        let root = tree
            .children(tree.document())
            .into_iter()
            .find(|&c| tree.with_node(c, |n| n.is_element()).unwrap_or(false));
        let cold_solved =
            layout_solve_rooted(tree, &cold_styles, fonts, vp.0, vp.1, None, None, root);
        let (cold_rects, _cold_order, cold_local, _cold_ink) =
            layout_collect_geometry(tree, &cold_styles, fonts, &cold_solved, vp.0);

        assert_eq!(
            sess.output().rects.len(),
            cold_rects.len(),
            "[{label}] rects len mismatch"
        );
        for (nid, exp) in &cold_rects {
            let got = sess.output().rects.get(nid).copied().unwrap_or_else(|| {
                panic!("[{label}] missing rect for {nid:?}");
            });
            assert!(
                (got.x - exp.x).abs() < 0.01
                    && (got.y - exp.y).abs() < 0.01
                    && (got.width - exp.width).abs() < 0.01
                    && (got.height - exp.height).abs() < 0.01,
                "[{label}] rect mismatch on {nid:?}: got={got:?} exp={exp:?}"
            );
        }
        for (nid, (exp_r, exp_xf)) in &cold_local {
            let (got_r, got_xf) = sess
                .output()
                .local_geom
                .get(nid)
                .copied()
                .unwrap_or_else(|| {
                    panic!("[{label}] missing local_geom for {nid:?}");
                });
            assert!(
                (got_r.x - exp_r.x).abs() < 0.01
                    && (got_r.y - exp_r.y).abs() < 0.01
                    && (got_r.width - exp_r.width).abs() < 0.01
                    && (got_r.height - exp_r.height).abs() < 0.01,
                "[{label}] local_geom rect mismatch on {nid:?}: got={got_r:?} exp={exp_r:?}"
            );
            for i in 0..6 {
                assert!(
                    (got_xf[i] - exp_xf[i]).abs() < 0.01,
                    "[{label}] local_geom xf[{i}] mismatch on {nid:?}: got={got_xf:?} exp={exp_xf:?}"
                );
            }
        }
        assert_eq!(
            sess.solved_geometry().unwrap().used_scrollbars,
            cold_solved.used_scrollbars,
            "[{label}] used_scrollbars mismatch"
        );
    }

    #[test]
    fn wave25_s2a_transform_paint_only_zero_layout_and_gbcr_exact() {
        let fonts = font_book();
        let imgs = PersistentImageCache::new();
        let vp = (800.0, 600.0);
        let css = r#"
            html, body { margin: 0; padding: 0; }
            #chart { position: relative; width: 600px; height: 240px; }
            #label { position: absolute; left: 10px; top: 10px; width: 80px; height: 20px; }
            #fixed-host { width: 200px; height: 100px; margin-top: 20px; }
            #fixed-child { position: fixed; left: 5px; top: 5px; width: 30px; height: 30px; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let tree = parse_html(
            "<html><body>\
                <div id='chart'><span id='label'>42.1 ms</span></div>\
                <div id='fixed-host'><div id='fixed-child'></div></div>\
             </body></html>",
        );
        let label = tree.get_element_by_id("label").unwrap();
        let fixed_host = tree.get_element_by_id("fixed-host").unwrap();

        let mut sess = PersistentLayoutSession::new(None);
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(77));
        sess.sync_layout_incremental(&tree, &fonts, vp, &imgs, ImageDecodeMode::FullRgba);
        assert_output_matches_cold(&sess, &tree, &rules, &[], &kf, &fonts, vp, "cold");

        let cache_count_before = sess.live_taffy_cache_count();
        let label_tnid = sess.dom_to_taffy[&label];
        let old_box_layout = *sess
            .solved_geometry()
            .unwrap()
            .taffy_tree
            .layout(label_tnid)
            .unwrap();

        // 1. Paint-only `transform: translate(120px, -45px)` on childless `#label`
        //    (simulating `props_fast.rs` snapshot+restore around style attr write).
        let hops = tree.snapshot_paint_only_layout_dirty(label).unwrap();
        let _ = tree.set_attribute_fast(
            label,
            "style",
            "transform: translate(120px, -45px);",
            false,
            false,
        );
        tree.restore_paint_only_layout_dirty(label, hops);
        assert!(!tree.has_dirty_in_subtree(tree.document(), DIRTY_LAYOUT_MASK));

        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(77));
        assert!(
            sess.dirty_layout_nodes().is_empty(),
            "childless transform toggle must stay paint-only"
        );
        sess.sync_layout_incremental(&tree, &fonts, vp, &imgs, ImageDecodeMode::FullRgba);
        assert!(sess.last_used_incremental_solve());
        assert!(!sess.last_size_changed());
        assert_eq!(
            sess.live_taffy_cache_count(),
            cache_count_before,
            "Case 1 paint-only must perform ZERO Taffy layout solves"
        );
        // Untransformed offsetWidth/offsetHeight layout box is untouched, while
        // transformed `rects` (getBoundingClientRect) shifts by (+120, -45)!
        assert_eq!(
            *sess
                .solved_geometry()
                .unwrap()
                .taffy_tree
                .layout(label_tnid)
                .unwrap(),
            old_box_layout
        );
        assert_output_matches_cold(
            &sess,
            &tree,
            &rules,
            &[],
            &kf,
            &fonts,
            vp,
            "transform-paint-only",
        );
        let (_, xf) = sess.output().local_geom[&label];
        assert!((xf[4] - 120.0).abs() < 0.01 && (xf[5] - (-45.0)).abs() < 0.01);

        // 2. Paint-only `color` edit refreshes baked `TextLeaf::Run.color` in Case 1!
        let hops2 = tree.snapshot_paint_only_layout_dirty(label).unwrap();
        let _ = tree.set_attribute_fast(
            label,
            "style",
            "transform: translate(120px, -45px); color: #cc0022;",
            false,
            false,
        );
        tree.restore_paint_only_layout_dirty(label, hops2);
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(77));
        sess.sync_layout_incremental(&tree, &fonts, vp, &imgs, ImageDecodeMode::FullRgba);
        assert_eq!(sess.live_taffy_cache_count(), cache_count_before);
        let run_color = sess
            .solved_geometry()
            .unwrap()
            .taffy_tree
            .children_slice(label_tnid)
            .iter()
            .find_map(|&c| {
                match sess
                    .solved_geometry()
                    .unwrap()
                    .taffy_tree
                    .get_node_context(c)
                {
                    Some(TextLeaf::Run { color, .. }) => Some(*color),
                    _ => None,
                }
            });
        assert_eq!(run_color, Some([204, 0, 34, 255]));

        // 3. `transform: translate(10px, 20px)` on `#fixed-host` WITH a
        //    `position: fixed` child MUST promote to layout via `StyleTree`
        //    `creates_fixed_containing_block()` check and match cold bit-for-bit!
        let hops3 = tree.snapshot_paint_only_layout_dirty(fixed_host).unwrap();
        let _ = tree.set_attribute_fast(
            fixed_host,
            "style",
            "transform: translate(10px, 20px);",
            false,
            false,
        );
        tree.restore_paint_only_layout_dirty(fixed_host, hops3);
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(77));
        assert!(
            sess.dirty_layout_nodes().contains(&fixed_host),
            "transform toggle on element with descendants must promote to layout"
        );
        sess.sync_layout_incremental(&tree, &fonts, vp, &imgs, ImageDecodeMode::FullRgba);
        assert_output_matches_cold(
            &sess,
            &tree,
            &rules,
            &[],
            &kf,
            &fonts,
            vp,
            "transform-fixed-cb-promote",
        );
    }

    #[test]
    fn wave25_s2a_perf_dashboard_flushes_abc_contained_boundary_bit_exact() {
        let fonts = font_book();
        let imgs = PersistentImageCache::new();
        let vp = (1024.0, 768.0);

        let outer_css = r#"
            html, body { margin: 0; padding: 0; width: 100%; height: 100%; font-size: 16px; }
            .chart-pane-wrapper { width: 960px; margin: 8px; }
            chart-pane { display: block; width: 100%; }
        "#;
        let pane_css = r#"
            .chart-pane { padding: 0; height: 18rem; outline: none; }
            .chart-pane-header {
                position: relative; left: 0; top: 0; width: 100%;
                height: 2rem; line-height: 2rem; border-bottom: solid 1px #ccc;
            }
            .chart-pane-title { margin: 0 0.5rem; padding: 0 0 0 1.5rem; font-size: 1rem; }
            .chart-pane-actions {
                position: absolute; display: flex; flex-direction: row;
                justify-content: space-between; align-items: center;
                width: 100%; height: 2rem; top: 0; padding: 0;
            }
            .chart-pane-actions ul { display: block; padding: 0; margin: 0 0.5rem; list-style: none; }
            .chart-pane-actions .popover { position: absolute; top: 0; right: 0; border: solid 1px #ccc; }
            .chart-pane-body { position: relative; width: 100%; height: 16rem; }
            .chart-pane-main { position: relative; padding-right: 20rem; height: 100%; margin: 0; }
            #annotation-label { position: absolute; left: 0; top: 0; font-size: 0.8rem; }
            #zoom-button { position: absolute; left: 100px; top: 50px; width: 64px; height: 22px; }
            .chart-pane-sidebar {
                position: absolute; right: 0; top: 0; width: 20rem;
                border-left: solid 1px #ccc; height: 100%;
            }
            .chart-pane-overview { width: 100%; height: 5rem; border-bottom: solid 1px #ccc; }
            .chart-pane-details {
                position: relative; display: block;
                height: calc(100% - 5.5rem - 2px);
                overflow-y: scroll; padding-top: 0.5rem;
            }
        "#;
        let status_css = r#"
            #chart-pane-status { display: block; text-align: center; }
            #current-value, #comparison { display: block; margin: 0; padding: 0; font-size: 1rem; }
            #comparison.worse { color: #c33; }
            #comparison.better { color: #33c; }
            #build-revision {
                line-height: 1rem; font-size: 0.9rem; padding: 0; margin: 0.5rem 0 0 0;
                border-bottom: solid 1px #ccc; border-collapse: collapse; width: 100%;
            }
            #build-revision th, #build-revision td { border-top: solid 1px #ccc; padding: 0.2rem; }
        "#;
        let close_css = r#"
            a { display: inline-block; width: 1rem; height: 1rem; }
            svg { width: 100%; height: 100%; }
        "#;

        let (outer_rules, kf, _) =
            parse_stylesheet_full(outer_css, vp, CssMediaType::Screen, &Default::default());
        let (pane_rules, _, _) =
            parse_stylesheet_full(pane_css, vp, CssMediaType::Screen, &Default::default());
        let (status_rules, _, _) =
            parse_stylesheet_full(status_css, vp, CssMediaType::Screen, &Default::default());
        let (close_rules, _, _) =
            parse_stylesheet_full(close_css, vp, CssMediaType::Screen, &Default::default());

        for hide_bars in [true, false] {
            let mode_tag = if hide_bars {
                "overlay-sb"
            } else {
                "classic-sb"
            };
            crate::scrollbars::with_scrollbars_hidden(hide_bars, || {
                let tree = parse_html(
                    "<html><body>\
                        <div class='chart-pane-wrapper'><chart-pane id='cp'></chart-pane></div>\
                     </body></html>",
                );
                let cp = tree.get_element_by_id("cp").unwrap();
                let cp_sr = tree.attach_shadow_root(cp, ShadowRootMode::Open).unwrap();

                let el = |tag: &str, cls: Option<&str>, id: Option<&str>| {
                    let n = tree.new_plain_html_element(LocalName::from(tag), false);
                    if let Some(c) = cls {
                        tree.set_attribute_noted(n, "class", c);
                    }
                    if let Some(i) = id {
                        tree.set_attribute_noted(n, "id", i);
                    }
                    n
                };
                let txt = |s: &str| {
                    tree.new_node(NodeData::Text {
                        contents: s.to_string(),
                    })
                };

                let section = el("section", Some("chart-pane"), None);
                tree.append_child(cp_sr, section);

                // Header (Flush A boundary)
                let header = el("header", Some("chart-pane-header"), None);
                tree.append_child(section, header);
                let h2 = el("h2", Some("chart-pane-title"), None);
                let h2_txt = txt("macOS - Speedometer");
                tree.append_child(h2, h2_txt);
                tree.append_child(header, h2);

                let nav = el("nav", Some("chart-pane-actions"), None);
                tree.append_child(header, nav);
                let ul_close = el("ul", None, None);
                let li_close = el("li", None, None);
                let close_btn = el("close-button", None, Some("close"));
                let close_sr = tree
                    .attach_shadow_root(close_btn, ShadowRootMode::Open)
                    .unwrap();
                let close_a = el("a", None, None);
                let close_svg = tree.new_node(NodeData::Element {
                    name: QualName::new(None, ns!(svg), LocalName::from("svg")),
                    attrs: Vec::new(),
                    template_contents: None,
                    mathml_annotation_xml_integration_point: false,
                    live_value: None,
                    live_checked: None,
                    live_indeterminate: false,
                });
                tree.append_child(close_a, close_svg);
                tree.append_child(close_sr, close_a);
                tree.append_child(li_close, close_btn);
                tree.append_child(ul_close, li_close);
                tree.append_child(nav, ul_close);

                let ul_actions = el("ul", Some("chart-pane-action-buttons"), None);
                let li_a1 = el("li", None, None);
                tree.append_child(li_a1, txt("Analyze"));
                tree.append_child(ul_actions, li_a1);
                tree.append_child(nav, ul_actions);

                let popover = el("ul", Some("popover"), None);
                tree.set_attribute_noted(popover, "style", "display: none;");
                tree.append_child(nav, popover);

                // Body + Main (Flush C) + Sidebar + Details (Flush B boundary)
                let body_div = el("div", Some("chart-pane-body"), None);
                tree.append_child(section, body_div);
                let main_div = el("div", Some("chart-pane-main"), None);
                tree.append_child(body_div, main_div);
                let ann_label = el("span", None, Some("annotation-label"));
                tree.append_child(ann_label, txt("Task #1"));
                tree.append_child(main_div, ann_label);
                let zoom_btn = el("a", None, Some("zoom-button"));
                tree.append_child(zoom_btn, txt("Zoom"));
                tree.append_child(main_div, zoom_btn);

                let sidebar = el("div", Some("chart-pane-sidebar"), None);
                tree.append_child(body_div, sidebar);
                let overview = el("div", Some("chart-pane-overview"), None);
                tree.append_child(sidebar, overview);
                let details = el("div", Some("chart-pane-details"), None);
                tree.append_child(sidebar, details);

                // `<chart-pane-status-view>` has NO `:host { display: block }` -> flattened inline!
                let status_host = el("chart-pane-status-view", None, None);
                tree.append_child(details, status_host);
                let status_sr = tree
                    .attach_shadow_root(status_host, ShadowRootMode::Open)
                    .unwrap();
                let status_box = el("div", None, Some("chart-pane-status"));
                let cur_val = el("h3", None, Some("current-value"));
                let cur_val_txt = txt("42.1 ms");
                tree.append_child(cur_val, cur_val_txt);
                let comp = el("span", None, Some("comparison"));
                tree.set_attribute_noted(comp, "class", "better");
                let comp_txt = txt("1.2% better");
                tree.append_child(comp, comp_txt);
                tree.append_child(status_box, cur_val);
                tree.append_child(status_box, comp);
                tree.append_child(status_sr, status_box);

                let table = el("table", None, Some("build-revision"));
                let tr0 = el("tr", None, None);
                let th0 = el("th", None, None);
                tree.append_child(th0, txt("WebKit"));
                let td0 = el("td", None, None);
                tree.append_child(td0, txt("271001@main"));
                tree.append_child(tr0, th0);
                tree.append_child(tr0, td0);
                tree.append_child(table, tr0);
                tree.append_child(status_sr, table);

                let cp_roots = [cp_sr];
                let status_roots = [status_sr];
                let close_roots = [close_sr];
                let groups = [
                    ShadowStyleGroup {
                        css_key: 2001,
                        rules: &pane_rules,
                        roots: &cp_roots,
                    },
                    ShadowStyleGroup {
                        css_key: 2002,
                        rules: &status_rules,
                        roots: &status_roots,
                    },
                    ShadowStyleGroup {
                        css_key: 2003,
                        rules: &close_rules,
                        roots: &close_roots,
                    },
                ];

                let mut sess = PersistentLayoutSession::new(None);
                sess.sync_styles_shadow_scoped(
                    &tree,
                    &outer_rules,
                    &groups,
                    &kf,
                    None,
                    &[],
                    vp,
                    Some(91),
                );
                sess.sync_layout_incremental(&tree, &fonts, vp, &imgs, ImageDecodeMode::FullRgba);
                assert_output_matches_cold(
                    &sess,
                    &tree,
                    &outer_rules,
                    &groups,
                    &kf,
                    &fonts,
                    vp,
                    &format!("{mode_tag}-cold"),
                );
                {
                    let s = sess.solved_geometry().unwrap();
                    let mt = sess.dom_to_taffy[&main_div];
                    assert!(
                        s.taffy_tree
                            .can_solve_oof_parent_in_place(mt, s.icb_node.unwrap()),
                        "[{mode_tag}] main_div must be clean after COLD solve!"
                    );
                }

                // Flush A: mutate `h2` title text + replace action button `<li>` inside `.chart-pane-header`.
                tree.free_subtree(h2_txt);
                tree.append_child(h2, txt("macOS - Speedometer (point 12)"));
                tree.free_subtree(li_a1);
                let li_a2 = el("li", None, None);
                tree.append_child(li_a2, txt("Analyze Range"));
                tree.append_child(ul_actions, li_a2);

                sess.sync_styles_shadow_scoped(
                    &tree,
                    &outer_rules,
                    &groups,
                    &kf,
                    None,
                    &[],
                    vp,
                    Some(91),
                );
                sess.sync_layout_incremental(&tree, &fonts, vp, &imgs, ImageDecodeMode::FullRgba);
                assert!(
                    sess.last_used_incremental_solve(),
                    "[{mode_tag}] Flush A must stay incremental"
                );
                assert!(
                    sess.last_contained_boundary_used,
                    "[{mode_tag}] Flush A must solve inside .chart-pane-header contained boundary"
                );
                assert!(
                    !sess.last_size_changed(),
                    "[{mode_tag}] Flush A must keep last_size_changed == false"
                );
                assert_output_matches_cold(
                    &sess,
                    &tree,
                    &outer_rules,
                    &groups,
                    &kf,
                    &fonts,
                    vp,
                    &format!("{mode_tag}-flush-A"),
                );
                {
                    let s = sess.solved_geometry().unwrap();
                    let mt = sess.dom_to_taffy[&main_div];
                    assert!(
                        s.taffy_tree
                            .can_solve_oof_parent_in_place(mt, s.icb_node.unwrap()),
                        "[{mode_tag}] main_div must be clean after Flush A!"
                    );
                }

                // Flush B: mutate `#current-value`, `#comparison`, and replace `<table id="build-revision">` rows
                // (including `colspan="2"`) inside `.chart-pane-details` (`overflow-y: scroll`!).
                tree.free_subtree(cur_val_txt);
                tree.append_child(cur_val, txt("44.8 ms"));
                tree.set_attribute_noted(comp, "class", "worse");
                tree.free_subtree(comp_txt);
                tree.append_child(comp, txt("2.5% worse"));
                tree.free_subtree(tr0);
                for r in 0..3 {
                    let tr = el("tr", None, None);
                    if r == 2 {
                        let td = el("td", None, None);
                        tree.set_attribute_noted(td, "colspan", "2");
                        tree.append_child(td, txt("Build #9812"));
                        tree.append_child(tr, td);
                    } else {
                        let th = el("th", None, None);
                        tree.append_child(th, txt(if r == 0 { "WebKit" } else { "macOS" }));
                        let td = el("td", None, None);
                        tree.append_child(td, txt("271005@main"));
                        tree.append_child(tr, th);
                        tree.append_child(tr, td);
                    }
                    tree.append_child(table, tr);
                }

                sess.sync_styles_shadow_scoped(
                    &tree,
                    &outer_rules,
                    &groups,
                    &kf,
                    None,
                    &[],
                    vp,
                    Some(91),
                );
                sess.sync_layout_incremental(&tree, &fonts, vp, &imgs, ImageDecodeMode::FullRgba);
                assert!(
                    sess.last_used_incremental_solve(),
                    "[{mode_tag}] Flush B must stay incremental"
                );
                assert!(
                    sess.last_contained_boundary_used,
                    "[{mode_tag}] Flush B must solve inside .chart-pane-details contained boundary"
                );
                assert!(
                    !sess.last_size_changed(),
                    "[{mode_tag}] Flush B must keep last_size_changed == false"
                );
                assert_output_matches_cold(
                    &sess,
                    &tree,
                    &outer_rules,
                    &groups,
                    &kf,
                    &fonts,
                    vp,
                    &format!("{mode_tag}-flush-B"),
                );
                {
                    let s = sess.solved_geometry().unwrap();
                    let mt = sess.dom_to_taffy[&main_div];
                    assert!(
                        s.taffy_tree
                            .can_solve_oof_parent_in_place(mt, s.icb_node.unwrap()),
                        "[{mode_tag}] main_div must stay clean after Flush B!"
                    );
                }

                // Flush C1: `_annotationLabel.style.transform = translate(185px, 62px)` -> paint-only Case 1!
                let caches_before_c1 = sess.live_taffy_cache_count();
                let hops = tree.snapshot_paint_only_layout_dirty(ann_label).unwrap();
                let _ = tree.set_attribute_fast(
                    ann_label,
                    "style",
                    "transform: translate(185px, 62px);",
                    false,
                    false,
                );
                tree.restore_paint_only_layout_dirty(ann_label, hops);
                sess.sync_styles_shadow_scoped(
                    &tree,
                    &outer_rules,
                    &groups,
                    &kf,
                    None,
                    &[],
                    vp,
                    Some(91),
                );
                sess.sync_layout_incremental(&tree, &fonts, vp, &imgs, ImageDecodeMode::FullRgba);
                assert!(sess.last_used_incremental_solve());
                assert!(!sess.last_size_changed());
                assert_eq!(
                    sess.live_taffy_cache_count(),
                    caches_before_c1,
                    "[{mode_tag}] Flush C1 transform must hit Case 1 with zero Taffy solve"
                );
                assert_output_matches_cold(
                    &sess,
                    &tree,
                    &outer_rules,
                    &groups,
                    &kf,
                    &fonts,
                    vp,
                    &format!("{mode_tag}-flush-C1-transform"),
                );

                // Flush C2: `_zoomButton` left/top shift -> OOF SimplifiedLayout Tier 1A!
                let _ = tree.set_attribute_fast(
                    zoom_btn,
                    "style",
                    "left: 140px; top: 88px;",
                    false,
                    false,
                );
                sess.sync_styles_shadow_scoped(
                    &tree,
                    &outer_rules,
                    &groups,
                    &kf,
                    None,
                    &[],
                    vp,
                    Some(91),
                );
                sess.sync_layout_incremental(&tree, &fonts, vp, &imgs, ImageDecodeMode::FullRgba);
                assert!(sess.last_used_incremental_solve());
                assert_eq!(
                    sess.last_oof_simplified_tier, 1,
                    "[{mode_tag}] Flush C2 _zoomButton shift must route to OOF SimplifiedLayout Tier 1A"
                );
                assert!(!sess.last_size_changed());
                assert_output_matches_cold(
                    &sess,
                    &tree,
                    &outer_rules,
                    &groups,
                    &kf,
                    &fonts,
                    vp,
                    &format!("{mode_tag}-flush-C2-zoom-btn"),
                );
            });
        }
    }
}
