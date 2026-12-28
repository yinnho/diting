//! Persistent `FlowTree` / `TaffyTree` incremental layout session
//! (`PersistentLayoutSession`) and output (`IncrementalLayoutOutput`).
//!
//! Keeps `StyleTree` (`Arc<ComputedStyle>`) and `SolvedGeometry` (with
//! `FlowTree::caches` alive!) across frames so:
//! - Case 0 (clean): O(1) instant return.
//! - Case 1 (paint-only): skips Taffy layout completely, runs incremental
//!   geometry collect over `SharedStyleMap`, and emits `dirty_visual_rects`.
//! - Case 2 (localized layout edit / dropdown `display: none <-> block` /
//!   child add-remove / in-place text edit): splices or patches only the
//!   dirty subtree inside the persistent `FlowTree`, invalidates caches ONLY
//!   along `dirty -> icb_node` (`mark_dirty_node`), skips
//!   `harvest_static_positions` whenever unaffected, re-runs Taffy with warm
//!   caches, and collects geometry incrementally.
//! - Case 3 (cold / viewport resize / floats / tables / calc repair / >25%
//!   dirty): falls back cleanly to `solve_pass` while keeping `FlowTree::caches`
//!   alive for subsequent incremental frames.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use diting_css::{ComputedStyle, Overflow};
use diting_dom::tree::{DIRTY_LAYOUT_MASK, DomTree, NodeId};
use diting_taffy::prelude::{AvailableSpace, Size};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::Rect;
use crate::element_build::build_element;
use crate::float_lines;
use crate::image::PersistentImageCache;
use crate::incremental_solve_helpers::{
    OofToggleOp, choose_splice_root, collect_composed_subtree_elements,
    collect_dom_layout_dirty_nodes, collect_taffy_subtree, composed_parent_of,
    detect_oof_child_toggles, enclosing_live_svg_ancestor, find_oof_cb_dom,
    find_strict_ancestor_in, is_descendant_of_single, is_valid_splice_root,
    local_floats_overlap_later_bfc, mark_taffy_ancestors, node_is_incremental_safe,
    prune_nested_splice_roots, splice_ancestry_isolated, taffy_ancestor_matches,
    validate_and_collect_splice_doms,
};
use crate::layout_collect::{SubtreeCollectCache, layout_collect_geometry_incremental_shared};
use crate::layout_solve::{
    ImageDecodeMode, SolvedGeometry, compute_baseline_shifts, layout_solve_rooted_core,
};
use crate::solve_fixup::{
    harvest_static_positions_into, oof_parent_rel_rect, reparent_out_of_flow_subset,
};
use crate::style_map::side_px;
use crate::style_tree::{SharedStyleMap, StyleTree};
use crate::table::TableBuildMeta;
use crate::text::FontBook;
use crate::text_run::TextLeaf;
use crate::text_src;

/// Geometry and dirty-region output produced by [`PersistentLayoutSession`].
///
/// Mirrors Blueprint §4.5 Contract A↔D so both `diting_js` (DOM geometry /
/// hit-testing) and Baize `ui_compositor` (damage-rect repaint) consume one
/// zero-copy surface.
#[derive(Clone, Debug, Default)]
pub struct IncrementalLayoutOutput {
    pub rects: FxHashMap<NodeId, Rect>,
    pub paint_order: Vec<NodeId>,
    pub local_geom: FxHashMap<NodeId, (Rect, [f32; 6])>,
    pub dirty_visual_rects: Vec<Rect>,
    pub text_ink_extent: (f32, f32),
}

/// Persistent style + layout session retaining `StyleTree` (`Arc<ComputedStyle>`)
/// and a warm-cache `SolvedGeometry` (`FlowTree`) across frames.
pub struct PersistentLayoutSession {
    within_root: Option<NodeId>,
    style_tree: StyleTree,
    solved: Option<SolvedGeometry>,
    dom_to_taffy: FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    collect_cache: SubtreeCollectCache,
    output: IncrementalLayoutOutput,
    last_viewport: (f32, f32),
    last_style_rev: u64,
    last_layout_rev: u64,
    last_dom_tree_id: u64,
    last_can_incremental_solve: bool,
    last_vp_scrollbar: diting_css::UsedScrollbar,
    last_used_incremental_solve: bool,
    last_skipped_harvest: bool,
}

impl PersistentLayoutSession {
    pub fn new(within_root: Option<NodeId>) -> Self {
        Self {
            within_root,
            style_tree: StyleTree::new(within_root),
            solved: None,
            dom_to_taffy: FxHashMap::default(),
            collect_cache: SubtreeCollectCache::default(),
            output: IncrementalLayoutOutput::default(),
            last_viewport: (0.0, 0.0),
            last_style_rev: u64::MAX,
            last_layout_rev: u64::MAX,
            last_dom_tree_id: 0,
            last_can_incremental_solve: false,
            last_vp_scrollbar: diting_css::UsedScrollbar::default(),
            last_used_incremental_solve: false,
            last_skipped_harvest: false,
        }
    }

    /// Release all persisted style, Taffy tree, cache, and geometry state.
    pub fn clear(&mut self) {
        if let Some(mut s) = self.solved.take() {
            s.taffy_tree.drop_caches();
        }
        *self = Self::new(self.within_root);
    }

    pub fn within_root(&self) -> Option<NodeId> {
        self.within_root
    }
    pub fn styles(&self) -> &SharedStyleMap {
        self.style_tree.styles()
    }
    pub fn style_tree(&self) -> &StyleTree {
        &self.style_tree
    }
    pub fn output(&self) -> &IncrementalLayoutOutput {
        &self.output
    }
    pub fn solved_geometry(&self) -> Option<&SolvedGeometry> {
        self.solved.as_ref()
    }
    pub fn dirty_layout_nodes(&self) -> &[NodeId] {
        &self.style_tree.dirty_layout_nodes
    }
    pub fn dirty_paint_nodes(&self) -> &[NodeId] {
        &self.style_tree.dirty_paint_nodes
    }
    pub fn last_used_incremental_solve(&self) -> bool {
        self.last_used_incremental_solve
    }
    pub fn last_skipped_harvest(&self) -> bool {
        self.last_skipped_harvest
    }
    pub fn live_taffy_cache_count(&self) -> usize {
        self.solved
            .as_ref()
            .map_or(0, |s| s.taffy_tree.live_cache_count())
    }

    /// O(scrollbars + pseudo_hosts) sparse style overrides (classic scrollbar
    /// reservations and `::before`/`::after` overflow extents) without scanning
    /// the entire `node_map`.
    pub fn style_overrides(&self) -> FxHashMap<NodeId, Arc<ComputedStyle>> {
        let Some(solved) = self.solved.as_ref() else {
            return FxHashMap::default();
        };
        let shared = self.style_tree.styles();
        let mut out = FxHashMap::default();
        for (&id, &u) in &solved.used_scrollbars {
            if let Some(arc) = shared.get(&id) {
                let mut c = (**arc).clone();
                c.used_scrollbar = Some(u);
                out.insert(id, Arc::new(c));
            }
        }
        for &dom_id in self.style_tree.pseudo_nodes() {
            let Some(&tnid) = self.dom_to_taffy.get(&dom_id) else {
                continue;
            };
            let Some(base) = shared.get(&dom_id).filter(|s| s.pseudos.is_some()) else {
                continue;
            };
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

    /// Synchronize the persistent `Arc<ComputedStyle>` [`StyleTree`] against
    /// `tree` and `rules`, skipping clean subtrees in O(1).
    #[allow(clippy::too_many_arguments)]
    pub fn sync_styles(
        &mut self,
        tree: &DomTree,
        rules: &[diting_css::ParsedRule],
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        transitions: &[diting_css::CssTransition],
        viewport: (f32, f32),
        css_key: Option<u64>,
    ) -> &SharedStyleMap {
        self.style_tree.recalc_incremental(
            tree,
            rules,
            keyframes,
            css_time,
            transitions,
            viewport,
            css_key,
        )
    }

    /// Incrementally synchronize layout geometry and `dirty_visual_rects`
    /// against the latest [`Self::sync_styles`] state.
    pub fn sync_layout_incremental(
        &mut self,
        tree: &DomTree,
        fonts: &FontBook,
        viewport: (f32, f32),
        image_cache: &PersistentImageCache,
        decode_mode: ImageDecodeMode,
    ) -> &IncrementalLayoutOutput {
        self.sync_layout_incremental_with_network(
            tree,
            fonts,
            viewport,
            image_cache,
            decode_mode,
            None,
            None,
        )
    }

    /// Like [`Self::sync_layout_incremental`], with optional prefetched image
    /// network bytes and document `base_url`.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_layout_incremental_with_network(
        &mut self,
        tree: &DomTree,
        fonts: &FontBook,
        viewport: (f32, f32),
        image_cache: &PersistentImageCache,
        decode_mode: ImageDecodeMode,
        network_bytes: Option<&HashMap<String, Arc<Vec<u8>>>>,
        base_url: Option<&str>,
    ) -> &IncrementalLayoutOutput {
        let root_id = match self.within_root {
            Some(r) => Some(r),
            None => tree
                .children(tree.document())
                .into_iter()
                .find(|&id| tree.with_node(id, |n| n.is_element()).unwrap_or(false)),
        };
        let root_anchor = self.within_root.unwrap_or_else(|| tree.document());
        let dom_tree_id = tree.tree_id();
        let style_rev = self.style_tree.style_revision;
        let layout_rev = self.style_tree.layout_revision;
        let any_dom_layout_dirty = tree.has_dirty_in_subtree(root_anchor, DIRTY_LAYOUT_MASK);

        let same_frame_env = self.solved.is_some()
            && self.last_dom_tree_id == dom_tree_id
            && self.last_viewport == viewport;

        // Case 0: completely clean — O(1) instant return.
        if same_frame_env
            && self.last_style_rev == style_rev
            && self.last_layout_rev == layout_rev
            && !any_dom_layout_dirty
        {
            self.output.dirty_visual_rects.clear();
            self.last_used_incremental_solve = true;
            self.last_skipped_harvest = true;
            return &self.output;
        }

        // Case 1: paint-only style change — skip Taffy layout completely!
        if same_frame_env && self.last_layout_rev == layout_rev && !any_dom_layout_dirty {
            let paint_dirty_set: FxHashSet<NodeId> =
                self.style_tree.dirty_paint_nodes.iter().copied().collect();
            let solved = self.solved.as_ref().expect("checked Some above");
            let mut dirty_taffy: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
            for &dom_id in &self.style_tree.dirty_paint_nodes {
                if let Some(&t) = self.dom_to_taffy.get(&dom_id) {
                    mark_taffy_ancestors(&solved.taffy_tree, t, &mut dirty_taffy);
                } else if let Some(kids) = solved.flattened.get(&dom_id) {
                    for &k in kids {
                        mark_taffy_ancestors(&solved.taffy_tree, k, &mut dirty_taffy);
                    }
                } else if let Some(t) = composed_parent_of(tree, dom_id)
                    .and_then(|p| self.dom_to_taffy.get(&p).copied())
                {
                    mark_taffy_ancestors(&solved.taffy_tree, t, &mut dirty_taffy);
                }
            }
            self.collect_into_output(
                tree,
                fonts,
                viewport.0,
                Some(&dirty_taffy),
                &paint_dirty_set,
                &[],
                &[],
                Some(&[]),
            );
            self.last_style_rev = style_rev;
            self.last_used_incremental_solve = true;
            self.last_skipped_harvest = true;
            return &self.output;
        }

        // Case 2: try localized warm-cache incremental relayout on persistent FlowTree.
        if same_frame_env
            && self.last_can_incremental_solve
            && !self.style_tree.full_rebuild_last_sync
            && let Some(rid) = root_id
            && let Some(skipped_harvest) =
                self.try_incremental_solve(tree, fonts, viewport, rid, root_anchor)
        {
            tree.clear_dirty_subtree(root_anchor, DIRTY_LAYOUT_MASK);
            self.last_style_rev = style_rev;
            self.last_layout_rev = layout_rev;
            self.last_used_incremental_solve = true;
            self.last_skipped_harvest = skipped_harvest;
            return &self.output;
        }

        // Case 3: clean cold solve (keeping `FlowTree::caches` ALIVE!).
        self.run_cold_solve_keep_caches(
            tree,
            fonts,
            viewport,
            image_cache,
            decode_mode,
            network_bytes,
            base_url,
            root_id,
        );
        tree.clear_dirty_subtree(root_anchor, DIRTY_LAYOUT_MASK);
        self.last_dom_tree_id = dom_tree_id;
        self.last_viewport = viewport;
        self.last_style_rev = style_rev;
        self.last_layout_rev = layout_rev;
        self.last_used_incremental_solve = false;
        self.last_skipped_harvest = self.solved.as_ref().is_none_or(|s| s.static_pos.is_empty());
        &self.output
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_into_output(
        &mut self,
        tree: &DomTree,
        fonts: &FontBook,
        vp_w: f32,
        dirty_taffy: Option<&FxHashSet<diting_taffy::tree::NodeId>>,
        paint_dirty: &FxHashSet<NodeId>,
        removed: &[NodeId],
        newly_flattened: &[NodeId],
        candidate_stale_doms: Option<&[NodeId]>,
    ) {
        let solved = self.solved.as_ref().expect("solved present");
        let d2t = candidate_stale_doms.map(|_| &self.dom_to_taffy);
        let ink = layout_collect_geometry_incremental_shared(
            tree,
            self.style_tree.styles(),
            fonts,
            solved,
            vp_w,
            true,
            dirty_taffy,
            paint_dirty,
            removed,
            newly_flattened,
            candidate_stale_doms,
            d2t,
            &mut self.collect_cache,
            &mut self.output.rects,
            &mut self.output.paint_order,
            &mut self.output.local_geom,
            &mut self.output.dirty_visual_rects,
        );
        self.output.text_ink_extent = ink;
    }

    fn try_incremental_solve(
        &mut self,
        tree: &DomTree,
        fonts: &FontBook,
        viewport: (f32, f32),
        root_id: NodeId,
        root_anchor: NodeId,
    ) -> Option<bool> {
        let styles = self.style_tree.styles();
        if styles.is_empty() {
            return None;
        }

        // Gather all layout-dirty DOM nodes (from StyleTree + DOM dirty_bits).
        let mut raw_dirty_nodes: Vec<NodeId> = self.style_tree.dirty_layout_nodes.clone();
        collect_dom_layout_dirty_nodes(tree, root_anchor, &mut raw_dirty_nodes);
        raw_dirty_nodes.sort_unstable_by_key(|n| n.raw());
        raw_dirty_nodes.dedup();
        if raw_dirty_nodes.is_empty() && self.style_tree.removed_nodes.is_empty() {
            return None;
        }

        // Filter out dirty nodes strictly inside an existing `<svg>` replaced
        // leaf: `<svg>` Taffy box sizing never depends on its SVG descendants.
        let mut dirty_nodes: Vec<NodeId> = Vec::with_capacity(raw_dirty_nodes.len());
        let mut svg_visual_roots: Vec<NodeId> = Vec::new();
        for d in raw_dirty_nodes {
            if let Some(svg_anc) = enclosing_live_svg_ancestor(tree, &self.dom_to_taffy, d, root_id)
            {
                if !svg_visual_roots.contains(&svg_anc) {
                    svg_visual_roots.push(svg_anc);
                }
            } else {
                dirty_nodes.push(d);
            }
        }

        let solved = self.solved.as_ref().expect("checked Some");
        // Fast path: all layout mutations occurred strictly inside existing
        // `<svg>` subtrees (and no removed node had a Taffy/flattened box).
        if dirty_nodes.is_empty()
            && !svg_visual_roots.is_empty()
            && self
                .style_tree
                .removed_nodes
                .iter()
                .all(|r| !self.dom_to_taffy.contains_key(r) && !solved.flattened.contains_key(r))
        {
            let paint_dirty_set: FxHashSet<NodeId> =
                self.style_tree.dirty_paint_nodes.iter().copied().collect();
            let mut dirty_taffy: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
            for &dom_id in &self.style_tree.dirty_paint_nodes {
                if let Some(&t) = self.dom_to_taffy.get(&dom_id) {
                    mark_taffy_ancestors(&solved.taffy_tree, t, &mut dirty_taffy);
                } else if let Some(kids) = solved.flattened.get(&dom_id) {
                    for &k in kids {
                        mark_taffy_ancestors(&solved.taffy_tree, k, &mut dirty_taffy);
                    }
                }
            }
            if dirty_taffy.is_empty() {
                self.output.dirty_visual_rects.clear();
                for &rm in &self.style_tree.removed_nodes {
                    self.output.rects.remove(&rm);
                    self.output.local_geom.remove(&rm);
                }
            } else {
                let removed = self.style_tree.removed_nodes.clone();
                self.collect_into_output(
                    tree,
                    fonts,
                    viewport.0,
                    Some(&dirty_taffy),
                    &paint_dirty_set,
                    &removed,
                    &[],
                    Some(&[]),
                );
            }
            for svg_root in svg_visual_roots {
                if let Some(&r) = self.output.rects.get(&svg_root)
                    && (r.width > 0.0 || r.height > 0.0)
                {
                    self.output.dirty_visual_rects.push(r);
                }
            }
            return Some(true);
        }

        if dirty_nodes.is_empty() && self.style_tree.removed_nodes.is_empty() {
            return None;
        }
        if dirty_nodes.len().saturating_mul(4) > styles.len().max(16) {
            return None;
        }
        for &d in &dirty_nodes {
            if !node_is_incremental_safe(tree, styles, d, root_id, None) {
                return None;
            }
        }

        let icb_node = solved.icb_node?;

        enum SplicePlan {
            Replace {
                sr_dom: NodeId,
                old_tnid: diting_taffy::tree::NodeId,
                parent_tnid: diting_taffy::tree::NodeId,
                child_idx: usize,
                old_margin: diting_taffy::geometry::Rect<diting_taffy::style::LengthPercentageAuto>,
                old_align_self: Option<diting_taffy::style::AlignSelf>,
                old_flex_basis: diting_taffy::style::Dimension,
                old_layout: diting_taffy::prelude::Layout,
                sr_own_style_dirty: bool,
                subtree_doms: Vec<NodeId>,
            },
            OofHide {
                d_dom: NodeId,
                old_tnid: diting_taffy::tree::NodeId,
                parent_tnid: diting_taffy::tree::NodeId,
                p_old_layout: diting_taffy::prelude::Layout,
            },
            OofShow {
                d_dom: NodeId,
                parent_tnid: diting_taffy::tree::NodeId,
                insert_idx: usize,
                p_old_layout: diting_taffy::prelude::Layout,
                subtree_doms: Vec<NodeId>,
            },
        }

        let mut verify_spliced_box_unchanged = false;
        let mut external_oof_checks = Vec::new();
        let mut plans: Vec<SplicePlan> = Vec::new();
        let mut reparent_roots: Vec<NodeId> = Vec::new();
        let mut reparent_slot_swaps: Vec<(
            NodeId,
            diting_taffy::tree::NodeId,
            diting_taffy::tree::NodeId,
        )> = Vec::new();

        // Fast path: direct definite-inset `position: absolute` child toggle
        // (`display: none <-> visible`) under a live CB parent (e.g. dropdown
        // menus) — skips parent rebuild AND skips local `harvest_static_positions`.
        let oof_toggles = if self.style_tree.removed_nodes.is_empty() {
            detect_oof_child_toggles(
                tree,
                styles,
                solved,
                &self.dom_to_taffy,
                &dirty_nodes,
                root_id,
            )
        } else {
            None
        };

        if let Some(toggles) = oof_toggles {
            verify_spliced_box_unchanged = true;
            for op in toggles {
                match op {
                    OofToggleOp::Hide {
                        d_dom,
                        old_tnid,
                        parent_tnid,
                    } => {
                        let &p_old_layout = solved.taffy_tree.layout(parent_tnid).ok()?;
                        plans.push(SplicePlan::OofHide {
                            d_dom,
                            old_tnid,
                            parent_tnid,
                            p_old_layout,
                        });
                    }
                    OofToggleOp::Show {
                        d_dom,
                        parent_tnid,
                        insert_idx,
                        ..
                    } => {
                        let &p_old_layout = solved.taffy_tree.layout(parent_tnid).ok()?;
                        let mut subtree_doms = Vec::new();
                        if !validate_and_collect_splice_doms(
                            tree,
                            styles,
                            solved,
                            &self.dom_to_taffy,
                            icb_node,
                            None,
                            d_dom,
                            root_id,
                            &mut subtree_doms,
                            &mut reparent_slot_swaps,
                        ) {
                            return None;
                        }
                        reparent_roots.push(d_dom);
                        plans.push(SplicePlan::OofShow {
                            d_dom,
                            parent_tnid,
                            insert_idx,
                            p_old_layout,
                            subtree_doms,
                        });
                    }
                }
            }
        } else {
            // Resolve minimal safe splice roots inside `solved.taffy_tree`.
            let mut splice_roots: Vec<NodeId> = Vec::new();
            for &d in &dirty_nodes {
                let sr = choose_splice_root(
                    tree,
                    styles,
                    solved,
                    &self.dom_to_taffy,
                    d,
                    root_id,
                    self.style_tree.structural_change,
                )?;
                if !splice_roots.contains(&sr) {
                    splice_roots.push(sr);
                }
            }
            if splice_roots.is_empty() {
                return None;
            }
            prune_nested_splice_roots(tree, &mut splice_roots, root_id);

            let removed_set: FxHashSet<NodeId> =
                self.style_tree.removed_nodes.iter().copied().collect();

            // If a `static_pos` OOF inside a splice root `sr` has its CB at a safe
            // enclosing ancestor `cb` AND does NOT already have an existing slot
            // under `cb_tnid`, lift `sr` to `cb` so the OOF stays local. When it
            // already lives directly under `cb_tnid` (e.g. `.filters` inside
            // `<footer>` with CB `.todoapp`), keep `sr` small and replace its
            // exact child slot in `cb_tnid` after local harvest!
            if !solved.static_pos.is_empty() {
                let mut lifted = false;
                let mut splice_set: FxHashSet<NodeId> = splice_roots.iter().copied().collect();
                for &oof_dom in solved.static_pos.keys() {
                    if removed_set.contains(&oof_dom) {
                        continue;
                    }
                    let Some(sr) = find_strict_ancestor_in(tree, oof_dom, &splice_set, root_id)
                    else {
                        continue;
                    };
                    let Some(cb) = find_oof_cb_dom(tree, styles, oof_dom, root_id) else {
                        continue;
                    };
                    if cb == sr || is_descendant_of_single(tree, cb, sr, root_id) {
                        continue;
                    }
                    if let (Some(&old_oof_t), Some(&cb_t)) =
                        (self.dom_to_taffy.get(&oof_dom), self.dom_to_taffy.get(&cb))
                        && !splice_set.contains(&cb)
                        && solved.taffy_tree.parent(old_oof_t) == Some(cb_t)
                    {
                        continue;
                    }
                    if cb != root_id
                        && is_descendant_of_single(tree, sr, cb, root_id)
                        && is_valid_splice_root(
                            tree,
                            styles,
                            solved,
                            &self.dom_to_taffy,
                            cb,
                            root_id,
                        )
                        && let Some(slot) = splice_roots.iter_mut().find(|x| **x == sr)
                    {
                        *slot = cb;
                        splice_set.remove(&sr);
                        splice_set.insert(cb);
                        lifted = true;
                    }
                }
                if lifted {
                    splice_roots.sort_unstable_by_key(|n| n.raw());
                    splice_roots.dedup();
                    prune_nested_splice_roots(tree, &mut splice_roots, root_id);
                }
            }

            // Per-splice-root isolation checks: no table ancestor, no external
            // float entering `sr`'s BFC, and no element scrollbar overlapping `sr`.
            for &sr in &splice_roots {
                if !splice_ancestry_isolated(tree, styles, sr, root_id) {
                    return None;
                }
                for &bar_dom in solved.used_scrollbars.keys() {
                    if bar_dom != root_id
                        && (bar_dom == sr
                            || is_descendant_of_single(tree, bar_dom, sr, root_id)
                            || is_descendant_of_single(tree, sr, bar_dom, root_id))
                    {
                        return None;
                    }
                }
            }

            if !solved.static_pos.is_empty() {
                let splice_set: FxHashSet<NodeId> = splice_roots.iter().copied().collect();
                let mut pre_memo = FxHashMap::default();
                for &oof_dom in solved.static_pos.keys() {
                    if removed_set.contains(&oof_dom) {
                        continue;
                    }
                    if splice_set.contains(&oof_dom) {
                        return None;
                    }
                    let cb_dom = find_oof_cb_dom(tree, styles, oof_dom, root_id);
                    if let Some(sr) = find_strict_ancestor_in(tree, oof_dom, &splice_set, root_id) {
                        let cb = cb_dom?;
                        if cb != sr && !is_descendant_of_single(tree, cb, sr, root_id) {
                            let &old_oof_t = self.dom_to_taffy.get(&oof_dom)?;
                            let &cb_t = self.dom_to_taffy.get(&cb)?;
                            if splice_set.contains(&cb)
                                || solved.taffy_tree.parent(old_oof_t) != Some(cb_t)
                            {
                                return None;
                            }
                        }
                        continue;
                    }
                    let cb_encloses = match cb_dom {
                        Some(cb) => {
                            if splice_set.contains(&cb)
                                || find_strict_ancestor_in(tree, cb, &splice_set, root_id).is_some()
                            {
                                return None;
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
                    let oof_parent = composed_parent_of(tree, oof_dom);
                    let sr_in_parent = oof_parent.is_some_and(|p| {
                        splice_roots
                            .iter()
                            .any(|&sr| is_descendant_of_single(tree, sr, p, root_id))
                    });
                    let cb_tnid = cb_dom
                        .and_then(|c| self.dom_to_taffy.get(&c).copied())
                        .unwrap_or(icb_node);
                    if !sr_in_parent
                        && let Some(p_tnid) =
                            oof_parent.and_then(|p| self.dom_to_taffy.get(&p).copied())
                        && let Some(rel) = oof_parent_rel_rect(
                            &solved.taffy_tree,
                            styles,
                            &solved.node_map,
                            icb_node,
                            p_tnid,
                            cb_tnid,
                            &mut pre_memo,
                        )
                    {
                        external_oof_checks.push((p_tnid, cb_tnid, rel));
                    } else {
                        verify_spliced_box_unchanged = true;
                    }
                }
            }

            let dirty_set: FxHashSet<NodeId> =
                self.style_tree.dirty_layout_nodes.iter().copied().collect();
            let mut old_plan_tnids: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
            plans.reserve(splice_roots.len());
            for &sr in &splice_roots {
                let &old_tnid = self.dom_to_taffy.get(&sr)?;
                let parent_tnid = solved.taffy_tree.parent(old_tnid)?;
                let child_idx = solved
                    .taffy_tree
                    .children_slice(parent_tnid)
                    .iter()
                    .position(|&c| c == old_tnid)?;
                let old_st = solved.taffy_tree.style(old_tnid).ok()?;
                let (old_margin, old_align_self, old_flex_basis) =
                    (old_st.margin, old_st.align_self, old_st.flex_basis);
                let &old_layout = solved.taffy_tree.layout(old_tnid).ok()?;
                let mut subtree_doms = Vec::new();
                if !validate_and_collect_splice_doms(
                    tree,
                    styles,
                    solved,
                    &self.dom_to_taffy,
                    icb_node,
                    Some(old_tnid),
                    sr,
                    root_id,
                    &mut subtree_doms,
                    &mut reparent_slot_swaps,
                ) {
                    return None;
                }
                old_plan_tnids.insert(old_tnid);
                for &(_, old_oof_t, _) in &reparent_slot_swaps {
                    old_plan_tnids.insert(old_oof_t);
                }
                plans.push(SplicePlan::Replace {
                    sr_dom: sr,
                    old_tnid,
                    parent_tnid,
                    child_idx,
                    old_margin,
                    old_align_self,
                    old_flex_basis,
                    old_layout,
                    sr_own_style_dirty: dirty_set.contains(&sr),
                    subtree_doms,
                });
            }
            for &dom_id in self
                .style_tree
                .removed_nodes
                .iter()
                .chain(dirty_nodes.iter())
            {
                if let Some(&tnid) = self.dom_to_taffy.get(&dom_id)
                    && !taffy_ancestor_matches(&solved.taffy_tree, Some(tnid), |id| {
                        old_plan_tnids.contains(&id)
                    })
                {
                    return None;
                }
            }
            reparent_roots = splice_roots;
        }

        // Execute splices into the persistent `FlowTree` (with slot recycling!).
        let solved_mut = self.solved.as_mut().expect("checked Some");
        let mut dirty_taffy: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
        let mut new_tnids: Vec<(diting_taffy::tree::NodeId, diting_taffy::prelude::Layout)> =
            Vec::with_capacity(plans.len());
        let mut local_node_map: HashMap<diting_taffy::tree::NodeId, NodeId> = HashMap::new();
        let mut stale_cands: Vec<NodeId> = Vec::new();
        let mut newly_flattened: Vec<NodeId> = Vec::new();
        let mut affected_wrappers: HashSet<diting_taffy::tree::NodeId> = HashSet::new();

        // Purge side-map entries for any pre-existing reparented OOF subtrees
        // BEFORE building/merging fresh subtrees (keeping their Taffy nodes
        // alive as placeholders in `cb_tnid` until the post-harvest slot swap).
        if !reparent_slot_swaps.is_empty() {
            let old_text_src = Rc::make_mut(&mut solved_mut.text_src);
            let mut old_float_lines = (!solved_mut.float_lines.is_empty())
                .then(|| Rc::make_mut(&mut solved_mut.float_lines));
            for &(_, old_oof_tnid, _) in &reparent_slot_swaps {
                for old_t in collect_taffy_subtree(&solved_mut.taffy_tree, old_oof_tnid) {
                    if let Some(old_dom) = solved_mut.node_map.remove(&old_t) {
                        if self.dom_to_taffy.get(&old_dom) == Some(&old_t) {
                            self.dom_to_taffy.remove(&old_dom);
                        }
                        stale_cands.push(old_dom);
                        if let Some(old_kids) = solved_mut.flattened.remove(&old_dom) {
                            self.collect_cache.unregister_flattened(old_dom, &old_kids);
                        }
                        solved_mut.static_pos.remove(&old_dom);
                    }
                    solved_mut.baseline_shifts.remove(&old_t);
                    solved_mut.run_wrappers.remove(&old_t);
                    self.collect_cache.remove(old_t);
                    old_text_src.remove(&old_t);
                    if let Some(ref mut fl) = old_float_lines {
                        fl.remove(&old_t);
                    }
                }
            }
        }

        for plan in plans {
            match plan {
                SplicePlan::OofHide {
                    d_dom,
                    old_tnid,
                    parent_tnid,
                    p_old_layout,
                } => {
                    let old_nodes = collect_taffy_subtree(&solved_mut.taffy_tree, old_tnid);
                    let old_text_src = Rc::make_mut(&mut solved_mut.text_src);
                    let mut old_float_lines = (!solved_mut.float_lines.is_empty())
                        .then(|| Rc::make_mut(&mut solved_mut.float_lines));
                    for old_t in old_nodes {
                        if let Some(old_dom) = solved_mut.node_map.remove(&old_t) {
                            if self.dom_to_taffy.get(&old_dom) == Some(&old_t) {
                                self.dom_to_taffy.remove(&old_dom);
                            }
                            stale_cands.push(old_dom);
                            if let Some(old_kids) = solved_mut.flattened.remove(&old_dom) {
                                self.collect_cache.unregister_flattened(old_dom, &old_kids);
                            }
                            solved_mut.static_pos.remove(&old_dom);
                        }
                        solved_mut.baseline_shifts.remove(&old_t);
                        solved_mut.run_wrappers.remove(&old_t);
                        self.collect_cache.remove(old_t);
                        old_text_src.remove(&old_t);
                        if let Some(ref mut fl) = old_float_lines {
                            fl.remove(&old_t);
                        }
                    }
                    let mut hidden_doms = Vec::new();
                    collect_composed_subtree_elements(tree, d_dom, &mut hidden_doms);
                    for dom_k in hidden_doms {
                        stale_cands.push(dom_k);
                        if let Some(old_kids) = solved_mut.flattened.remove(&dom_k) {
                            self.collect_cache.unregister_flattened(dom_k, &old_kids);
                        }
                        solved_mut.static_pos.remove(&dom_k);
                    }
                    solved_mut.taffy_tree.recycle_subtree(old_tnid);
                    mark_taffy_ancestors(&solved_mut.taffy_tree, parent_tnid, &mut dirty_taffy);
                    new_tnids.push((parent_tnid, p_old_layout));
                }
                SplicePlan::OofShow {
                    d_dom,
                    parent_tnid,
                    insert_idx,
                    p_old_layout,
                    subtree_doms,
                } => {
                    text_src::reset();
                    let mut sub_node_map: HashMap<diting_taffy::tree::NodeId, NodeId> =
                        HashMap::new();
                    let mut sub_flattened: HashMap<NodeId, Vec<diting_taffy::tree::NodeId>> =
                        HashMap::new();
                    let mut sub_run_wrappers: HashSet<diting_taffy::tree::NodeId> = HashSet::new();
                    let mut sub_table_meta = TableBuildMeta::default();

                    let new_tnid = build_element(
                        tree,
                        d_dom,
                        styles,
                        &solved_mut.images,
                        fonts,
                        &mut solved_mut.taffy_tree,
                        &mut sub_node_map,
                        &mut sub_flattened,
                        &mut sub_run_wrappers,
                        &mut sub_table_meta,
                    )?;
                    if !sub_table_meta.span_jobs.is_empty()
                        || !sub_table_meta.collapsed_edges.is_empty()
                    {
                        solved_mut.taffy_tree.recycle_subtree(new_tnid);
                        return None;
                    }
                    if solved_mut
                        .taffy_tree
                        .insert_child_at(parent_tnid, insert_idx, new_tnid)
                        .is_err()
                    {
                        solved_mut.taffy_tree.recycle_subtree(new_tnid);
                        return None;
                    }
                    for dom_k in subtree_doms {
                        stale_cands.push(dom_k);
                        if let Some(old_kids) = solved_mut.flattened.remove(&dom_k) {
                            self.collect_cache.unregister_flattened(dom_k, &old_kids);
                        }
                        solved_mut.static_pos.remove(&dom_k);
                    }
                    for (t, d) in sub_node_map {
                        solved_mut.node_map.insert(t, d);
                        self.dom_to_taffy.insert(d, t);
                        local_node_map.insert(t, d);
                    }
                    for (dom, kids) in sub_flattened {
                        newly_flattened.push(dom);
                        self.collect_cache.register_flattened(dom, &kids);
                        solved_mut.flattened.insert(dom, kids);
                    }
                    affected_wrappers.extend(sub_run_wrappers.iter().copied());
                    solved_mut.run_wrappers.extend(sub_run_wrappers);
                    let delta_src = text_src::take();
                    if !delta_src.is_empty() {
                        let old_text_src = Rc::make_mut(&mut solved_mut.text_src);
                        for (&t, segs) in delta_src.iter() {
                            old_text_src.insert(t, Arc::clone(segs));
                        }
                    }
                    mark_taffy_ancestors(&solved_mut.taffy_tree, new_tnid, &mut dirty_taffy);
                    new_tnids.push((parent_tnid, p_old_layout));
                }
                SplicePlan::Replace {
                    sr_dom,
                    old_tnid,
                    parent_tnid,
                    child_idx,
                    old_margin,
                    old_align_self,
                    old_flex_basis,
                    old_layout,
                    sr_own_style_dirty,
                    subtree_doms,
                } => {
                    text_src::reset();
                    let mut sub_node_map: HashMap<diting_taffy::tree::NodeId, NodeId> =
                        HashMap::new();
                    let mut sub_flattened: HashMap<NodeId, Vec<diting_taffy::tree::NodeId>> =
                        HashMap::new();
                    let mut sub_run_wrappers: HashSet<diting_taffy::tree::NodeId> = HashSet::new();
                    let mut sub_table_meta = TableBuildMeta::default();

                    let new_tnid = build_element(
                        tree,
                        sr_dom,
                        styles,
                        &solved_mut.images,
                        fonts,
                        &mut solved_mut.taffy_tree,
                        &mut sub_node_map,
                        &mut sub_flattened,
                        &mut sub_run_wrappers,
                        &mut sub_table_meta,
                    )?;
                    if !sub_table_meta.span_jobs.is_empty()
                        || !sub_table_meta.collapsed_edges.is_empty()
                    {
                        solved_mut.taffy_tree.recycle_subtree(new_tnid);
                        return None;
                    }

                    if !sr_own_style_dirty {
                        let _ = solved_mut.taffy_tree.with_style_mut(new_tnid, |new_style| {
                            new_style.margin = old_margin;
                            new_style.align_self = old_align_self;
                            new_style.flex_basis = old_flex_basis;
                        });
                    } else if let Some(parent_style) = solved_mut
                        .node_map
                        .get(&parent_tnid)
                        .and_then(|pd| styles.get(pd))
                    {
                        crate::text_run::fix_flex_basis_carry(
                            &mut solved_mut.taffy_tree,
                            parent_style,
                            styles,
                            &sub_node_map,
                            &[new_tnid],
                        );
                    }

                    if solved_mut
                        .taffy_tree
                        .replace_child_at(parent_tnid, child_idx, new_tnid)
                        .is_err()
                    {
                        solved_mut.taffy_tree.recycle_subtree(new_tnid);
                        return None;
                    }

                    // Purge old subtree's Taffy IDs from side maps and recycle its slots.
                    let old_nodes = collect_taffy_subtree(&solved_mut.taffy_tree, old_tnid);
                    let old_text_src = Rc::make_mut(&mut solved_mut.text_src);
                    let mut old_float_lines = (!solved_mut.float_lines.is_empty())
                        .then(|| Rc::make_mut(&mut solved_mut.float_lines));
                    for old_t in old_nodes {
                        if let Some(old_dom) = solved_mut.node_map.remove(&old_t) {
                            if self.dom_to_taffy.get(&old_dom) == Some(&old_t) {
                                self.dom_to_taffy.remove(&old_dom);
                            }
                            stale_cands.push(old_dom);
                            if let Some(old_kids) = solved_mut.flattened.remove(&old_dom) {
                                self.collect_cache.unregister_flattened(old_dom, &old_kids);
                            }
                            solved_mut.static_pos.remove(&old_dom);
                        }
                        solved_mut.baseline_shifts.remove(&old_t);
                        solved_mut.run_wrappers.remove(&old_t);
                        self.collect_cache.remove(old_t);
                        old_text_src.remove(&old_t);
                        if let Some(ref mut fl) = old_float_lines {
                            fl.remove(&old_t);
                        }
                    }
                    for dom_k in subtree_doms {
                        stale_cands.push(dom_k);
                        if let Some(old_kids) = solved_mut.flattened.remove(&dom_k) {
                            self.collect_cache.unregister_flattened(dom_k, &old_kids);
                        }
                        solved_mut.static_pos.remove(&dom_k);
                    }
                    solved_mut.taffy_tree.recycle_subtree(old_tnid);

                    // Merge fresh subtree maps & text_src delta.
                    for (t, d) in sub_node_map {
                        solved_mut.node_map.insert(t, d);
                        self.dom_to_taffy.insert(d, t);
                        local_node_map.insert(t, d);
                    }
                    for (dom, kids) in sub_flattened {
                        newly_flattened.push(dom);
                        self.collect_cache.register_flattened(dom, &kids);
                        solved_mut.flattened.insert(dom, kids);
                    }
                    affected_wrappers.extend(sub_run_wrappers.iter().copied());
                    solved_mut.run_wrappers.extend(sub_run_wrappers);
                    let delta_src = text_src::take();
                    for (&t, segs) in delta_src.iter() {
                        old_text_src.insert(t, Arc::clone(segs));
                    }

                    mark_taffy_ancestors(&solved_mut.taffy_tree, new_tnid, &mut dirty_taffy);
                    new_tnids.push((new_tnid, old_layout));
                }
            }
        }
        for &rm in &self.style_tree.removed_nodes {
            stale_cands.push(rm);
            if let Some(old_kids) = solved_mut.flattened.remove(&rm) {
                self.collect_cache.unregister_flattened(rm, &old_kids);
            }
            solved_mut.static_pos.remove(&rm);
        }

        // Local pre-reparent OOF static-position harvest & reparent scoped ONLY
        // to newly spliced subtrees (warm `FlowTree::caches` handle untouched subtrees).
        let available = Size {
            width: AvailableSpace::Definite(viewport.0),
            height: AvailableSpace::MaxContent,
        };
        let (ran_local_harvest, pre_fl) = if local_node_map.is_empty() {
            (false, None)
        } else {
            float_lines::reset();
            let ran = harvest_static_positions_into(
                tree,
                styles,
                fonts,
                &mut solved_mut.taffy_tree,
                &solved_mut.node_map,
                &local_node_map,
                Some(&self.dom_to_taffy),
                icb_node,
                available,
                &mut solved_mut.static_pos,
            );
            let fl = if ran {
                Some(float_lines::take_slots())
            } else {
                None
            };
            (ran, fl)
        };
        // Swap pre-existing reparented OOFs directly into their exact old child
        // slots under `cb_tnid` (preserving cold-build order!).
        for &(oof_dom, old_oof_tnid, cb_tnid) in &reparent_slot_swaps {
            if let Some(&new_oof_tnid) = self.dom_to_taffy.get(&oof_dom)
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
                mark_taffy_ancestors(&solved_mut.taffy_tree, cb_tnid, &mut dirty_taffy);
                mark_taffy_ancestors(&solved_mut.taffy_tree, new_oof_tnid, &mut dirty_taffy);
            } else {
                solved_mut.taffy_tree.recycle_subtree(old_oof_tnid);
                mark_taffy_ancestors(&solved_mut.taffy_tree, cb_tnid, &mut dirty_taffy);
            }
        }
        if !local_node_map.is_empty() {
            reparent_out_of_flow_subset(
                tree,
                styles,
                &mut solved_mut.taffy_tree,
                &solved_mut.node_map,
                &local_node_map,
                Some(&self.dom_to_taffy),
                icb_node,
                &reparent_roots,
            );
        }

        // Run warm-cache Taffy layout (clean subtrees hit `FlowTree::caches` in O(1)!).
        float_lines::reset();
        solved_mut
            .taffy_tree
            .compute_layout_with_block_measure(
                icb_node,
                available,
                |inputs, id, ctx, style, block| {
                    float_lines::measure_node(fonts, inputs, id, ctx, style, block)
                },
            )
            .ok()?;
        let delta_fl = float_lines::take_slots();
        if pre_fl.as_ref().is_some_and(|m| !m.is_empty()) || !delta_fl.is_empty() {
            let fl = Rc::make_mut(&mut solved_mut.float_lines);
            if let Some(pre) = pre_fl {
                for (&t, slots) in pre.iter() {
                    fl.insert(t, slots.clone());
                }
            }
            for (&t, slots) in delta_fl.iter() {
                fl.insert(t, slots.clone());
            }
        }

        // Verify no float created inside a spliced subtree protrudes into a
        // later BFC sibling (which would trigger `continue_floats` on cold solve).
        if local_floats_overlap_later_bfc(
            tree,
            styles,
            &solved_mut.taffy_tree,
            &local_node_map,
            &self.dom_to_taffy,
            root_id,
        ) {
            return None;
        }

        // Verify viewport scrollbar posture didn't flip vs `self.last_vp_scrollbar`.
        if !crate::scrollbars::active_bars_suppressed()
            && let Some(&root_tnid) = self.dom_to_taffy.get(&root_id)
            && let Ok(root_l) = solved_mut.taffy_tree.layout(root_tnid)
        {
            let rs = styles.get(&root_id);
            let axis_flips = |ov: Option<Overflow>, had: bool, over: bool| {
                !matches!(
                    ov,
                    Some(Overflow::Hidden | Overflow::Clip | Overflow::Scroll)
                ) && over != had
            };
            let had_v = self.last_vp_scrollbar.left > 0.0 || self.last_vp_scrollbar.right > 0.0;
            let had_h = self.last_vp_scrollbar.top > 0.0 || self.last_vp_scrollbar.bottom > 0.0;
            if axis_flips(
                rs.and_then(|s| s.overflow_y),
                had_v,
                root_l.size.height > viewport.1 + 0.5,
            ) || axis_flips(
                rs.and_then(|s| s.overflow_x),
                had_h,
                root_l.size.width > viewport.0 + 0.5,
            ) {
                return None;
            }
        }

        // Verify outer `(location, size)` when a splice sits inside an external
        // `static_pos` OOF's own DOM parent.
        if verify_spliced_box_unchanged {
            for &(new_tnid, old_l) in &new_tnids {
                let new_l = solved_mut.taffy_tree.layout(new_tnid).ok()?;
                if new_l.size != old_l.size || new_l.location != old_l.location {
                    return None;
                }
            }
        }
        // Verify disjoint external `static_pos` OOF parents did not shift/resize
        // relative to their containing block.
        if !external_oof_checks.is_empty() {
            let mut post_memo = FxHashMap::default();
            for &(p_tnid, cb_tnid, old_rel) in &external_oof_checks {
                let rel = oof_parent_rel_rect(
                    &solved_mut.taffy_tree,
                    styles,
                    &solved_mut.node_map,
                    icb_node,
                    p_tnid,
                    cb_tnid,
                    &mut post_memo,
                )?;
                if rel != old_rel {
                    return None;
                }
            }
        }

        // Recompute baseline shifts strictly for affected inline run wrappers (O(dirty)).
        if solved_mut.run_wrappers.is_empty() {
            solved_mut.baseline_shifts.clear();
        } else {
            for &t in &dirty_taffy {
                if solved_mut.run_wrappers.contains(&t) {
                    affected_wrappers.insert(t);
                }
            }
            let nested_wrappers: Vec<diting_taffy::tree::NodeId> = affected_wrappers
                .iter()
                .flat_map(|&w| solved_mut.taffy_tree.children_slice(w).iter().copied())
                .filter(|c| solved_mut.run_wrappers.contains(c))
                .collect();
            affected_wrappers.extend(nested_wrappers);
            if !affected_wrappers.is_empty() {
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
        }

        let paint_dirty_set: FxHashSet<NodeId> =
            self.style_tree.dirty_paint_nodes.iter().copied().collect();
        for &dom_id in &self.style_tree.dirty_paint_nodes {
            if let Some(&tnid) = self.dom_to_taffy.get(&dom_id) {
                mark_taffy_ancestors(&solved_mut.taffy_tree, tnid, &mut dirty_taffy);
            } else if let Some(kids) = solved_mut.flattened.get(&dom_id) {
                for &k in kids {
                    mark_taffy_ancestors(&solved_mut.taffy_tree, k, &mut dirty_taffy);
                }
            }
        }
        let removed = self.style_tree.removed_nodes.clone();
        self.collect_into_output(
            tree,
            fonts,
            viewport.0,
            Some(&dirty_taffy),
            &paint_dirty_set,
            &removed,
            &newly_flattened,
            Some(&stale_cands),
        );
        for svg_root in svg_visual_roots {
            if let Some(&r) = self.output.rects.get(&svg_root)
                && (r.width > 0.0 || r.height > 0.0)
            {
                self.output.dirty_visual_rects.push(r);
            }
        }
        Some(!ran_local_harvest)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_cold_solve_keep_caches(
        &mut self,
        tree: &DomTree,
        fonts: &FontBook,
        viewport: (f32, f32),
        image_cache: &PersistentImageCache,
        decode_mode: ImageDecodeMode,
        network_bytes: Option<&HashMap<String, Arc<Vec<u8>>>>,
        base_url: Option<&str>,
        root_id: Option<NodeId>,
    ) {
        let (solved, vp, dom_of) = layout_solve_rooted_core(
            tree,
            self.style_tree.styles(),
            fonts,
            viewport.0,
            viewport.1,
            network_bytes,
            base_url,
            root_id,
            Some(image_cache),
            decode_mode,
            true,
        );
        self.dom_to_taffy = dom_of;
        self.collect_cache.clear();
        self.last_can_incremental_solve = solved.icb_node.is_some() && !solved.floats_continued;
        self.last_vp_scrollbar = vp;
        self.solved = Some(solved);
        let paint_dirty_set: FxHashSet<NodeId> =
            self.style_tree.dirty_paint_nodes.iter().copied().collect();
        let removed = self.style_tree.removed_nodes.clone();
        self.collect_into_output(
            tree,
            fonts,
            viewport.0,
            None,
            &paint_dirty_set,
            &removed,
            &[],
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diting_fonts::font_book;
    use crate::{
        compute_styles_timed, compute_styles_timed_within, layout_collect_geometry, layout_solve,
        layout_solve_rooted,
    };
    use diting_css::{CssMediaType, parse_stylesheet_full};
    use diting_dom::ShadowRootMode;
    use diting_dom::tree_sink::parse_html;
    use diting_html5ever::LocalName;

    #[allow(clippy::too_many_arguments)]
    fn assert_matches_cold(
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
        let inc_styles: FxHashMap<NodeId, Arc<ComputedStyle>> = session
            .sync_styles(tree, rules, kf, None, &[], vp, css_key)
            .clone();
        let inc_out = session
            .sync_layout_incremental(tree, fonts, vp, img_cache, ImageDecodeMode::DimensionsOnly)
            .clone();

        let cold_styles = match session.within_root() {
            None => compute_styles_timed(tree, rules, kf, None, &[], vp, None),
            Some(r) => compute_styles_timed_within(tree, rules, kf, None, r, &[], vp),
        };
        let cold_solved = match session.within_root() {
            None => layout_solve(tree, &cold_styles, fonts, vp.0, vp.1, None, None),
            Some(r) => {
                layout_solve_rooted(tree, &cold_styles, fonts, vp.0, vp.1, None, None, Some(r))
            }
        };
        let (cold_rects, cold_order, cold_local, _) =
            layout_collect_geometry(tree, &cold_styles, fonts, &cold_solved, vp.0);

        assert_eq!(
            inc_styles.len(),
            cold_styles.len(),
            "[{label}] style count mismatch"
        );
        for (nid, cs) in &cold_styles {
            assert_eq!(
                inc_styles.get(nid).map(Arc::as_ref),
                Some(cs),
                "[{label}] ComputedStyle mismatch on {nid}"
            );
        }
        assert_eq!(
            inc_out.rects.len(),
            cold_rects.len(),
            "[{label}] rect count mismatch"
        );
        for (nid, r) in &cold_rects {
            assert_eq!(
                inc_out.rects.get(nid),
                Some(r),
                "[{label}] Rect mismatch on {nid}"
            );
        }
        assert_eq!(
            inc_out.paint_order, cold_order,
            "[{label}] paint_order mismatch"
        );
        assert_eq!(
            inc_out.local_geom.len(),
            cold_local.len(),
            "[{label}] local_geom count mismatch"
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
    fn persistent_session_matches_cold_across_toggles_dropdowns_children_oof_flex_grid_and_shadow()
    {
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <header id="hdr" class="hdr">
                <div class="badge">NEW</div>
            </header>
            <section id="app">
                <div id="toolbar" class="flex-bar">
                    <div id="btn1" class="btn">A</div>
                    <div id="btn2" class="btn">B</div>
                </div>
                <div id="menu-wrap">
                    <div id="dropdown" class="dropdown hidden">menu content</div>
                </div>
                <div id="grid-wrap" class="grid">
                    <div id="g1" class="cell">1</div>
                    <div id="g2" class="cell">2</div>
                </div>
                <ul id="todos" class="list">
                    <li id="t1" class="item">one</li>
                    <li id="t2" class="item">two</li>
                    <li id="t3" class="item">three</li>
                </ul>
                <div id="shost"></div>
            </section>
        </body></html>"#;
        let tree = parse_html(html);
        let vp = (800.0, 600.0);
        let css = r#"
            .hdr { position: relative; height: 40px; padding: 4px; }
            .badge { position: absolute; width: 32px; height: 16px; }
            .flex-bar { display: flex; gap: 8px; height: 36px; }
            .btn { width: 60px; height: 24px; color: rgb(10, 10, 10); }
            .btn.active { color: rgb(220, 20, 20); }
            .btn.wide { width: 120px; }
            .dropdown { height: 80px; width: 160px; }
            .dropdown.hidden { display: none; }
            .grid { display: grid; grid-template-columns: 100px 100px; gap: 6px; }
            .cell { height: 30px; }
            .cell.tall { height: 50px; }
            .list { margin: 0; padding: 0; }
            .item { height: 22px; color: rgb(30, 30, 30); }
            .item.done { color: rgb(140, 140, 140); }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut session = PersistentLayoutSession::new(None);

        // 0. Cold build (caches stay alive!).
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "cold",
        );
        assert!(
            session.live_taffy_cache_count() > 0,
            "PersistentLayoutSession must keep FlowTree caches alive after solve"
        );

        // 1. Clean frame: O(1) skip + zero dirty_visual_rects.
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "clean",
        );
        assert!(session.last_used_incremental_solve());
        assert!(session.output().dirty_visual_rects.is_empty());

        // 2. Paint-only toggle (color change): skips Taffy solve & emits dirty_visual_rects!
        let btn1 = tree.get_element_by_id("btn1").unwrap();
        tree.set_attribute_noted(btn1, "class", "btn active");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "paint-only",
        );
        assert!(session.last_used_incremental_solve());
        assert!(session.last_skipped_harvest());
        assert!(
            !session.output().dirty_visual_rects.is_empty(),
            "paint-only edit must emit dirty_visual_rects"
        );

        // 3. Flex item resize: incremental relayout + skips OOF harvest (#hdr badge is outside #toolbar!).
        let btn2 = tree.get_element_by_id("btn2").unwrap();
        tree.set_attribute_noted(btn2, "class", "btn wide");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "flex-resize",
        );
        assert!(session.last_used_incremental_solve());
        assert!(session.last_skipped_harvest());
        assert!(!session.output().dirty_visual_rects.is_empty());

        // 4. Dropdown `display: none -> block` then `block -> none`: incremental splice + exact match!
        let dd = tree.get_element_by_id("dropdown").unwrap();
        tree.set_attribute_noted(dd, "class", "dropdown");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "dropdown-open",
        );
        assert!(session.last_used_incremental_solve());
        assert!(session.last_skipped_harvest());
        assert!(session.output().rects.contains_key(&dd));

        tree.set_attribute_noted(dd, "class", "dropdown hidden");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "dropdown-close",
        );
        assert!(session.last_used_incremental_solve());
        assert!(!session.output().rects.contains_key(&dd));

        // 5. Grid cell height change: incremental relayout + exact match!
        let g1 = tree.get_element_by_id("g1").unwrap();
        tree.set_attribute_noted(g1, "class", "cell tall");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "grid-resize",
        );
        assert!(session.last_used_incremental_solve());

        // 6. Child add & remove in <ul>: incremental splice + slot recycling + exact match!
        let todos = tree.get_element_by_id("todos").unwrap();
        let t4 = tree.new_plain_html_element(LocalName::from("li"), false);
        tree.set_attribute_noted(t4, "class", "item");
        tree.append_child(todos, t4);
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "child-add",
        );
        assert!(session.last_used_incremental_solve());
        assert!(session.last_skipped_harvest());

        let t2 = tree.get_element_by_id("t2").unwrap();
        tree.remove(t2);
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "child-remove",
        );
        assert!(session.last_used_incremental_solve());
        assert!(!session.output().rects.contains_key(&t2));

        // 7. Shadow DOM attachment & mutation inside shadow tree matches cold bit-for-bit!
        let shost = tree.get_element_by_id("shost").unwrap();
        let sr = tree
            .attach_shadow_root(shost, ShadowRootMode::Open)
            .unwrap();
        let sdiv = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(sdiv, "style", "width:50px;height:20px");
        tree.append_child(sr, sdiv);
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "shadow-add",
        );

        // 8. Detached iframe subdocument session (`within_root: Some(...)`) matches cold bit-for-bit!
        let iframe_root = tree.new_plain_html_element(LocalName::from("html"), false);
        let iframe_body = tree.new_plain_html_element(LocalName::from("body"), false);
        let iframe_box = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(iframe_box, "class", "btn");
        tree.append_child(iframe_root, iframe_body);
        tree.append_child(iframe_body, iframe_box);
        tree.set_subdoc_root(iframe_root, true);

        let mut iframe_session = PersistentLayoutSession::new(Some(iframe_root));
        assert_matches_cold(
            &mut iframe_session,
            &tree,
            &rules,
            &kf,
            &fonts,
            (400.0, 300.0),
            &img_cache,
            Some(2),
            "iframe-cold",
        );
        tree.set_attribute_noted(iframe_box, "class", "btn wide");
        assert_matches_cold(
            &mut iframe_session,
            &tree,
            &rules,
            &kf,
            &fonts,
            (400.0, 300.0),
            &img_cache,
            Some(2),
            "iframe-resize",
        );
    }

    #[test]
    fn newssite_dropdown_oof_incremental_parity() {
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <header class="hdr">
                <div id="dd" class="dropdown">
                    <input id="toggle" type="checkbox" class="dropdown-toggle" />
                    <label class="dropdown-label">
                        <span>More</span>
                        <div class="animated-icon arrow-icon">
                            <span class="animated-icon-inner">
                                <span class="bar"></span>
                                <span class="bar"></span>
                            </span>
                        </div>
                    </label>
                    <ul id="dd-content" class="dropdown-content">
                        <li>Item A</li>
                        <li>Item B</li>
                    </ul>
                </div>
            </header>
            <main style="height:200px">Body</main>
        </body></html>"#;
        let tree = parse_html(html);
        let vp = (800.0, 600.0);
        let css = r#"
            .hdr { height: 56px; display: flex; align-items: center; }
            .dropdown { position: relative; display: flex; flex-direction: column; }
            .dropdown-toggle { position: absolute; width: 0; height: 0; }
            .dropdown-label { position: relative; display: flex; gap: 6px; padding: 4px 8px; }
            .animated-icon { width: 16px; height: 16px; display: inline-block; }
            .animated-icon-inner { position: absolute; width: 16px; height: 16px; transform: rotate(0deg); }
            .bar { position: absolute; width: 10px; height: 2px; }
            .dropdown-content { position: absolute; top: 100%; left: -8px; display: none; flex-direction: column; width: 140px; }
            .dropdown-content.open { display: flex; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut session = PersistentLayoutSession::new(None);

        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "dd-cold",
        );
        let content = tree.get_element_by_id("dd-content").unwrap();
        tree.set_attribute_noted(content, "class", "dropdown-content open");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "dd-open",
        );
        assert!(
            session.last_used_incremental_solve(),
            "dropdown open must use incremental solve"
        );
        assert!(session.output().rects.contains_key(&content));

        tree.set_attribute_noted(content, "class", "dropdown-content");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "dd-close",
        );
        assert!(
            session.last_used_incremental_solve(),
            "dropdown close must use incremental solve"
        );
        assert!(!session.output().rects.contains_key(&content));
    }

    #[test]
    fn complex_dom_todomvc_incremental_parity() {
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <div class="shell">
                <aside class="tree-area">
                    <div class="tree-link"><span class="tree-ind"></span><span>Folder</span></div>
                    <div style="height:800px">Tall sidebar</div>
                </aside>
                <div class="todo-area">
                    <section id="app" class="todoapp">
                        <header><h1>todos</h1></header>
                        <main class="main">
                            <input class="toggle-all" type="checkbox" />
                            <label class="toggle-all-label"></label>
                            <ul id="list" class="todo-list">
                                <li id="li1"><div class="view"><input class="toggle" type="checkbox" /><label>Item 1</label><button class="destroy"></button></div></li>
                            </ul>
                        </main>
                        <footer id="ftr" class="footer">
                            <span id="cnt" class="todo-count">1 item left</span>
                            <ul class="filters"><li>All</li><li>Active</li></ul>
                            <button id="clr" class="clear-completed">Clear</button>
                        </footer>
                    </section>
                    <table class="meta-table"><tr><td>Static</td><td>Row</td></tr></table>
                </div>
            </div>
            <div class="popover-host"><div class="popover">Tip</div></div>
        </body></html>"#;
        let tree = parse_html(html);
        let vp = (1000.0, 600.0);
        let css = r#"
            .shell { display: grid; grid-template-columns: 200px 1fr; height: 400px; }
            .tree-area { overflow-y: scroll; height: 300px; }
            .tree-link { display: flex; }
            .tree-ind { float: left; width: 12px; height: 12px; }
            .todoapp { position: relative; width: 550px; }
            .todoapp h1 { position: absolute; top: -40px; width: 100%; }
            .main { position: relative; }
            .toggle-all { position: absolute; top: 0; left: 0; width: 1px; height: 1px; }
            .toggle-all-label { position: absolute; top: -30px; left: 0; width: 40px; height: 30px; }
            .todo-list { margin: 0; padding: 0; }
            .todo-list li { position: relative; height: 40px; }
            .toggle { position: absolute; top: 0; bottom: 0; width: 32px; height: 32px; margin: auto 0; }
            .destroy { display: none; position: absolute; top: 0; right: 10px; width: 30px; height: 30px; }
            .footer { height: 20px; padding: 10px 15px; }
            .footer::before { content: ""; position: absolute; right: 0; bottom: 0; left: 0; height: 50px; }
            .todo-count { float: left; }
            .filters { position: absolute; right: 0; left: 0; margin: 0; padding: 0; }
            .clear-completed { float: right; }
            .popover-host { height: 20px; }
            .popover { position: absolute; width: 80px; height: 20px; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut session = PersistentLayoutSession::new(None);

        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "cmpx-cold",
        );

        // Add item + update floated counter inside footer (lifts footer -> .todoapp!).
        let list = tree.get_element_by_id("list").unwrap();
        let li2 = tree.new_plain_html_element(LocalName::from("li"), false);
        let view2 = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(view2, "class", "view");
        let inp2 = tree.new_plain_html_element(LocalName::from("input"), false);
        tree.set_attribute_noted(inp2, "class", "toggle");
        tree.set_attribute_noted(inp2, "type", "checkbox");
        let lbl2 = tree.new_plain_html_element(LocalName::from("label"), false);
        tree.append_text(lbl2, "Item 2");
        tree.append_child(view2, inp2);
        tree.append_child(view2, lbl2);
        tree.append_child(li2, view2);
        tree.append_child(list, li2);
        let cnt = tree.get_element_by_id("cnt").unwrap();
        let mut detached = Vec::new();
        tree.set_element_text_single_borrow(cnt, "2 items left", &|_| false, true, &mut detached);
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "cmpx-add",
        );
        assert!(
            session.last_used_incremental_solve(),
            "Complex-DOM add must use incremental solve"
        );

        // Delete item + update floated counter.
        let li1 = tree.get_element_by_id("li1").unwrap();
        tree.remove(li1);
        tree.set_element_text_single_borrow(cnt, "1 item left", &|_| false, true, &mut detached);
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "cmpx-del",
        );
        assert!(
            session.last_used_incremental_solve(),
            "Complex-DOM delete must use incremental solve"
        );
    }

    #[test]
    fn external_icb_oof_shift_and_reparented_remove_fall_back_cleanly() {
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <div id="top" class="box">Top</div>
            <div class="anchor"><div id="pop" class="pop">Popover</div></div>
            <div id="cb" class="cb">
                <div id="inner"><div id="badge" class="badge">B</div></div>
            </div>
        </body></html>"#;
        let tree = parse_html(html);
        let vp = (600.0, 400.0);
        let css = r#"
            .box { height: 40px; }
            .box.tall { height: 120px; }
            .anchor { height: 20px; }
            .pop { position: absolute; width: 60px; height: 20px; }
            .cb { position: relative; height: 80px; }
            .badge { position: absolute; top: 4px; left: 4px; width: 12px; height: 12px; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut session = PersistentLayoutSession::new(None);

        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "oof-cold",
        );

        // Growing #top shifts .anchor below it -> external ICB OOF #pop moves -> cold fallback!
        let top = tree.get_element_by_id("top").unwrap();
        tree.set_attribute_noted(top, "class", "box tall");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "oof-shift",
        );
        assert!(
            !session.last_used_incremental_solve(),
            "shifting external ICB OOF must fall back"
        );

        // Removing #badge (non-static_pos OOF reparented from #inner -> #cb) leaves zero zombie box!
        let badge = tree.get_element_by_id("badge").unwrap();
        tree.remove(badge);
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "oof-rm",
        );
        assert!(!session.output().rects.contains_key(&badge));
    }

    #[test]
    fn todomvc_lit_complex_dom_shadow_incremental_parity() {
        // Simulate Speedometer 3 `TodoMVC-Lit-Complex-DOM` inside a detached
        // iframe root: 1,000 clean light-DOM decoy containers (2,000+ decoy
        // elements) plus `<todo-app>` -> `<todo-list>` -> nested `<todo-item>`
        // shadow roots and a `<slot>` footer projecting a slotted light child.
        let mut decoys = String::new();
        for i in 0..1000 {
            decoys.push_str(&format!(
                "<div class=\"decoy\"><span class=\"dlbl\">D{i}</span></div>"
            ));
        }
        let tree = parse_html("<!DOCTYPE html><html><body></body></html>");
        let iframe_html = parse_html(&format!(
            "<!DOCTYPE html><html><body style=\"margin:0\">\
             <div class=\"decoys\">{decoys}</div>\
             <div id=\"app-host\"></div>\
             </body></html>"
        ));
        // Build the detached iframe subtree inside `tree` (mirrors fabricated iframe DOM).
        let _ = iframe_html;
        let iframe_root = tree.new_plain_html_element(LocalName::from("html"), false);
        let iframe_body = tree.new_plain_html_element(LocalName::from("body"), false);
        tree.set_attribute_noted(iframe_body, "style", "margin:0");
        tree.append_child(iframe_root, iframe_body);

        let decoy_wrap = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(decoy_wrap, "class", "decoys");
        tree.append_child(iframe_body, decoy_wrap);
        for i in 0..600 {
            let d = tree.new_plain_html_element(LocalName::from("div"), false);
            tree.set_attribute_noted(d, "class", "decoy");
            let sp = tree.new_plain_html_element(LocalName::from("span"), false);
            tree.set_attribute_noted(sp, "class", "dlbl");
            tree.append_text(sp, &format!("D{i}"));
            tree.append_child(d, sp);
            tree.append_child(decoy_wrap, d);
        }

        let todo_app = tree.new_plain_html_element(LocalName::from("todo-app"), false);
        tree.set_attribute_noted(todo_app, "class", "todo-app");
        tree.append_child(iframe_body, todo_app);
        let app_sr = tree
            .attach_shadow_root(todo_app, ShadowRootMode::Open)
            .expect("attach todo-app shadow");
        let section = tree.new_plain_html_element(LocalName::from("section"), false);
        tree.set_attribute_noted(section, "class", "todoapp");
        tree.append_child(app_sr, section);

        let todo_list_host = tree.new_plain_html_element(LocalName::from("todo-list"), false);
        tree.append_child(section, todo_list_host);
        let list_sr = tree
            .attach_shadow_root(todo_list_host, ShadowRootMode::Open)
            .expect("attach todo-list shadow");
        let ul = tree.new_plain_html_element(LocalName::from("ul"), false);
        tree.set_attribute_noted(ul, "class", "todo-list");
        tree.append_child(list_sr, ul);

        let footer_host = tree.new_plain_html_element(LocalName::from("todo-footer"), false);
        tree.set_attribute_noted(footer_host, "class", "todo-footer");
        let slotted_count = tree.new_plain_html_element(LocalName::from("span"), false);
        tree.set_attribute_noted(slotted_count, "class", "count-badge");
        tree.append_text(slotted_count, "2 left");
        tree.append_child(footer_host, slotted_count);
        tree.append_child(section, footer_host);
        let footer_sr = tree
            .attach_shadow_root(footer_host, ShadowRootMode::Open)
            .expect("attach todo-footer shadow");
        let footer_box = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(footer_box, "class", "footer-inner");
        let slot_el = tree.new_plain_html_element(LocalName::from("slot"), false);
        let fallback = tree.new_plain_html_element(LocalName::from("span"), false);
        tree.append_text(fallback, "0 left");
        tree.append_child(slot_el, fallback);
        tree.append_child(footer_box, slot_el);
        tree.append_child(footer_sr, footer_box);

        let make_todo_item = |tree: &DomTree, label: &str| -> (NodeId, NodeId) {
            let item_host = tree.new_plain_html_element(LocalName::from("todo-item"), false);
            let sr = tree
                .attach_shadow_root(item_host, ShadowRootMode::Open)
                .expect("attach todo-item shadow");
            let li = tree.new_plain_html_element(LocalName::from("li"), false);
            tree.set_attribute_noted(li, "class", "item-row");
            let toggle = tree.new_plain_html_element(LocalName::from("input"), false);
            tree.set_attribute_noted(toggle, "type", "checkbox");
            tree.set_attribute_noted(toggle, "class", "toggle");
            let lbl = tree.new_plain_html_element(LocalName::from("label"), false);
            tree.set_attribute_noted(lbl, "class", "item-label");
            tree.append_text(lbl, label);
            let destroy = tree.new_plain_html_element(LocalName::from("button"), false);
            tree.set_attribute_noted(destroy, "class", "destroy");
            tree.append_child(li, toggle);
            tree.append_child(li, lbl);
            tree.append_child(li, destroy);
            tree.append_child(sr, li);
            (item_host, li)
        };

        let (item1, li1) = make_todo_item(&tree, "Todo 1");
        let (item2, li2) = make_todo_item(&tree, "Todo 2");
        tree.append_child(ul, item1);
        tree.append_child(ul, item2);

        let vp = (800.0, 600.0);
        let css = r#"
            .decoys { display: block; }
            .decoy { height: 12px; color: rgb(40, 40, 40); }
            .todo-app { display: block; width: 550px; }
            .todoapp { position: relative; display: block; }
            .todo-list { margin: 0; padding: 0; }
            .item-row { position: relative; height: 40px; color: rgb(20, 20, 20); }
            .item-row.completed { color: rgb(150, 150, 150); }
            .toggle { position: absolute; top: 4px; left: 4px; width: 24px; height: 24px; }
            .item-label { display: block; padding-left: 36px; }
            .destroy { display: none; position: absolute; top: 4px; right: 8px; width: 24px; height: 24px; }
            .footer-inner { padding: 8px; color: rgb(80, 80, 80); }
            .count-badge { font-weight: bold; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut session = PersistentLayoutSession::new(Some(iframe_root));

        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(42),
            "lit-cold",
        );

        // Step 1: Adding items (nested shadow hosts) + updating slotted light child.
        let mut added = Vec::new();
        for i in 3..=12 {
            let (ih, li) = make_todo_item(&tree, &format!("Todo {i}"));
            tree.append_child(ul, ih);
            added.push((ih, li));
        }
        let mut detached = Vec::new();
        tree.set_element_text_single_borrow(
            slotted_count,
            "12 left",
            &|_| false,
            true,
            &mut detached,
        );
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(42),
            "lit-add",
        );
        assert!(
            session.last_used_incremental_solve(),
            "Lit-Complex-DOM Adding items must use incremental solve"
        );
        assert!(
            session.style_tree().last_incremental_visited() < 150,
            "600+ clean decoy subtrees must be skipped in O(1), visited={}",
            session.style_tree().last_incremental_visited()
        );

        // Step 2: Completing items (toggling `.completed` inside nested shadow roots).
        tree.set_attribute_noted(li1, "class", "item-row completed");
        tree.set_attribute_noted(li2, "class", "item-row completed");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(42),
            "lit-complete",
        );
        assert!(
            session.last_used_incremental_solve(),
            "Lit-Complex-DOM Completing items must use incremental solve"
        );
        assert!(
            session.style_tree().last_incremental_visited() < 50,
            "Completing 2 shadow items must not visit clean decoys, visited={}",
            session.style_tree().last_incremental_visited()
        );

        // Step 3: Deleting items (removing nested shadow hosts + slotted fallback flip).
        for (ih, _) in added {
            tree.remove(ih);
        }
        tree.remove(slotted_count);
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(42),
            "lit-delete",
        );
        assert!(
            session.last_used_incremental_solve(),
            "Lit-Complex-DOM Deleting items must use incremental solve"
        );
        assert!(
            session.output().rects.contains_key(&fallback),
            "unassigned slot fallback must appear after removing slotted light child"
        );
        assert!(
            !session.output().rects.contains_key(&slotted_count),
            "removed slotted light child must have no zombie rect"
        );
    }

    #[test]
    fn subtree_collect_cache_skips_clean_flattened_and_pseudo_subtrees_parity() {
        let mut cards = String::new();
        for i in 0..80 {
            cards.push_str(&format!(
                "<article class=\"card\"><a class=\"lnk\"><span class=\"tag\">Tag {i}</span> Title {i}</a></article>"
            ));
        }
        let html = format!(
            "<!DOCTYPE html><html><body style=\"margin:0\">\
             <header class=\"hdr\">\
               <div class=\"dd\">\
                 <button class=\"btn\">Menu</button>\
                 <ul id=\"menu\" class=\"menu\"><li><a class=\"mlink\"><span>One</span></a></li><li><a class=\"mlink\"><span>Two</span></a></li></ul>\
               </div>\
             </header>\
             <main class=\"feed\">{cards}</main>\
             </body></html>"
        );
        let tree = parse_html(&html);
        let vp = (900.0, 700.0);
        let css = r#"
            .hdr { height: 48px; display: flex; }
            .dd { position: relative; }
            .btn::after { content: "v"; display: inline-block; width: 10px; height: 10px; }
            .menu { position: absolute; top: 48px; left: 0; display: none; width: 160px; }
            .menu.open { display: block; }
            .card { padding: 4px; }
            .card::before { content: "•"; display: inline-block; width: 8px; height: 8px; }
            .tag { font-weight: bold; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut session = PersistentLayoutSession::new(None);

        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(7),
            "news-cold",
        );
        assert!(
            !session.collect_cache.entries.is_empty(),
            "SubtreeCollectCache must populate entries even with flattened inlines and pseudos"
        );
        assert!(
            session.collect_cache.flattened_index_ready,
            "flattened reverse index must be ready"
        );

        let menu = tree.get_element_by_id("menu").unwrap();
        tree.set_attribute_noted(menu, "class", "menu open");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(7),
            "news-open",
        );
        assert!(
            session.last_used_incremental_solve(),
            "NewsSite dropdown open must use incremental solve"
        );
        // Verify O(pseudo_hosts) `style_overrides` matches full `SolvedGeometry::style_overrides`.
        let sparse_ov = session.style_overrides();
        let full_ov = session
            .solved_geometry()
            .unwrap()
            .style_overrides(session.styles());
        assert_eq!(sparse_ov.len(), full_ov.len());
        for (k, v) in &full_ov {
            assert_eq!(sparse_ov.get(k), Some(v));
        }

        // Verify cached pseudo_hits replay matches cold collect pseudo_hits bit-for-bit.
        let cold_styles = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);
        let cold_solved = layout_solve(&tree, &cold_styles, &fonts, vp.0, vp.1, None, None);
        let _ = layout_collect_geometry(&tree, &cold_styles, &fonts, &cold_solved, vp.0);
        let key_hits = |hits: Vec<crate::PseudoHit>| {
            hits.into_iter()
                .map(|h| (h.host, h.before, h.rect, h.paint_rank))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            key_hits(session.solved_geometry().unwrap().pseudo_hits()),
            key_hits(cold_solved.pseudo_hits()),
            "cached pseudo_hits must match cold collect bit-for-bit"
        );
    }

    #[test]
    fn svg_descendant_mutation_skips_taffy_and_fast_geom_matches_paint_collect() {
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <div style="padding:12px">
                <svg id="chart" viewBox="0 0 200 100" style="display:block;width:400px;height:200px;padding:10px;border:2px solid black">
                    <g id="grp" transform="translate(10, 5)">
                        <rect id="r1" x="4" y="6" width="30" height="20" />
                        <rect id="rrot" x="40" y="10" width="20" height="10" transform="rotate(30 50 15)" />
                        <circle id="c1" cx="80" cy="40" r="12" />
                        <line id="l1" x1="5" y1="50" x2="95" y2="80" />
                        <polygon id="poly" points="10,10 30,10 20,30" />
                        <path id="p1" d="M 10 20 L 60 20 L 60 70 Z" />
                        <text id="t1" x="15" y="45"><tspan id="ts1">Hi</tspan></text>
                    </g>
                </svg>
            </div>
        </body></html>"#;
        let tree = parse_html(html);
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full("", vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut session = PersistentLayoutSession::new(None);
        session.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(9));
        session.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );

        let svg_root = tree.get_element_by_id("chart").unwrap();
        let check_svg_parity = |session: &PersistentLayoutSession, tag: &str| {
            let cold_styles = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);
            let cold_solved = layout_solve(&tree, &cold_styles, &fonts, vp.0, vp.1, None, None);
            let (paint_rects, _, _, paint_local, _, _) = crate::layout_collect_with_images(
                &tree,
                &cold_styles,
                &fonts,
                &cold_solved,
                vp.0,
                None,
            );
            let &(svg_local_rect, svg_xf) = session.output().local_geom.get(&svg_root).unwrap();
            let fast = crate::compute_svg_descendant_geoms(
                &tree,
                &|nid| session.styles().get(&nid).map(Arc::as_ref),
                &fonts,
                svg_root,
                svg_local_rect,
                svg_xf,
                vp,
            );
            for id_str in ["grp", "r1", "rrot", "c1", "l1", "poly", "p1", "t1", "ts1"] {
                let nid = tree.get_element_by_id(id_str).unwrap();
                assert_eq!(
                    fast.rects.get(&nid),
                    paint_rects.get(&nid),
                    "[{tag}] SVG rect mismatch on #{id_str}"
                );
                assert_eq!(
                    fast.local_geom.get(&nid),
                    paint_local.get(&nid),
                    "[{tag}] SVG local_geom mismatch on #{id_str}"
                );
            }
        };

        check_svg_parity(&session, "svg-initial");

        // Mutate `<path d>`, `<rect x>`, and append a new `<rect>` strictly
        // inside `<g>` under `<svg>` (triggers `DIRTY_LAYOUT_SELF` + structural
        // change strictly inside the `<svg>` replaced leaf).
        let grp = tree.get_element_by_id("grp").unwrap();
        let p1 = tree.get_element_by_id("p1").unwrap();
        let r1 = tree.get_element_by_id("r1").unwrap();
        tree.set_attribute_noted(p1, "d", "M 20 10 L 140 10 L 140 90 Z");
        tree.set_attribute_noted(r1, "x", "18");
        let r2 = tree.new_plain_html_element(LocalName::from("rect"), false);
        tree.set_attribute_noted(r2, "id", "r2");
        tree.set_attribute_noted(r2, "x", "2");
        tree.set_attribute_noted(r2, "y", "2");
        tree.set_attribute_noted(r2, "width", "12");
        tree.set_attribute_noted(r2, "height", "8");
        tree.append_child(grp, r2);
        session.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(9));
        session.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );

        assert!(
            session.last_used_incremental_solve(),
            "SVG descendant mutation must hit incremental fast path"
        );
        assert!(
            session.last_skipped_harvest(),
            "SVG descendant mutation must skip Taffy solve & harvest"
        );
        assert!(
            session
                .output()
                .dirty_visual_rects
                .contains(session.output().rects.get(&svg_root).unwrap()),
            "SVG descendant mutation must report enclosing <svg> rect as visually dirty"
        );
        check_svg_parity(&session, "svg-mutated");
        // Verify newly appended `<rect id="r2">` inside `<svg>` is also matched.
        let &(svg_local_rect, svg_xf) = session.output().local_geom.get(&svg_root).unwrap();
        let fast = crate::compute_svg_descendant_geoms(
            &tree,
            &|nid| session.styles().get(&nid).map(Arc::as_ref),
            &fonts,
            svg_root,
            svg_local_rect,
            svg_xf,
            vp,
        );
        assert!(
            fast.rects.contains_key(&r2),
            "newly appended SVG child must have geometry"
        );
    }

    #[test]
    fn perf_and_parity_complex_dom_cold_and_newssite_9node_incremental() {
        // 1) 2,360-node Complex-DOM (mirrors TodoMVC-Lit-Complex-DOM: deeply
        //    nested layout containers, 600+ sidebar tree rows with floats &
        //    flattened inline spans + SVG icons, <todo-app> with shadow roots,
        //    static_pos OOFs, pseudos, and a meta table).
        let tree = parse_html("<!DOCTYPE html><html><body></body></html>");
        let iframe_root = tree.new_plain_html_element(LocalName::from("html"), false);
        let iframe_body = tree.new_plain_html_element(LocalName::from("body"), false);
        tree.set_attribute_noted(iframe_body, "style", "margin:0");
        tree.append_child(iframe_root, iframe_body);

        // Deep wrapper chain (depth 12) around shell, like Complex-DOM's layout frame.
        let mut host = iframe_body;
        for d in 0..10 {
            let wrap = tree.new_plain_html_element(LocalName::from("div"), false);
            tree.set_attribute_noted(wrap, "class", &format!("frame-layer l{d}"));
            tree.append_child(host, wrap);
            host = wrap;
        }
        let shell = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(shell, "class", "shell");
        tree.append_child(host, shell);

        let aside = tree.new_plain_html_element(LocalName::from("aside"), false);
        tree.set_attribute_noted(aside, "class", "tree-area");
        tree.append_child(shell, aside);
        // 500 sidebar tree rows × 4 elements each = 2,000 elements.
        for i in 0..500 {
            let row = tree.new_plain_html_element(LocalName::from("div"), false);
            tree.set_attribute_noted(row, "class", "tree-row");
            let ind = tree.new_plain_html_element(LocalName::from("span"), false);
            tree.set_attribute_noted(ind, "class", "tree-ind");
            let lnk = tree.new_plain_html_element(LocalName::from("a"), false);
            tree.set_attribute_noted(lnk, "class", "tree-link");
            let lbl = tree.new_plain_html_element(LocalName::from("span"), false);
            tree.set_attribute_noted(lbl, "class", "tree-lbl");
            tree.append_text(lbl, &format!("Folder item {i}"));
            tree.append_child(lnk, lbl);
            tree.append_child(row, ind);
            tree.append_child(row, lnk);
            tree.append_child(aside, row);
        }

        let main_col = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(main_col, "class", "todo-area");
        tree.append_child(shell, main_col);

        let todo_app = tree.new_plain_html_element(LocalName::from("section"), false);
        tree.set_attribute_noted(todo_app, "class", "todoapp");
        tree.append_child(main_col, todo_app);
        let hdr = tree.new_plain_html_element(LocalName::from("header"), false);
        let h1 = tree.new_plain_html_element(LocalName::from("h1"), false);
        tree.append_text(h1, "todos");
        tree.append_child(hdr, h1);
        tree.append_child(todo_app, hdr);

        let main_el = tree.new_plain_html_element(LocalName::from("main"), false);
        tree.set_attribute_noted(main_el, "class", "main");
        tree.append_child(todo_app, main_el);
        let ul = tree.new_plain_html_element(LocalName::from("ul"), false);
        tree.set_attribute_noted(ul, "class", "todo-list");
        tree.append_child(main_el, ul);

        let mut todo_lis = Vec::new();
        for i in 0..40 {
            let li = tree.new_plain_html_element(LocalName::from("li"), false);
            tree.set_attribute_noted(li, "class", "todo-item");
            let view = tree.new_plain_html_element(LocalName::from("div"), false);
            tree.set_attribute_noted(view, "class", "view");
            let inp = tree.new_plain_html_element(LocalName::from("input"), false);
            tree.set_attribute_noted(inp, "type", "checkbox");
            tree.set_attribute_noted(inp, "class", "toggle");
            let lbl = tree.new_plain_html_element(LocalName::from("label"), false);
            tree.append_text(lbl, &format!("Something to do {i}"));
            let btn = tree.new_plain_html_element(LocalName::from("button"), false);
            tree.set_attribute_noted(btn, "class", "destroy");
            tree.append_child(view, inp);
            tree.append_child(view, lbl);
            tree.append_child(view, btn);
            tree.append_child(li, view);
            tree.append_child(ul, li);
            todo_lis.push(li);
        }

        let footer = tree.new_plain_html_element(LocalName::from("footer"), false);
        tree.set_attribute_noted(footer, "class", "footer");
        let cnt = tree.new_plain_html_element(LocalName::from("span"), false);
        tree.set_attribute_noted(cnt, "class", "todo-count");
        tree.append_text(cnt, "40 items left");
        let filters = tree.new_plain_html_element(LocalName::from("ul"), false);
        tree.set_attribute_noted(filters, "class", "filters");
        for f in ["All", "Active", "Completed"] {
            let fli = tree.new_plain_html_element(LocalName::from("li"), false);
            let fa = tree.new_plain_html_element(LocalName::from("a"), false);
            tree.append_text(fa, f);
            tree.append_child(fli, fa);
            tree.append_child(filters, fli);
        }
        let clr = tree.new_plain_html_element(LocalName::from("button"), false);
        tree.set_attribute_noted(clr, "class", "clear-completed hidden");
        tree.append_text(clr, "Clear completed");
        tree.append_child(footer, cnt);
        tree.append_child(footer, filters);
        tree.append_child(footer, clr);
        tree.append_child(todo_app, footer);

        // 13 static_pos OOF popovers/badges matching Complex-DOM (`static=13`).
        for i in 0..12 {
            let pop_host = tree.new_plain_html_element(LocalName::from("div"), false);
            tree.set_attribute_noted(pop_host, "class", "badge-host");
            let pop = tree.new_plain_html_element(LocalName::from("span"), false);
            tree.set_attribute_noted(pop, "class", "badge-oof");
            tree.append_text(pop, &format!("B{i}"));
            tree.append_child(pop_host, pop);
            tree.append_child(main_col, pop_host);
        }

        let vp = (1000.0, 600.0);
        let css = r#"
            .frame-layer { display: block; }
            .shell { display: grid; grid-template-columns: 240px 1fr; }
            .tree-area { overflow: hidden; height: 500px; }
            .tree-row { display: block; padding: 2px 4px; }
            .tree-ind { float: left; width: 10px; height: 10px; }
            .tree-link { display: inline; }
            .tree-lbl { display: inline; font-size: 13px; }
            .todo-area { display: block; padding: 8px; }
            .todoapp { position: relative; width: 550px; }
            .todoapp h1 { position: absolute; top: -40px; width: 100%; }
            .main { position: relative; }
            .todo-list { margin: 0; padding: 0; }
            .todo-item { position: relative; height: 40px; color: rgb(20, 20, 20); }
            .todo-item.completed { color: rgb(140, 140, 140); text-decoration: line-through; }
            .toggle { position: absolute; top: 0; bottom: 0; width: 32px; height: 32px; margin: auto 0; }
            .destroy { display: none; position: absolute; top: 0; right: 10px; width: 30px; height: 30px; }
            .footer { height: 20px; padding: 10px 15px; }
            .footer::before { content: ""; position: absolute; right: 0; bottom: 0; left: 0; height: 50px; }
            .todo-count { float: left; }
            .filters { position: absolute; right: 0; left: 0; margin: 0; padding: 0; }
            .clear-completed { float: right; }
            .clear-completed.hidden { display: none; }
            .badge-host { height: 18px; }
            .badge-oof { position: absolute; width: 30px; height: 14px; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();

        // Measure Cold Complex-DOM solve+collect (average over 5 fresh sessions,
        // with scrollbars hidden matching Speedometer iframe `vp_r=0`).
        let mut cold_total_us = 0u128;
        let mut last_rects = 0usize;
        let mut last_caches = 0usize;
        crate::with_scrollbars_hidden(true, || {
            for _ in 0..5 {
                let mut s = PersistentLayoutSession::new(Some(iframe_root));
                s.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(100));
                let t0 = std::time::Instant::now();
                s.sync_layout_incremental(
                    &tree,
                    &fonts,
                    vp,
                    &img_cache,
                    ImageDecodeMode::DimensionsOnly,
                );
                cold_total_us += t0.elapsed().as_micros();
                last_rects = s.output().rects.len();
                last_caches = s.live_taffy_cache_count();
            }
        });
        eprintln!(
            "[bench] complex-dom-cold avg={}us rects={} caches={}",
            cold_total_us / 5,
            last_rects,
            last_caches
        );

        // Verify parity + measure incremental CompletingAllItems on Complex-DOM.
        let mut session = PersistentLayoutSession::new(Some(iframe_root));
        crate::with_scrollbars_hidden(true, || {
            assert_matches_cold(
                &mut session,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(100),
                "bench-cmpx-cold",
            );
            // Toggle Clear Completed + update counter + mark 20 items completed.
            for &li in &todo_lis[..20] {
                tree.set_attribute_noted(li, "class", "todo-item completed");
            }
            tree.set_attribute_noted(clr, "class", "clear-completed");
            let mut detached = Vec::new();
            tree.set_element_text_single_borrow(
                cnt,
                "20 items left",
                &|_| false,
                true,
                &mut detached,
            );
            session.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(100));
            let t_inc = std::time::Instant::now();
            session.sync_layout_incremental(
                &tree,
                &fonts,
                vp,
                &img_cache,
                ImageDecodeMode::DimensionsOnly,
            );
            let cmpx_inc_us = t_inc.elapsed().as_micros();
            eprintln!(
                "[bench] complex-dom-inc-complete={}us inc={} skip_harvest={} dirty_rects={}",
                cmpx_inc_us,
                session.last_used_incremental_solve(),
                session.last_skipped_harvest(),
                session.output().dirty_visual_rects.len()
            );
            assert!(session.last_used_incremental_solve());
            // Full cold parity check after incremental update.
            assert_matches_cold(
                &mut session,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(100),
                "bench-cmpx-complete-parity",
            );
        });

        // 2) NewsSite-Nuxt 844-node DOM with 9-node dropdown toggle x 150.
        let mut cards = String::new();
        for i in 0..200 {
            cards.push_str(&format!(
                "<article class=\"card\"><div class=\"card-hd\"><a class=\"lnk\"><span class=\"tag\">Tag {i}</span> Headline {i}</a></div></article>"
            ));
        }
        let dd_items: String = (0..8)
            .map(|i| format!("<li class=\"dd-item\"><a class=\"dd-a\">Link {i}</a></li>"))
            .collect();
        let news_html = format!(
            "<!DOCTYPE html><html><body style=\"margin:0\">\
             <header class=\"hdr\">\
               <nav class=\"nav\">\
                 <div id=\"dd\" class=\"dropdown\">\
                   <input id=\"toggle\" type=\"checkbox\" class=\"dropdown-toggle\" />\
                   <label class=\"dropdown-label\">\
                     <span>More</span>\
                     <div class=\"animated-icon\"><span class=\"animated-icon-inner\"><span class=\"bar\"></span><span class=\"bar\"></span></span></div>\
                   </label>\
                   <ul id=\"dd-content\" class=\"dropdown-content\">{dd_items}</ul>\
                 </div>\
               </nav>\
             </header>\
             <main class=\"feed\">{cards}</main>\
             </body></html>"
        );
        let news_tree = parse_html(&news_html);
        let news_css = r#"
            .hdr { position: relative; z-index: 10; height: 56px; display: flex; align-items: center; }
            .nav { display: flex; }
            .dropdown { position: relative; display: flex; flex-direction: column; }
            .dropdown-toggle { position: absolute; width: 0; height: 0; }
            .dropdown-label { position: relative; display: flex; gap: 6px; padding: 4px 8px; }
            .animated-icon { width: 16px; height: 16px; display: inline-block; }
            .animated-icon-inner { position: absolute; width: 16px; height: 16px; }
            .bar { position: absolute; width: 10px; height: 2px; }
            .dropdown-content { position: absolute; top: 100%; left: -8px; display: none; flex-direction: column; width: 140px; }
            .dropdown-content.open { display: flex; }
            .dd-item { height: 24px; }
            .feed { display: block; padding: 12px; }
            .card { padding: 6px; margin-bottom: 4px; }
            .card::before { content: "•"; display: inline-block; width: 8px; height: 8px; }
            .tag { font-weight: bold; }
        "#;
        let (news_rules, news_kf, _) =
            parse_stylesheet_full(news_css, vp, CssMediaType::Screen, &Default::default());
        let mut news_sess = PersistentLayoutSession::new(None);
        crate::with_scrollbars_hidden(true, || {
            assert_matches_cold(
                &mut news_sess,
                &news_tree,
                &news_rules,
                &news_kf,
                &fonts,
                vp,
                &img_cache,
                Some(200),
                "news844-cold",
            );
            let dd_content = news_tree.get_element_by_id("dd-content").unwrap();
            let mut toggle_ly_us = 0u128;
            let iters = 100usize;
            for step in 0..iters {
                let cls = if step % 2 == 0 {
                    "dropdown-content open"
                } else {
                    "dropdown-content"
                };
                news_tree.set_attribute_noted(dd_content, "class", cls);
                news_sess.sync_styles(&news_tree, &news_rules, &news_kf, None, &[], vp, Some(200));
                let t0 = std::time::Instant::now();
                news_sess.sync_layout_incremental(
                    &news_tree,
                    &fonts,
                    vp,
                    &img_cache,
                    ImageDecodeMode::DimensionsOnly,
                );
                toggle_ly_us += t0.elapsed().as_micros();
                assert!(
                    news_sess.last_used_incremental_solve(),
                    "step {step} must stay incremental"
                );
            }
            eprintln!(
                "[bench] newssite-844-dropdown-toggle avg={}us ({} iters total={}us) rects={} caches={}",
                toggle_ly_us / iters as u128,
                iters,
                toggle_ly_us,
                news_sess.output().rects.len(),
                news_sess.live_taffy_cache_count()
            );
            // Verify exact bit-for-bit parity after 100 toggles (both open and closed!).
            news_tree.set_attribute_noted(dd_content, "class", "dropdown-content open");
            assert_matches_cold(
                &mut news_sess,
                &news_tree,
                &news_rules,
                &news_kf,
                &fonts,
                vp,
                &img_cache,
                Some(200),
                "news844-open-parity",
            );
            news_tree.set_attribute_noted(dd_content, "class", "dropdown-content");
            assert_matches_cold(
                &mut news_sess,
                &news_tree,
                &news_rules,
                &news_kf,
                &fonts,
                vp,
                &img_cache,
                Some(200),
                "news844-close-parity",
            );
        });

        // 3) Tall page with classic vertical scrollbar active (pre_check_viewport_vertical
        //    sets vp.right = 15.0 inside solve_pass): verify `last_vp_scrollbar` records
        //    the settled bar so dropdown toggles stay incremental and match cold bit-for-bit.
        let mut classic_sess = PersistentLayoutSession::new(None);
        assert_matches_cold(
            &mut classic_sess,
            &news_tree,
            &news_rules,
            &news_kf,
            &fonts,
            vp,
            &img_cache,
            Some(201),
            "news844-classic-vp-cold",
        );
        let dd_content = news_tree.get_element_by_id("dd-content").unwrap();
        for (idx, cls) in ["dropdown-content open", "dropdown-content"]
            .into_iter()
            .enumerate()
        {
            news_tree.set_attribute_noted(dd_content, "class", cls);
            assert_matches_cold(
                &mut classic_sess,
                &news_tree,
                &news_rules,
                &news_kf,
                &fonts,
                vp,
                &img_cache,
                Some(201),
                &format!("news844-classic-vp-toggle-{idx}"),
            );
            assert!(
                classic_sess.last_used_incremental_solve(),
                "tall page with active classic scrollbar must stay incremental on toggle {idx}"
            );
        }
    }
}
