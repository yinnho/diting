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

#[path = "incremental_solve_ext.rs"]
pub(crate) mod ext;

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use diting_css::{ComputedStyle, Overflow};
use diting_dom::tree::{DIRTY_LAYOUT_MASK, DomTree, NodeId};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::Rect;
use crate::element_build::build_element_with_flags;
use crate::image::PersistentImageCache;
use crate::incremental_solve_helpers::{
    ImgHydrateCtx, IncrementalStyleOverrides, OofToggleOp, PreservedChildStyle,
    collect_composed_subtree_elements, collect_dom_layout_dirty_nodes, compute_style_overrides,
    detect_oof_child_toggles, exceeds_mass_active_dirty_budget, find_icb_oof_insert_idx,
    hydrate_subtree_imgs, is_descendant_of_single, local_floats_overlap_later_bfc,
    mark_paint_dirty_taffy, mark_taffy_ancestors, node_is_incremental_safe,
    oof_slot_swaps_preserve_cb_order, partition_raw_dirty_nodes,
    propagate_transformed_subtree_doms, prune_nested_splice_roots, purge_taffy_subtree_side_maps,
    run_incremental_taffy_solve, snapshot_paint_dirty_xfs, splice_ancestry_isolated,
    taffy_ancestor_matches, validate_and_collect_splice_doms,
};
use crate::layout_collect::{SubtreeCollectCache, layout_collect_geometry_incremental_shared};
use crate::layout_solve::{ImageDecodeMode, SolvedGeometry, compute_baseline_shifts};
use crate::style_tree::{SharedStyleMap, StyleTree};
use crate::table::TableBuildMeta;
use crate::text::FontBook;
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

impl IncrementalLayoutOutput {
    /// Incrementally patch previously packed geometry maps in-place for the
    /// exact set of dirty / removed DOM nodes when no clean sibling shifted.
    pub fn patch_packed_maps(
        &self,
        dirty_doms: &[NodeId],
        removed_doms: &[NodeId],
        rmap: &mut HashMap<NodeId, [f32; 4]>,
        lmap: &mut HashMap<NodeId, ([f32; 4], [f32; 6])>,
    ) {
        for &id in removed_doms {
            if !self.rects.contains_key(&id) {
                rmap.remove(&id);
                lmap.remove(&id);
            }
        }
        for &id in dirty_doms {
            if let Some(r) = self.rects.get(&id) {
                rmap.insert(id, [r.x, r.y, r.width, r.height]);
            } else {
                rmap.remove(&id);
            }
            if let Some((lr, xf)) = self.local_geom.get(&id) {
                lmap.insert(id, ([lr.x, lr.y, lr.width, lr.height], *xf));
            } else {
                lmap.remove(&id);
            }
        }
    }
}

/// Persistent style + layout session retaining `StyleTree` (`Arc<ComputedStyle>`)
/// and a warm-cache `SolvedGeometry` (`FlowTree`) across frames.
pub struct PersistentLayoutSession {
    within_root: Option<NodeId>,
    pub(in crate::incremental_solve) style_tree: StyleTree,
    pub(in crate::incremental_solve) solved: Option<SolvedGeometry>,
    pub(in crate::incremental_solve) dom_to_taffy: FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    pub(in crate::incremental_solve) collect_cache: SubtreeCollectCache,
    pub(in crate::incremental_solve) output: IncrementalLayoutOutput,
    last_viewport: (f32, f32),
    last_style_rev: u64,
    last_layout_rev: u64,
    last_dom_tree_id: u64,
    last_can_incremental_solve: bool,
    pub(in crate::incremental_solve) last_vp_scrollbar: diting_css::UsedScrollbar,
    last_used_incremental_solve: bool,
    last_skipped_harvest: bool,
    pub(in crate::incremental_solve) last_size_changed: bool,
    pending_dirty_layout: Vec<NodeId>,
    pub(in crate::incremental_solve) pending_dirty_paint: Vec<NodeId>,
    pending_pure_live_checks: Vec<NodeId>,
    pending_removed: Vec<NodeId>,
    pub(in crate::incremental_solve) pending_structural_change: bool,
    pending_full_rebuild: bool,
    pub(in crate::incremental_solve) last_override_dirty_doms: Vec<NodeId>,
    pub(in crate::incremental_solve) last_override_removed_doms: Vec<NodeId>,
    cached_overrides: IncrementalStyleOverrides,
    #[cfg(test)]
    pub(in crate::incremental_solve) last_oof_simplified_tier: u8,
    #[cfg(test)]
    pub(in crate::incremental_solve) last_contained_boundary_used: bool,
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
            last_size_changed: true,
            pending_dirty_layout: Vec::new(),
            pending_dirty_paint: Vec::new(),
            pending_pure_live_checks: Vec::new(),
            pending_removed: Vec::new(),
            pending_structural_change: false,
            pending_full_rebuild: false,
            last_override_dirty_doms: Vec::new(),
            last_override_removed_doms: Vec::new(),
            cached_overrides: IncrementalStyleOverrides::default(),
            #[cfg(test)]
            last_oof_simplified_tier: 0,
            #[cfg(test)]
            last_contained_boundary_used: false,
        }
    }

    /// Release all persisted style, Taffy tree, cache, and geometry state,
    /// recycling bounded backing storage to avoid repeated `madvise` churn.
    pub fn clear(&mut self) {
        self.clear_keep_capacity();
    }

    /// Release persisted layout/Taffy/collect state while keeping `StyleTree`
    /// (`Arc<ComputedStyle>`) warm (used when only font/scrollbar layout inputs
    /// change and cascaded styles are unaffected).
    pub fn clear_layout_keep_styles(&mut self) {
        self.clear_layout_keep_styles_inner();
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
    pub fn last_size_changed(&self) -> bool {
        self.last_size_changed
    }
    pub fn last_css_key(&self) -> Option<u64> {
        self.style_tree.css_key
    }
    pub fn last_dirty_output_doms(&self) -> (&[NodeId], &[NodeId]) {
        (
            &self.last_override_dirty_doms,
            &self.last_override_removed_doms,
        )
    }
    pub fn cached_style_overrides(&self) -> &FxHashMap<NodeId, Arc<ComputedStyle>> {
        self.cached_overrides.as_map()
    }
    /// Incrementally synchronize the persisted sparse style-override map
    /// (`used_scrollbars` + `::before`/`::after` `overflow_extent`), avoiding
    /// O(all_pseudo_nodes) `ComputedStyle` cloning on incremental frames.
    pub fn sync_style_overrides(&mut self) -> &FxHashMap<NodeId, Arc<ComputedStyle>> {
        let revs = (
            self.style_tree.style_revision,
            self.style_tree.layout_revision,
        );
        self.cached_overrides.sync(
            self.solved.as_ref(),
            self.style_tree.styles(),
            self.style_tree.pseudo_nodes(),
            &self.dom_to_taffy,
            revs,
        );
        self.cached_overrides.as_map()
    }

    /// O(scrollbars + pseudo_hosts) sparse style overrides (classic scrollbar
    /// reservations and `::before`/`::after` overflow extents) without scanning
    /// the entire `node_map`.
    pub fn style_overrides(&self) -> FxHashMap<NodeId, Arc<ComputedStyle>> {
        compute_style_overrides(
            self.solved.as_ref(),
            self.style_tree.styles(),
            self.style_tree.pseudo_nodes(),
            &self.dom_to_taffy,
        )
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
        );
        self.absorb_style_tree_deltas();
        self.style_tree.styles()
    }

    /// Incrementally synchronize `StyleTree` against outer rules and per-ShadowRoot
    /// scoped stylesheets (`<style>` + `adoptedStyleSheets`), keeping outer styles
    /// isolated and clean ShadowRoots O(1).
    #[allow(clippy::too_many_arguments)]
    pub fn sync_styles_shadow_scoped(
        &mut self,
        tree: &DomTree,
        outer_rules: &[diting_css::ParsedRule],
        shadow_groups: &[crate::ShadowStyleGroup<'_>],
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        transitions: &[diting_css::CssTransition],
        viewport: (f32, f32),
        outer_css_key: Option<u64>,
    ) -> &SharedStyleMap {
        self.style_tree.recalc_incremental_shadow_scoped(
            tree,
            outer_rules,
            shadow_groups,
            keyframes,
            css_time,
            transitions,
            viewport,
            outer_css_key,
        );
        self.absorb_style_tree_deltas();
        self.style_tree.styles()
    }

    fn absorb_style_tree_deltas(&mut self) {
        if self.style_tree.full_rebuild_last_sync {
            self.pending_full_rebuild = true;
            self.pending_dirty_layout.clear();
            self.pending_dirty_paint.clear();
            self.pending_pure_live_checks.clear();
            self.pending_removed.clear();
        } else if !self.pending_full_rebuild {
            self.pending_dirty_layout
                .extend_from_slice(&self.style_tree.dirty_layout_nodes);
            self.pending_dirty_paint
                .extend_from_slice(&self.style_tree.dirty_paint_nodes);
            self.pending_pure_live_checks
                .extend_from_slice(&self.style_tree.pure_live_check_nodes);
            self.pending_removed
                .extend_from_slice(&self.style_tree.removed_nodes);
            self.pending_structural_change |= self.style_tree.structural_change;
            let cap = self.style_tree.styles().len().saturating_mul(2).max(256);
            if self.pending_dirty_layout.len() > cap || self.pending_removed.len() > cap {
                self.pending_full_rebuild = true;
                self.pending_dirty_layout.clear();
                self.pending_dirty_paint.clear();
                self.pending_pure_live_checks.clear();
                self.pending_removed.clear();
            }
        }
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
        self.last_override_dirty_doms.clear();
        self.last_override_removed_doms.clear();
        #[cfg(test)]
        {
            self.last_oof_simplified_tier = 0;
            self.last_contained_boundary_used = false;
        }

        // Case 0: completely clean — O(1) instant return.
        if same_frame_env
            && self.last_style_rev == style_rev
            && self.last_layout_rev == layout_rev
            && !any_dom_layout_dirty
            && !self.pending_full_rebuild
        {
            self.clear_pending_deltas();
            self.output.dirty_visual_rects.clear();
            self.last_used_incremental_solve = true;
            self.last_skipped_harvest = true;
            self.last_size_changed = false;
            return &self.output;
        }

        // Case 1: paint-only style change — skip Taffy layout completely!
        if same_frame_env
            && self.last_layout_rev == layout_rev
            && !any_dom_layout_dirty
            && !self.pending_full_rebuild
        {
            let paint_dirty_set: FxHashSet<NodeId> =
                self.pending_dirty_paint.iter().copied().collect();
            let solved_mut = self.solved.as_mut().expect("checked Some above");
            ext::contained::refresh_paint_dirty_text_colors(
                tree,
                self.style_tree.styles(),
                solved_mut,
                &self.dom_to_taffy,
                &paint_dirty_set,
            );
            let mut dirty_taffy: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
            mark_paint_dirty_taffy(
                tree,
                solved_mut,
                &self.dom_to_taffy,
                &paint_dirty_set,
                &mut dirty_taffy,
                Some(&mut self.last_override_dirty_doms),
                true,
            );
            self.collect_into_output(
                tree,
                fonts,
                viewport.0,
                Some(&dirty_taffy),
                &paint_dirty_set,
                &[],
                &[],
                Some(&[]),
                true,
            );
            self.cached_overrides.record_incremental(
                &self.last_override_dirty_doms,
                &self.last_override_removed_doms,
                false,
            );
            self.clear_pending_deltas();
            self.last_style_rev = style_rev;
            self.last_used_incremental_solve = true;
            self.last_skipped_harvest = true;
            self.last_size_changed = false;
            return &self.output;
        }

        // Case 2: try localized warm-cache incremental relayout on persistent FlowTree.
        if same_frame_env
            && self.last_can_incremental_solve
            && !self.pending_full_rebuild
            && let Some(rid) = root_id
            && let Some(skipped_harvest) = self.try_incremental_solve(
                tree,
                fonts,
                viewport,
                ImgHydrateCtx {
                    image_cache,
                    decode_mode,
                    network_bytes,
                    base_url,
                },
                rid,
                root_anchor,
            )
        {
            self.cached_overrides.record_incremental(
                &self.last_override_dirty_doms,
                &self.last_override_removed_doms,
                self.last_size_changed,
            );
            tree.clear_dirty_subtree(root_anchor, DIRTY_LAYOUT_MASK);
            self.clear_pending_deltas();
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
        self.cached_overrides.mark_full_resync();
        tree.clear_dirty_subtree(root_anchor, DIRTY_LAYOUT_MASK);
        self.clear_pending_deltas();
        self.last_dom_tree_id = dom_tree_id;
        self.last_viewport = viewport;
        self.last_style_rev = style_rev;
        self.last_layout_rev = layout_rev;
        self.last_used_incremental_solve = false;
        self.last_size_changed = true;
        self.last_skipped_harvest = self.solved.as_ref().is_none_or(|s| s.static_pos.is_empty());
        &self.output
    }

    #[inline]
    fn clear_pending_deltas(&mut self) {
        self.pending_dirty_layout.clear();
        self.pending_dirty_paint.clear();
        self.pending_pure_live_checks.clear();
        self.pending_removed.clear();
        self.pending_structural_change = false;
        self.pending_full_rebuild = false;
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::incremental_solve) fn collect_into_output(
        &mut self,
        tree: &DomTree,
        fonts: &FontBook,
        vp_w: f32,
        dirty_taffy: Option<&FxHashSet<diting_taffy::tree::NodeId>>,
        paint_dirty: &FxHashSet<NodeId>,
        removed: &[NodeId],
        newly_flattened: &[NodeId],
        candidate_stale_doms: Option<&[NodeId]>,
        propagate_transforms: bool,
    ) {
        let prev_xfs = if propagate_transforms {
            snapshot_paint_dirty_xfs(paint_dirty, &self.output.local_geom)
        } else {
            Vec::new()
        };
        let solved = self.solved.as_ref().expect("solved present");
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
            Some(&self.dom_to_taffy),
            &mut self.collect_cache,
            &mut self.output.rects,
            &mut self.output.paint_order,
            &mut self.output.local_geom,
            &mut self.output.dirty_visual_rects,
        );
        self.output.text_ink_extent = ink;
        if !prev_xfs.is_empty() {
            propagate_transformed_subtree_doms(
                &prev_xfs,
                solved,
                &self.dom_to_taffy,
                &self.collect_cache,
                &self.output.local_geom,
                &mut self.last_override_dirty_doms,
            );
        }
    }

    fn try_incremental_solve(
        &mut self,
        tree: &DomTree,
        fonts: &FontBook,
        viewport: (f32, f32),
        img_ctx: ImgHydrateCtx<'_>,
        root_id: NodeId,
        root_anchor: NodeId,
    ) -> Option<bool> {
        let styles = self.style_tree.styles();
        if styles.is_empty() {
            return None;
        }

        let solved = self.solved.as_ref().expect("checked Some");
        let mut raw_dirty_nodes: Vec<NodeId> = self.pending_dirty_layout.clone();
        let dirty_limit = styles.len().max(16);
        if exceeds_mass_active_dirty_budget(
            tree,
            styles,
            solved,
            &self.dom_to_taffy,
            &mut raw_dirty_nodes,
            dirty_limit,
            root_id,
        ) {
            return None;
        }

        // Gather all layout-dirty DOM nodes (accumulated StyleTree deltas + DOM dirty_bits).
        collect_dom_layout_dirty_nodes(tree, root_anchor, &mut raw_dirty_nodes);
        raw_dirty_nodes.retain(|n| styles.contains_key(n));
        raw_dirty_nodes.sort_unstable_by_key(|n| n.raw());
        raw_dirty_nodes.dedup();
        let mut pending_removed: Vec<NodeId> = self.pending_removed.clone();
        pending_removed.sort_unstable_by_key(|n| n.raw());
        pending_removed.dedup();
        pending_removed.retain(|n| !styles.contains_key(n));

        let style_dirty_layout_set: FxHashSet<NodeId> =
            self.pending_dirty_layout.iter().copied().collect();
        let (mut dirty_nodes, svg_visual_roots) = partition_raw_dirty_nodes(
            tree,
            styles,
            solved,
            &self.dom_to_taffy,
            &style_dirty_layout_set,
            &self.pending_pure_live_checks,
            raw_dirty_nodes,
            root_id,
        );
        ext::filter_noop_child_list_dirty(
            tree,
            styles,
            solved,
            &self.dom_to_taffy,
            &style_dirty_layout_set,
            &mut dirty_nodes,
            root_id,
        );

        // Fast path: all layout mutations occurred strictly inside existing
        // `<svg>` subtrees or already-hidden `display: none` subtrees (or were
        // spurious out-of-scope epoch bumps) with zero boxed nodes removed.
        if dirty_nodes.is_empty()
            && pending_removed
                .iter()
                .all(|r| !self.dom_to_taffy.contains_key(r) && !solved.flattened.contains_key(r))
        {
            let paint_dirty_set: FxHashSet<NodeId> =
                self.pending_dirty_paint.iter().copied().collect();
            let solved_mut = self.solved.as_mut().expect("checked Some");
            ext::contained::refresh_paint_dirty_text_colors(
                tree,
                self.style_tree.styles(),
                solved_mut,
                &self.dom_to_taffy,
                &paint_dirty_set,
            );
            let mut dirty_taffy: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
            mark_paint_dirty_taffy(
                tree,
                solved_mut,
                &self.dom_to_taffy,
                &paint_dirty_set,
                &mut dirty_taffy,
                Some(&mut self.last_override_dirty_doms),
                true,
            );
            self.last_override_removed_doms
                .extend_from_slice(&pending_removed);
            if dirty_taffy.is_empty() {
                self.output.dirty_visual_rects.clear();
                for &rm in &pending_removed {
                    self.output.rects.remove(&rm);
                    self.output.local_geom.remove(&rm);
                }
            } else {
                self.collect_into_output(
                    tree,
                    fonts,
                    viewport.0,
                    Some(&dirty_taffy),
                    &paint_dirty_set,
                    &pending_removed,
                    &[],
                    Some(&[]),
                    true,
                );
            }
            for svg_root in svg_visual_roots {
                if let Some(&r) = self.output.rects.get(&svg_root)
                    && (r.width > 0.0 || r.height > 0.0)
                {
                    self.output.dirty_visual_rects.push(r);
                }
            }
            self.last_size_changed = false;
            return Some(true);
        }

        if dirty_nodes.len().saturating_mul(4) > styles.len().max(16).saturating_mul(3) {
            return None;
        }
        let icb_node = solved.icb_node?;

        // Fast path: direct definite-inset OOF child toggle (`display: none <-> visible`
        // or React/Vue `appendChild`/`removeChild` under a clean CB parent) —
        // skips parent rebuild AND skips local `harvest_static_positions`.
        let oof_toggles = detect_oof_child_toggles(
            tree,
            styles,
            solved,
            &self.dom_to_taffy,
            icb_node,
            &dirty_nodes,
            &style_dirty_layout_set,
            &pending_removed,
            root_id,
        );

        // Fast path: Blink LayoutNG-style definite-size relayout boundary
        // (e.g. Perf-Dashboard `.chart-pane-header`, `.chart-pane-details`) —
        // solves and rounds ONLY the minimal contained subtree(s) in place
        // without invalidating ancestor or sibling Taffy caches. Runs before
        // `try_oof_simplified_layout` (while stopping at definite-inset OOFs)
        // so edits inside a contained child of an OOF (like `.chart-pane-details`
        // inside `.chart-pane-sidebar`) rebuild only that child instead of the
        // entire OOF container.
        if oof_toggles.is_none()
            && let Some(skipped_harvest) = ext::contained::try_contained_subtree_layout(
                self,
                tree,
                fonts,
                viewport,
                img_ctx,
                &dirty_nodes,
                &style_dirty_layout_set,
                &pending_removed,
                &svg_visual_roots,
                icb_node,
                root_id,
            )
        {
            return Some(skipped_harvest);
        }

        // Fast path: Blink LayoutNG OOF SimplifiedLayout for already-positioned
        // definite-inset `position: absolute | fixed` element(s) whose containing
        // block did not change (Tier 1A O(1) offset shift, Tier 1B in-place
        // style re-position, Tier 2 isolated OOF subtree relayout).
        if oof_toggles.is_none()
            && let Some(skipped_harvest) = ext::oof_simplified::try_oof_simplified_layout(
                self,
                tree,
                fonts,
                viewport,
                img_ctx,
                &dirty_nodes,
                &pending_removed,
                &svg_visual_roots,
                icb_node,
                root_id,
            )
        {
            return Some(skipped_harvest);
        }
        let styles = self.style_tree.styles();
        let solved = self.solved.as_ref().expect("checked Some");

        enum SplicePlan {
            Replace {
                sr_dom: NodeId,
                old_tnid: diting_taffy::tree::NodeId,
                parent_tnid: diting_taffy::tree::NodeId,
                child_idx: usize,
                old_style: PreservedChildStyle,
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
        let mut external_oof_checks: Vec<ext::ExternalOofCheck> = Vec::new();
        let mut auto_scrollbar_ancs: Vec<NodeId> = Vec::new();
        let mut plans: Vec<SplicePlan> = Vec::new();
        let mut reparent_roots: Vec<NodeId> = Vec::new();
        let mut reparent_slot_swaps: Vec<(
            NodeId,
            diting_taffy::tree::NodeId,
            diting_taffy::tree::NodeId,
        )> = Vec::new();
        let mut removed_reparented_oofs: Vec<(
            diting_taffy::tree::NodeId,
            diting_taffy::tree::NodeId,
        )> = Vec::new();
        let mut new_icb_oofs: Vec<NodeId> = Vec::new();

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
            let mut splice_roots = ext::resolve_splice_roots_fast(
                tree,
                styles,
                solved,
                &self.dom_to_taffy,
                icb_node,
                &dirty_nodes,
                &style_dirty_layout_set,
                root_id,
                self.pending_structural_change,
            )?;
            if splice_roots.is_empty() {
                return None;
            }
            prune_nested_splice_roots(tree, &mut splice_roots, root_id);
            if dirty_nodes.len().saturating_mul(4) > styles.len().max(16) && splice_roots.len() > 16
            {
                return None;
            }

            let removed_set: FxHashSet<NodeId> = pending_removed.iter().copied().collect();

            ext::lift_static_pos_oofs_to_cb(
                tree,
                styles,
                solved,
                &self.dom_to_taffy,
                icb_node,
                &removed_set,
                root_id,
                &mut splice_roots,
            );

            // Per-splice-root isolation checks: no table ancestor, no external
            // float entering `sr`'s BFC, and no element scrollbar overlapping `sr`.
            // Direct ICB-parented fixed/absolute boxes sit outside flow/tables.
            for &sr in &splice_roots {
                let is_icb_direct = self
                    .dom_to_taffy
                    .get(&sr)
                    .is_some_and(|&t| solved.taffy_tree.parent(t) == Some(icb_node));
                if !is_icb_direct {
                    if !splice_ancestry_isolated(tree, styles, solved, sr, root_id) {
                        return None;
                    }
                    for &bar_dom in solved.used_scrollbars.keys() {
                        if bar_dom != root_id
                            && (bar_dom == sr
                                || is_descendant_of_single(tree, bar_dom, sr, root_id))
                        {
                            return None;
                        }
                    }
                }
            }
            auto_scrollbar_ancs = crate::scrollbars::collect_auto_scrollbar_ancestors(
                tree,
                styles,
                &splice_roots,
                root_id,
            );

            if !ext::check_and_prepare_static_pos_oofs(
                tree,
                styles,
                solved,
                &self.dom_to_taffy,
                icb_node,
                &splice_roots,
                &removed_set,
                root_id,
                &mut external_oof_checks,
                &mut verify_spliced_box_unchanged,
            ) {
                return None;
            }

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
                let old_style =
                    PreservedChildStyle::capture(solved.taffy_tree.style(old_tnid).ok()?);
                let &old_layout = solved.taffy_tree.layout(old_tnid).ok()?;
                let mut subtree_doms = Vec::new();
                if !ext::validate_and_collect_splice_doms_with_icb_oofs(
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
                    &mut new_icb_oofs,
                ) {
                    return None;
                }
                old_plan_tnids.insert(old_tnid);
                for &(oof_dom, old_oof_t, _) in &reparent_slot_swaps {
                    if !node_is_incremental_safe(tree, styles, oof_dom, root_id, None) {
                        return None;
                    }
                    old_plan_tnids.insert(old_oof_t);
                }
                plans.push(SplicePlan::Replace {
                    sr_dom: sr,
                    old_tnid,
                    parent_tnid,
                    child_idx,
                    old_style,
                    old_layout,
                    sr_own_style_dirty: style_dirty_layout_set.contains(&sr),
                    subtree_doms,
                });
            }
            if self.pending_structural_change
                && !oof_slot_swaps_preserve_cb_order(
                    tree,
                    styles,
                    solved,
                    root_id,
                    &reparent_slot_swaps,
                )
            {
                return None;
            }
            let (rm_oofs, rm_oof_tnids) = ext::collect_removed_reparented_oofs(
                styles,
                solved,
                &self.dom_to_taffy,
                &old_plan_tnids,
                &pending_removed,
                icb_node,
                root_id,
            )?;
            removed_reparented_oofs = rm_oofs;
            for &dom_id in &dirty_nodes {
                if let Some(&tnid) = self.dom_to_taffy.get(&dom_id)
                    && !taffy_ancestor_matches(&solved.taffy_tree, Some(tnid), |id| {
                        old_plan_tnids.contains(&id)
                    })
                {
                    return None;
                }
            }
            for &dom_id in &pending_removed {
                if let Some(&tnid) = self.dom_to_taffy.get(&dom_id)
                    && !taffy_ancestor_matches(&solved.taffy_tree, Some(tnid), |id| {
                        old_plan_tnids.contains(&id) || rm_oof_tnids.contains(&id)
                    })
                {
                    return None;
                }
            }
            reparent_roots = splice_roots;
            reparent_roots.extend(new_icb_oofs.iter().copied());
        }

        let all_oof_ops = !plans.is_empty()
            && reparent_slot_swaps.is_empty()
            && removed_reparented_oofs.is_empty()
            && new_icb_oofs.is_empty()
            && plans
                .iter()
                .all(|p| matches!(p, SplicePlan::OofHide { .. } | SplicePlan::OofShow { .. }));
        let all_oof_hide = all_oof_ops
            && plans
                .iter()
                .all(|p| matches!(p, SplicePlan::OofHide { .. }));
        let mut in_place_oof_ok = all_oof_ops;
        let mut in_place_oof_shows: Vec<(
            diting_taffy::tree::NodeId,
            diting_taffy::tree::NodeId,
            usize,
        )> = Vec::new();

        // Execute splices into the persistent `FlowTree` (with slot recycling!).
        let solved_mut = self.solved.as_mut().expect("checked Some");
        let mut dirty_taffy: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
        let mut new_tnids: Vec<(diting_taffy::tree::NodeId, diting_taffy::prelude::Layout)> =
            Vec::with_capacity(plans.len());
        let mut any_size_changed = false;
        let mut local_node_map: FxHashMap<diting_taffy::tree::NodeId, NodeId> =
            FxHashMap::default();
        let mut stale_cands: Vec<NodeId> = Vec::new();
        let mut newly_flattened: Vec<NodeId> = Vec::new();
        let mut affected_wrappers: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();

        // Purge side-map entries for any pre-existing reparented OOF subtrees
        // BEFORE building/merging fresh subtrees (keeping their Taffy nodes
        // alive as placeholders in `cb_tnid` until the post-harvest slot swap).
        for &(_, old_oof_tnid, _) in &reparent_slot_swaps {
            purge_taffy_subtree_side_maps(
                solved_mut,
                &mut self.dom_to_taffy,
                &mut self.collect_cache,
                &mut stale_cands,
                old_oof_tnid,
            );
        }
        // Purge and recycle any removed reparented OOF subtrees whose CB sat
        // outside `splice_roots` (e.g. `.filters` inside removed `<footer>`).
        for &(rm_oof_tnid, cb_tnid) in &removed_reparented_oofs {
            purge_taffy_subtree_side_maps(
                solved_mut,
                &mut self.dom_to_taffy,
                &mut self.collect_cache,
                &mut stale_cands,
                rm_oof_tnid,
            );
            solved_mut.taffy_tree.recycle_subtree(rm_oof_tnid);
            mark_taffy_ancestors(&solved_mut.taffy_tree, cb_tnid, &mut dirty_taffy);
        }

        for plan in plans {
            match plan {
                SplicePlan::OofHide {
                    d_dom,
                    old_tnid,
                    parent_tnid,
                    p_old_layout,
                } => {
                    purge_taffy_subtree_side_maps(
                        solved_mut,
                        &mut self.dom_to_taffy,
                        &mut self.collect_cache,
                        &mut stale_cands,
                        old_tnid,
                    );
                    let mut hidden_doms = Vec::new();
                    collect_composed_subtree_elements(tree, d_dom, &mut hidden_doms);
                    for dom_k in hidden_doms {
                        stale_cands.push(dom_k);
                        if let Some(old_kids) = solved_mut.flattened.remove(&dom_k) {
                            self.collect_cache.unregister_flattened(dom_k, &old_kids);
                        }
                        solved_mut.static_pos.remove(&dom_k);
                        solved_mut.collapsed_edges.remove(&dom_k);
                    }
                    if all_oof_ops {
                        solved_mut
                            .taffy_tree
                            .recycle_oof_subtree_preserving_caches(old_tnid);
                    } else {
                        solved_mut.taffy_tree.recycle_subtree(old_tnid);
                    }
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
                    let mut sub_node_map: FxHashMap<diting_taffy::tree::NodeId, NodeId> =
                        FxHashMap::default();
                    let mut sub_flattened: FxHashMap<NodeId, Vec<diting_taffy::tree::NodeId>> =
                        FxHashMap::default();
                    let mut sub_run_wrappers: FxHashSet<diting_taffy::tree::NodeId> =
                        FxHashSet::default();
                    let mut sub_table_meta = TableBuildMeta::default();

                    let sub_has_floats = subtree_doms
                        .iter()
                        .any(|d| styles.get(d).is_some_and(|s| s.float_side.is_some()));
                    hydrate_subtree_imgs(tree, &subtree_doms, viewport.0, img_ctx, solved_mut);
                    let new_tnid = build_element_with_flags(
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
                        sub_has_floats,
                    )?;
                    if !sub_table_meta.span_jobs.is_empty() {
                        solved_mut.taffy_tree.recycle_subtree(new_tnid);
                        return None;
                    }
                    let live_insert_idx = if parent_tnid == icb_node {
                        let icb_kids = solved_mut.taffy_tree.children_slice(icb_node);
                        find_icb_oof_insert_idx(
                            tree,
                            &solved_mut.node_map,
                            icb_kids,
                            d_dom,
                            root_id,
                        )
                        .unwrap_or(insert_idx)
                    } else {
                        insert_idx
                    };
                    if !ext::insert_oof_show_child(
                        &mut solved_mut.taffy_tree,
                        parent_tnid,
                        icb_node,
                        live_insert_idx,
                        new_tnid,
                        &mut in_place_oof_ok,
                        &mut in_place_oof_shows,
                    ) {
                        return None;
                    }
                    let (hf, hs, hc) = (
                        !solved_mut.flattened.is_empty(),
                        !solved_mut.static_pos.is_empty(),
                        !solved_mut.collapsed_edges.is_empty(),
                    );
                    for dom_k in subtree_doms {
                        stale_cands.push(dom_k);
                        if hf && let Some(k) = solved_mut.flattened.remove(&dom_k) {
                            self.collect_cache.unregister_flattened(dom_k, &k);
                        }
                        if hs {
                            solved_mut.static_pos.remove(&dom_k);
                        }
                        if hc {
                            solved_mut.collapsed_edges.remove(&dom_k);
                        }
                    }
                    solved_mut.has_any_table |= sub_table_meta.has_any_table;
                    solved_mut
                        .collapsed_edges
                        .extend(sub_table_meta.collapsed_edges);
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
                    old_style,
                    old_layout,
                    sr_own_style_dirty,
                    subtree_doms,
                } => {
                    text_src::reset();
                    let mut sub_node_map: FxHashMap<diting_taffy::tree::NodeId, NodeId> =
                        FxHashMap::default();
                    let mut sub_flattened: FxHashMap<NodeId, Vec<diting_taffy::tree::NodeId>> =
                        FxHashMap::default();
                    let mut sub_run_wrappers: FxHashSet<diting_taffy::tree::NodeId> =
                        FxHashSet::default();
                    let mut sub_table_meta = TableBuildMeta::default();

                    let sub_has_floats = subtree_doms
                        .iter()
                        .any(|d| styles.get(d).is_some_and(|s| s.float_side.is_some()));
                    hydrate_subtree_imgs(tree, &subtree_doms, viewport.0, img_ctx, solved_mut);
                    let new_tnid = build_element_with_flags(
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
                        sub_has_floats,
                    )?;
                    if !sub_table_meta.span_jobs.is_empty() {
                        solved_mut.taffy_tree.recycle_subtree(new_tnid);
                        return None;
                    }

                    if !sr_own_style_dirty {
                        let _ = solved_mut.taffy_tree.with_style_mut(new_tnid, |new_style| {
                            old_style.apply_to(new_style);
                        });
                    } else {
                        if let Some(parent_style) = solved_mut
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
                            .style(new_tnid)
                            .is_ok_and(|st| st.margin != old_style.margin)
                        {
                            any_size_changed = true;
                        }
                    }
                    if solved_mut.run_wrappers.contains(&parent_tnid) {
                        any_size_changed = true;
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
                    purge_taffy_subtree_side_maps(
                        solved_mut,
                        &mut self.dom_to_taffy,
                        &mut self.collect_cache,
                        &mut stale_cands,
                        old_tnid,
                    );
                    let (hf, hs, hc) = (
                        !solved_mut.flattened.is_empty(),
                        !solved_mut.static_pos.is_empty(),
                        !solved_mut.collapsed_edges.is_empty(),
                    );
                    for dom_k in subtree_doms {
                        stale_cands.push(dom_k);
                        if hf && let Some(k) = solved_mut.flattened.remove(&dom_k) {
                            self.collect_cache.unregister_flattened(dom_k, &k);
                        }
                        if hs {
                            solved_mut.static_pos.remove(&dom_k);
                        }
                        if hc {
                            solved_mut.collapsed_edges.remove(&dom_k);
                        }
                    }
                    solved_mut.has_any_table |= sub_table_meta.has_any_table;
                    solved_mut
                        .collapsed_edges
                        .extend(sub_table_meta.collapsed_edges);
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
                    if !delta_src.is_empty() {
                        let old_text_src = Rc::make_mut(&mut solved_mut.text_src);
                        for (&t, segs) in delta_src.iter() {
                            old_text_src.insert(t, Arc::clone(segs));
                        }
                    }

                    mark_taffy_ancestors(&solved_mut.taffy_tree, new_tnid, &mut dirty_taffy);
                    new_tnids.push((new_tnid, old_layout));
                }
            }
        }
        for &rm in &pending_removed {
            stale_cands.push(rm);
            if let Some(old_kids) = solved_mut.flattened.remove(&rm) {
                self.collect_cache.unregister_flattened(rm, &old_kids);
            }
            solved_mut.static_pos.remove(&rm);
            solved_mut.collapsed_edges.remove(&rm);
        }

        // Pure `OofHide` removes only non-static_pos OOF children: no remaining
        // box can change size or position, so skip Taffy solve completely!
        let mut ran_local_harvest = false;
        if !all_oof_hide {
            ran_local_harvest = run_incremental_taffy_solve(
                tree,
                styles,
                fonts,
                solved_mut,
                &self.dom_to_taffy,
                &local_node_map,
                &reparent_slot_swaps,
                &new_icb_oofs,
                &reparent_roots,
                &in_place_oof_shows,
                icb_node,
                root_id,
                viewport,
                &mut dirty_taffy,
            )?;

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
        }

        // Verify any strict `overflow: auto` ancestor (e.g. TipTap `#editor`)
        // kept its exact scrollbar posture after the incremental splice.
        if !crate::scrollbars::verify_auto_ancestors_unchanged(
            solved_mut,
            styles,
            &self.dom_to_taffy,
            &auto_scrollbar_ancs,
        ) {
            return None;
        }

        // Track whether any spliced box changed outer size or location (for O(dirty) overrides/pack).
        for &(new_tnid, old_l) in &new_tnids {
            let new_l = solved_mut.taffy_tree.layout(new_tnid).ok()?;
            if new_l.size != old_l.size || new_l.location != old_l.location {
                any_size_changed = true;
                if verify_spliced_box_unchanged {
                    return None;
                }
            }
        }
        // Verify disjoint external `static_pos` OOF parents did not resize or
        // drift unexpectedly, applying exact rigid/subpixel shifts in-place.
        if !all_oof_hide
            && !ext::verify_or_shift_external_oofs(
                tree,
                styles,
                solved_mut,
                &self.dom_to_taffy,
                icb_node,
                &external_oof_checks,
                &mut dirty_taffy,
                &mut any_size_changed,
            )
        {
            return None;
        }

        // Recompute baseline shifts strictly for affected inline run wrappers (O(dirty)).
        if solved_mut.run_wrappers.is_empty() {
            solved_mut.baseline_shifts.clear();
        } else if !all_oof_hide {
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

        let paint_dirty_set: FxHashSet<NodeId> = self.pending_dirty_paint.iter().copied().collect();
        ext::mark_ext_paint_dirty_and_collect_override_doms(
            solved_mut,
            &self.dom_to_taffy,
            &local_node_map,
            &paint_dirty_set,
            &newly_flattened,
            &mut dirty_taffy,
            &mut self.last_override_dirty_doms,
        );
        self.last_override_removed_doms
            .extend_from_slice(&pending_removed);
        self.last_override_removed_doms
            .extend_from_slice(&stale_cands);
        self.last_size_changed = any_size_changed;
        self.collect_into_output(
            tree,
            fonts,
            viewport.0,
            Some(&dirty_taffy),
            &paint_dirty_set,
            &pending_removed,
            &newly_flattened,
            Some(&stale_cands),
            !any_size_changed,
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diting_fonts::font_book;
    use crate::layout_solve::layout_solve_rooted_core;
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
            <div id="top-wrap"><div id="top" class="box">Top</div></div>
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

        // Growing #top by an exact integer (+80px) rigidly shifts .anchor and
        // external ICB static_pos OOF #pop incrementally, bit-for-bit identical to cold.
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
            "oof-shift-rigid",
        );
        assert!(
            session.last_used_incremental_solve(),
            "rigid integer shift of external ICB OOF must stay incremental"
        );
        assert!(
            session.last_skipped_harvest(),
            "rigid integer shift of external ICB OOF must skip static_pos harvest"
        );

        // Removing #badge (reparented from #inner -> #cb) recycles it incrementally with zero zombie box.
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
        assert!(
            session.last_used_incremental_solve(),
            "removing reparented OOF must stay incremental"
        );
        assert!(!session.output().rects.contains_key(&badge));

        // Fractional shift of #top (+0.4px) inside #top-wrap shifts disjoint
        // #pop incrementally with bit-exact subpixel rounding parity.
        tree.set_attribute_noted(top, "style", "height: 120.4px");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "oof-shift-fractional-exact",
        );
        assert!(
            session.last_used_incremental_solve(),
            "fractional shift of external ICB OOF in plain block must stay incremental"
        );

        // Fractional shift with a flex parent falls back cleanly to cold solve.
        let anchor = tree.query_selector(".anchor").unwrap().unwrap();
        tree.set_attribute_noted(anchor, "style", "display: flex; align-items: center;");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "oof-flex-anchor-setup",
        );
        tree.set_attribute_noted(top, "style", "height: 120.8px");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "oof-shift-flex-fractional-fallback",
        );
        assert!(
            !session.last_used_incremental_solve(),
            "fractional shift of external ICB OOF in flex parent must fall back"
        );
    }

    #[test]
    fn todomvc_angular_complex_dom_deleting_all_items_incremental_parity() {
        // Mirrors Speedometer 3.1 `TodoMVC-Angular-Complex-DOM` DeletingAllItems:
        // - 500 sidebar Complex-DOM rows + 12 external static_pos OOF badges BELOW .todoapp
        // - <app-todo-list> (*ngIf removes <main> + 100 <app-todo-item>s)
        // - <app-todo-footer> (*ngIf removes <footer> containing reparented static_pos <ul.filters>
        //   whose CB is <section.todoapp>!)
        let tree = parse_html("<!DOCTYPE html><html><body></body></html>");
        let iframe_root = tree.new_plain_html_element(LocalName::from("html"), false);
        let iframe_body = tree.new_plain_html_element(LocalName::from("body"), false);
        tree.set_attribute_noted(iframe_body, "style", "margin:0");
        tree.append_child(iframe_root, iframe_body);

        let shell = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(shell, "class", "shell");
        tree.append_child(iframe_body, shell);

        let aside = tree.new_plain_html_element(LocalName::from("aside"), false);
        tree.set_attribute_noted(aside, "class", "tree-area");
        tree.append_child(shell, aside);
        for i in 0..300 {
            let row = tree.new_plain_html_element(LocalName::from("div"), false);
            tree.set_attribute_noted(row, "class", "tree-row");
            let lbl = tree.new_plain_html_element(LocalName::from("span"), false);
            tree.append_text(lbl, &format!("Folder {i}"));
            tree.append_child(row, lbl);
            tree.append_child(aside, row);
        }

        let main_col = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(main_col, "class", "todo-area");
        tree.append_child(shell, main_col);

        let app_root = tree.new_plain_html_element(LocalName::from("app-root"), false);
        tree.append_child(main_col, app_root);
        let todo_app = tree.new_plain_html_element(LocalName::from("section"), false);
        tree.set_attribute_noted(todo_app, "class", "todoapp");
        tree.append_child(app_root, todo_app);

        let app_hdr = tree.new_plain_html_element(LocalName::from("app-todo-header"), false);
        let hdr = tree.new_plain_html_element(LocalName::from("header"), false);
        let h1 = tree.new_plain_html_element(LocalName::from("h1"), false);
        tree.append_text(h1, "todos");
        let new_todo = tree.new_plain_html_element(LocalName::from("input"), false);
        tree.set_attribute_noted(new_todo, "class", "new-todo");
        tree.append_child(hdr, h1);
        tree.append_child(hdr, new_todo);
        tree.append_child(app_hdr, hdr);
        tree.append_child(todo_app, app_hdr);

        let app_list = tree.new_plain_html_element(LocalName::from("app-todo-list"), false);
        tree.set_attribute_noted(app_list, "class", "ng-block");
        let main_el = tree.new_plain_html_element(LocalName::from("main"), false);
        tree.set_attribute_noted(main_el, "class", "main");
        let toggle_all = tree.new_plain_html_element(LocalName::from("input"), false);
        tree.set_attribute_noted(toggle_all, "class", "toggle-all");
        tree.set_attribute_noted(toggle_all, "type", "checkbox");
        let ul = tree.new_plain_html_element(LocalName::from("ul"), false);
        tree.set_attribute_noted(ul, "class", "todo-list");
        for i in 0..100 {
            let item = tree.new_plain_html_element(LocalName::from("app-todo-item"), false);
            let li = tree.new_plain_html_element(LocalName::from("li"), false);
            tree.set_attribute_noted(li, "class", "todo-item completed");
            let view = tree.new_plain_html_element(LocalName::from("div"), false);
            let inp = tree.new_plain_html_element(LocalName::from("input"), false);
            tree.set_attribute_noted(inp, "class", "toggle");
            tree.set_attribute_noted(inp, "type", "checkbox");
            let lbl = tree.new_plain_html_element(LocalName::from("label"), false);
            tree.append_text(lbl, &format!("Something to do {i}"));
            let btn = tree.new_plain_html_element(LocalName::from("button"), false);
            tree.set_attribute_noted(btn, "class", "destroy");
            tree.append_child(view, inp);
            tree.append_child(view, lbl);
            tree.append_child(view, btn);
            tree.append_child(li, view);
            tree.append_child(item, li);
            tree.append_child(ul, item);
        }
        tree.append_child(main_el, toggle_all);
        tree.append_child(main_el, ul);
        tree.append_child(app_list, main_el);
        tree.append_child(todo_app, app_list);

        let app_ftr = tree.new_plain_html_element(LocalName::from("app-todo-footer"), false);
        tree.set_attribute_noted(app_ftr, "class", "ng-block");
        let footer = tree.new_plain_html_element(LocalName::from("footer"), false);
        tree.set_attribute_noted(footer, "class", "footer");
        let cnt = tree.new_plain_html_element(LocalName::from("span"), false);
        tree.set_attribute_noted(cnt, "class", "todo-count");
        tree.append_text(cnt, "0 items left");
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
        tree.set_attribute_noted(clr, "class", "clear-completed");
        tree.append_text(clr, "Clear completed");
        tree.append_child(footer, cnt);
        tree.append_child(footer, filters);
        tree.append_child(footer, clr);
        tree.append_child(app_ftr, footer);
        tree.append_child(todo_app, app_ftr);

        // 12 external static_pos OOF badges BELOW .todoapp (shift up by ~4,000px on delete!).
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
            .shell { display: grid; grid-template-columns: 240px 1fr; }
            .tree-area { overflow: hidden; height: 500px; }
            .tree-row { display: block; height: 20px; }
            .todo-area { display: block; padding: 8px; }
            .ng-block { display: block; }
            .todoapp { position: relative; width: 550px; }
            .todoapp h1 { position: absolute; top: -40px; width: 100%; }
            .new-todo { box-sizing: border-box; width: 100%; height: 65px; padding: 16px; }
            .main { position: relative; }
            .toggle-all { position: absolute; top: 0; left: 0; width: 1px; height: 1px; }
            .todo-list { margin: 0; padding: 0; }
            .todo-item { position: relative; height: 40px; }
            .toggle { position: absolute; top: 0; bottom: 0; width: 32px; height: 32px; }
            .destroy { display: none; position: absolute; top: 0; right: 10px; width: 30px; height: 30px; }
            .footer { height: 20px; padding: 10px 15px; }
            .footer::before { content: ""; position: absolute; right: 0; bottom: 0; left: 0; height: 50px; }
            .todo-count { float: left; }
            .filters { position: absolute; right: 0; left: 0; margin: 0; padding: 0; }
            .clear-completed { float: right; }
            .badge-host { height: 18px; }
            .badge-oof { position: absolute; width: 30px; height: 14px; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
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
                Some(200),
                "angular-cmpx-cold",
            );

            // DeletingAllItems: Angular *ngIf removes <main> (with 100 items) AND
            // <footer> (with reparented static_pos <ul.filters>) while keeping
            // <app-todo-list> and <app-todo-footer> mounted.
            tree.remove(main_el);
            tree.remove(footer);

            assert_matches_cold(
                &mut session,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(200),
                "angular-cmpx-delete-all",
            );
            assert!(
                session.last_used_incremental_solve(),
                "Angular Complex-DOM DeletingAllItems must stay incremental (no inc=false bailout)"
            );
            assert!(!session.output().rects.contains_key(&filters));
            assert!(!session.output().rects.contains_key(&main_el));
        });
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
            session.collect_cache.has_entries(),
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

    #[test]
    fn wave2_incremental_parity_double_sync_scroll_canvas_oof_portal_and_overrides() {
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <header class="fixed-hdr">Header</header>
            <div id="scroller" class="scroller">
                <div id="card1" class="card">Card 1</div>
                <canvas id="chart" width="200" height="80"></canvas>
                <div id="hidden-box" class="hidden"><span id="hidden-txt">secret</span></div>
            </div>
            <div id="dd" class="dropdown">
                <input id="chk" type="checkbox" class="dd-toggle" />
                <label class="dd-lbl"><span class="ico"><span class="bar"></span></span>Menu</label>
                <ul id="dd-list" class="dd-list"><li>A</li><li>B</li></ul>
            </div>
            <div id="react-dd" class="dropdown">
                <button class="dd-btn">ReactMenu</button>
            </div>
            <div id="tip" class="tip">Tooltip</div>
        </body></html>"#;
        let css = r#"
            .fixed-hdr { position: fixed; top: 0; left: 0; width: 100%; height: 32px; }
            .scroller { overflow: auto; width: 300px; height: 200px; margin-top: 32px; }
            .card { height: 24px; }
            .card::before { content: "•"; display: inline-block; width: 6px; height: 6px; }
            .card.wide { height: 48px; }
            .hidden { display: none; }
            .dropdown { position: relative; display: flex; flex-direction: column; width: 140px; }
            .dd-toggle { position: absolute; width: 0; height: 0; }
            .dd-lbl { position: relative; display: flex; height: 24px; }
            .ico { width: 12px; height: 12px; display: inline-block; }
            .bar { position: absolute; width: 10px; height: 2px; }
            .dd-toggle:checked ~ .dd-lbl .bar { transform: rotate(45deg); }
            .dd-list { position: absolute; top: 100%; left: 0; width: 120px; display: none; flex-direction: column; }
            .dd-toggle:checked ~ .dd-list { display: flex; }
            .react-list { position: absolute; top: 100%; left: 0; width: 120px; display: flex; flex-direction: column; }
            .tip { position: fixed; top: 50px; left: 40px; width: 100px; height: 24px; }
            .tip.moved { left: 120px; }
            .portal-tip { position: fixed; top: 80px; left: 90px; width: 90px; height: 20px; }
        "#;
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::default();
        let tree = parse_html(html);
        let mut sess = PersistentLayoutSession::new(None);

        let check_overrides_eq = |s: &mut PersistentLayoutSession, tag: &str| {
            let inc = s.sync_style_overrides().clone();
            let fresh = s.style_overrides();
            assert_eq!(inc.len(), fresh.len(), "{tag}: overrides len mismatch");
            for (k, v) in &fresh {
                assert_eq!(inc.get(k), Some(v), "{tag}: override mismatch for {k:?}");
            }
        };

        crate::with_scrollbars_hidden(true, || {
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(900),
                "w2-cold",
            );
            check_overrides_eq(&mut sess, "w2-cold");

            // 1. Double sync_styles (simulating getComputedStyle before getBoundingClientRect)
            //    must NOT wipe pending_dirty_layout or trigger a cold fallback!
            let card1 = tree.get_element_by_id("card1").unwrap();
            tree.set_attribute_noted(card1, "class", "card wide");
            sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(900));
            // Second sync_styles is a clean no-op in StyleTree; pending delta must survive.
            sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(900));
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(900),
                "w2-double-sync-overflow-auto",
            );
            assert!(
                sess.last_used_incremental_solve(),
                "double sync_styles inside overflow:auto (suppressed bars) must stay incremental"
            );
            check_overrides_eq(&mut sess, "w2-double-sync");

            // 2. Mutation strictly inside display:none subtree stays incremental with 0 Taffy.
            let hidden_txt = tree.get_element_by_id("hidden-txt").unwrap();
            tree.append_text(hidden_txt, " updated");
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(900),
                "w2-display-none-mutation",
            );
            assert!(sess.last_used_incremental_solve());
            assert!(sess.last_skipped_harvest());
            check_overrides_eq(&mut sess, "w2-display-none");

            // 3. Definite-inset position:fixed tooltip move stays incremental!
            let tip = tree.get_element_by_id("tip").unwrap();
            tree.set_attribute_noted(tip, "class", "tip moved");
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(900),
                "w2-fixed-tip-move",
            );
            assert!(
                sess.last_used_incremental_solve(),
                "definite-inset position:fixed update must stay incremental"
            );
            check_overrides_eq(&mut sess, "w2-fixed-tip");

            // 4. NewsSite-Nuxt style checkbox live_checked toggle: hits OofShow/OofHide
            //    and skips harvest on both open and close!
            let chk = tree.get_element_by_id("chk").unwrap();
            tree.with_node_mut(chk, |n| n.set_live_checked(true));
            tree.note_live_change_for(chk);
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(900),
                "w2-checkbox-oof-open",
            );
            assert!(sess.last_used_incremental_solve());
            assert!(
                sess.last_skipped_harvest(),
                "checkbox :checked OOF dropdown open must skip harvest"
            );
            check_overrides_eq(&mut sess, "w2-checkbox-open");

            tree.with_node_mut(chk, |n| n.set_live_checked(false));
            tree.note_live_change_for(chk);
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(900),
                "w2-checkbox-oof-close",
            );
            assert!(sess.last_used_incremental_solve());
            assert!(sess.last_skipped_harvest());
            check_overrides_eq(&mut sess, "w2-checkbox-close");

            // 5. NewsSite-Next / React style appendChild + removeChild OOF dropdown toggle.
            let react_dd = tree.get_element_by_id("react-dd").unwrap();
            let mounted = tree.new_plain_html_element(LocalName::from("ul"), false);
            tree.set_attribute_noted(mounted, "class", "react-list");
            let li = tree.new_plain_html_element(LocalName::from("li"), false);
            tree.append_text(li, "Item 1");
            tree.append_child(mounted, li);
            tree.append_child(react_dd, mounted);
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(900),
                "w2-react-oof-mount",
            );
            assert!(sess.last_used_incremental_solve());
            assert!(
                sess.last_skipped_harvest(),
                "React appendChild OOF dropdown mount must skip harvest"
            );
            tree.remove(mounted);
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(900),
                "w2-react-oof-unmount",
            );
            assert!(sess.last_used_incremental_solve());
            assert!(sess.last_skipped_harvest());

            // 6. Body-level fixed portal tooltip mount/unmount with existing fixed header.
            let body = tree.query_selector("body").unwrap().unwrap();
            let portal = tree.new_plain_html_element(LocalName::from("div"), false);
            tree.set_attribute_noted(portal, "class", "portal-tip");
            tree.append_child(body, portal);
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(900),
                "w2-portal-mount",
            );
            assert!(sess.last_used_incremental_solve());
            assert!(sess.last_skipped_harvest());
            tree.remove(portal);
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(900),
                "w2-portal-unmount",
            );
            assert!(sess.last_used_incremental_solve());
            assert!(sess.last_skipped_harvest());

            // 7. Detached-iframe out-of-scope mutation must NOT trigger cold rebuild.
            let sub_tree = parse_html("<html><body><div id='outer'></div></body></html>");
            let sub_html = sub_tree.new_plain_html_element(LocalName::from("html"), false);
            let sub_body = sub_tree.new_plain_html_element(LocalName::from("body"), false);
            let sub_div = sub_tree.new_plain_html_element(LocalName::from("div"), false);
            sub_tree.append_child(sub_body, sub_div);
            sub_tree.append_child(sub_html, sub_body);
            sub_tree.set_subdoc_root(sub_html, true);
            let mut sub_sess = PersistentLayoutSession::new(Some(sub_html));
            sub_sess.sync_styles(&sub_tree, &rules, &kf, None, &[], vp, Some(901));
            sub_sess.sync_layout_incremental(
                &sub_tree,
                &fonts,
                vp,
                &img_cache,
                ImageDecodeMode::DimensionsOnly,
            );
            // Mutate an unrelated detached fragment (bumps within_structure_epoch).
            let other_frag = sub_tree.new_plain_html_element(LocalName::from("div"), false);
            let other_child = sub_tree.new_plain_html_element(LocalName::from("span"), false);
            sub_tree.append_child(other_frag, other_child);
            sub_sess.sync_styles(&sub_tree, &rules, &kf, None, &[], vp, Some(901));
            sub_sess.sync_layout_incremental(
                &sub_tree,
                &fonts,
                vp,
                &img_cache,
                ImageDecodeMode::DimensionsOnly,
            );
            assert!(
                sub_sess.last_used_incremental_solve(),
                "unrelated detached fragment mutation must not cause iframe cold layout fallback"
            );
        });
    }

    #[test]
    fn wave3_post_solve_static_pos_matches_pre_solve_and_incremental_exact() {
        let fonts = font_book();
        let vp = (800.0, 600.0);
        let css = r#"
            body { margin: 0; }
            .card { position: relative; padding: 12.5px 7.25px; width: 400px; }
            .view { display: block; padding: 4px 6px; }
            .toggle { position: absolute; top: 0; bottom: 0; width: 40px; height: 24px; margin: auto 0; }
            .prev-block { display: block; height: 28px; margin-bottom: 6px; border-bottom: 1px solid #ccc; }
            .pop { position: absolute; width: 120px; height: 30px; }
            .fx-cb { position: relative; transform: translate(10.5px, 3.25px); padding: 8px; }
            .fx-row { display: flex; justify-content: space-between; padding: 5.5px 9.25px; }
            .fx-oof { position: absolute; width: 50px; height: 20px; margin-left: 3px; margin-top: 2px; }
            .center-cb { position: relative; display: flex; justify-content: center; align-items: center; width: 200px; height: 100px; }
            .center-oof { position: absolute; width: 40px; height: 20px; align-self: center; }
        "#;
        let html = r#"<html><head></head><body>
            <div class="card" id="c1">
                <div class="view" id="v1">
                    <input class="toggle" id="tog1" type="checkbox">
                    <label id="lbl1">First todo</label>
                </div>
            </div>
            <div class="card" id="c2">
                <div class="view" id="v2">
                    <div class="prev-block">Header</div>
                    <div class="pop" id="pop1">Popover</div>
                </div>
            </div>
            <div class="fx-cb">
                <div class="fx-row">
                    <div>Item A</div>
                    <div class="fx-oof" id="fxo">Flex OOF</div>
                </div>
            </div>
            <div class="center-cb">
                <div class="center-oof" id="co">Centered</div>
            </div>
            <div id="shadow-footer-host"></div>
        </body></html>"#;
        let tree = parse_html(html);
        let host = tree.get_element_by_id("shadow-footer-host").unwrap();
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let style_el = tree.new_plain_html_element(LocalName::from("style"), false);
        tree.append_text(
            style_el,
            ":host { display: block; position: relative; padding: 10px 15px; height: 20px; }\
             .cnt { float: left; }\
             .filters { position: absolute; left: 0; right: 0; margin: 0; padding: 0; }",
        );
        tree.append_child(sr, style_el);
        let cnt = tree.new_plain_html_element(LocalName::from("span"), false);
        tree.set_attribute_noted(cnt, "class", "cnt");
        tree.append_text(cnt, "3 items left");
        tree.append_child(sr, cnt);
        let filters = tree.new_plain_html_element(LocalName::from("ul"), false);
        tree.set_attribute_noted(filters, "class", "filters");
        tree.append_text(filters, "All Active");
        tree.append_child(sr, filters);

        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let img_cache = PersistentImageCache::new();
        crate::with_scrollbars_hidden(true, || {
            let mut sess = PersistentLayoutSession::new(None);
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(1001),
                "w3-static-cold",
            );

            // Compare PostSolve static_pos directly against forced pre-reparent harvest on a pure PostSolve doc.
            let pure_html = r#"<html><head></head><body style="margin:0">
                <div class="card" id="pc1"><div class="view"><input class="toggle" id="ptog" type="checkbox"><label>Item</label></div></div>
                <div class="card" id="pc2"><div class="view"><div class="prev-block">Hdr</div><div class="pop" id="ppop">Pop</div></div></div>
                <div class="fx-cb"><div class="fx-row"><div>A</div><div class="fx-oof" id="pfx">Fx</div></div></div>
            </body></html>"#;
            let pure_tree = parse_html(pure_html);
            let pure_styles = compute_styles_timed(&pure_tree, &rules, &kf, None, &[], vp, None);
            let solved_fast =
                layout_solve(&pure_tree, &pure_styles, &fonts, vp.0, vp.1, None, None);
            let (rects_fast, _, _, _) =
                layout_collect_geometry(&pure_tree, &pure_styles, &fonts, &solved_fast, vp.0);

            // Force pre-reparent harvest on the exact same DOM by adding a centered flex OOF sibling.
            let body = pure_tree.query_selector("body").unwrap().unwrap();
            let c_cb = pure_tree.new_plain_html_element(LocalName::from("div"), false);
            pure_tree.set_attribute_noted(c_cb, "class", "center-cb");
            let c_oof = pure_tree.new_plain_html_element(LocalName::from("div"), false);
            pure_tree.set_attribute_noted(c_oof, "class", "center-oof");
            pure_tree.append_child(c_cb, c_oof);
            pure_tree.append_child(body, c_cb);
            let pure_styles2 = compute_styles_timed(&pure_tree, &rules, &kf, None, &[], vp, None);
            let solved_pre =
                layout_solve(&pure_tree, &pure_styles2, &fonts, vp.0, vp.1, None, None);
            let (rects_pre, _, _, _) =
                layout_collect_geometry(&pure_tree, &pure_styles2, &fonts, &solved_pre, vp.0);

            for id_str in ["ptog", "ppop", "pfx"] {
                let nid = pure_tree.get_element_by_id(id_str).unwrap();
                let rf = rects_fast[&nid];
                let rp = rects_pre[&nid];
                assert!(
                    (rf.x - rp.x).abs() <= 1e-4
                        && (rf.y - rp.y).abs() <= 1e-4
                        && (rf.width - rp.width).abs() <= 1e-4
                        && (rf.height - rp.height).abs() <= 1e-4,
                    "PostSolve static_pos mismatch on #{id_str}: fast={rf:?} vs pre={rp:?}"
                );
            }

            // Incremental edit inside #v1 (containing auto-inset .toggle) must stay incremental AND skip pre-harvest!
            let lbl1 = tree.get_element_by_id("lbl1").unwrap();
            let mut detached = Vec::new();
            tree.set_element_text_single_borrow(
                lbl1,
                "Updated todo text",
                &|_| false,
                true,
                &mut detached,
            );
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(1001),
                "w3-static-inc-v1",
            );
            assert!(sess.last_used_incremental_solve());
            assert!(sess.last_skipped_harvest());
        });
    }

    #[test]
    fn wave3_perf_dashboard_table_and_calc_incremental_parity() {
        let fonts = font_book();
        let vp = (900.0, 600.0);
        let host_css = "body { margin: 0; } .pane { width: 100%; height: 500px; } .details { width: calc(100% - 16px); height: calc(100% - 88px); }";
        let mut html = String::from(
            r#"<html><head></head><body>
            <div class="pane">
                <div class="chart-area">"#,
        );
        for i in 0..70 {
            html.push_str(&format!("<div class='pt'>p{i}</div>"));
        }
        html.push_str(
            r#"</div>
                <div class="details"><div id="status-host"></div></div>
            </div>
        </body></html>"#,
        );
        let tree = parse_html(&html);
        let host = tree.get_element_by_id("status-host").unwrap();
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let style_el = tree.new_plain_html_element(LocalName::from("style"), false);
        tree.append_text(
            style_el,
            "#status { display: block; text-align: center; }\
             #val { display: block; margin: 0; font-size: 16px; }\
             #rev { width: 100%; border-collapse: collapse; border-bottom: solid 1px #ccc; margin-top: 8px; }\
             #rev td { border-top: solid 1px #ccc; padding: 3px; font-size: 13px; }",
        );
        tree.append_child(sr, style_el);
        let status_div = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(status_div, "id", "status");
        let val_el = tree.new_plain_html_element(LocalName::from("h3"), false);
        tree.set_attribute_noted(val_el, "id", "val");
        tree.append_text(val_el, "12.34 ms");
        tree.append_child(status_div, val_el);
        tree.append_child(sr, status_div);
        let table = tree.new_plain_html_element(LocalName::from("table"), false);
        tree.set_attribute_noted(table, "id", "rev");
        tree.append_child(sr, table);

        let populate_rows = |t: &DomTree, tbl: NodeId, step: usize| {
            while let Some(c) = t.with_node(tbl, |n| n.first_child).flatten() {
                t.remove(c);
            }
            let tr0 = t.new_plain_html_element(LocalName::from("tr"), false);
            let td0 = t.new_plain_html_element(LocalName::from("td"), false);
            t.append_text(td0, "Build");
            let td1 = t.new_plain_html_element(LocalName::from("td"), false);
            t.set_attribute_noted(td1, "colspan", "2");
            t.append_text(td1, &format!("r{step} (2026-12-28)"));
            t.append_child(tr0, td0);
            t.append_child(tr0, td1);
            t.append_child(tbl, tr0);
            for r in 0..3 {
                let tr = t.new_plain_html_element(LocalName::from("tr"), false);
                for c in 0..3 {
                    let td = t.new_plain_html_element(LocalName::from("td"), false);
                    t.append_text(td, &format!("repo{r}-c{c}-{step}"));
                    t.append_child(tr, td);
                }
                t.append_child(tbl, tr);
            }
        };
        populate_rows(&tree, table, 0);

        let (rules, kf, _) =
            parse_stylesheet_full(host_css, vp, CssMediaType::Screen, &Default::default());
        let img_cache = PersistentImageCache::new();
        crate::with_scrollbars_hidden(true, || {
            let mut sess = PersistentLayoutSession::new(None);
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(1002),
                "w3-perf-table-cold",
            );
            let mut detached = Vec::new();
            for step in 1..=4 {
                tree.set_element_text_single_borrow(
                    val_el,
                    &format!("{}.{:02} ms", 12 + step, step * 7),
                    &|_| false,
                    true,
                    &mut detached,
                );
                populate_rows(&tree, table, step);
                assert_matches_cold(
                    &mut sess,
                    &tree,
                    &rules,
                    &kf,
                    &fonts,
                    vp,
                    &img_cache,
                    Some(1002),
                    &format!("w3-perf-table-step-{step}"),
                );
                assert!(
                    sess.last_used_incremental_solve(),
                    "Perf-Dashboard SelectingPoints table+calc update step {step} must stay incremental"
                );
            }
        });
    }

    #[test]
    fn wave3_perf_dashboard_fixed_table_and_shadow_icb_oof_show_parity() {
        let fonts = font_book();
        let vp = (900.0, 600.0);
        let css = r#"
            body { margin: 0; }
            table.dash { table-layout: fixed; width: 100%; height: 400px; border: 0; }
            .dash td { border: none; text-align: center; }
            .chart-host { display: block; position: relative; height: 120px; }
            .status-box { display: block; width: 100%; height: 24px; }
        "#;
        let html = r#"<html><head></head><body>
            <table class="dash">
                <tr>
                    <td><div class="chart-host" id="ch0"></div><div class="status-box" id="st0">ok 0</div></td>
                    <td><div class="chart-host" id="ch1"></div><div class="status-box" id="st1">ok 1</div></td>
                    <td><div class="chart-host" id="ch2"></div><div class="status-box" id="st2">ok 2</div></td>
                </tr>
            </table>
        </body></html>"#;
        let tree = parse_html(html);
        let hosts: Vec<NodeId> = (0..3)
            .map(|i| tree.get_element_by_id(&format!("ch{i}")).unwrap())
            .collect();
        let srs: Vec<NodeId> = hosts
            .iter()
            .map(|&h| tree.attach_shadow_root(h, ShadowRootMode::Open).unwrap())
            .collect();

        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let img_cache = PersistentImageCache::new();
        crate::with_scrollbars_hidden(true, || {
            let mut sess = PersistentLayoutSession::new(None);
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(1003),
                "w3-dash-cold",
            );

            // Append absolute <canvas> into each chart ShadowRoot in non-trivial order (2, 0, 1)
            // to prove composed pre-order ICB insertion matches cold paint_order bit-for-bit!
            for &idx in &[2usize, 0, 1] {
                let canvas = tree.new_plain_html_element(LocalName::from("canvas"), false);
                tree.set_attribute_noted(
                    canvas,
                    "style",
                    "display: block; position: absolute; left: 0px; top: 0px; width: 280px; height: 120px;",
                );
                tree.append_child(srs[idx], canvas);
                assert_matches_cold(
                    &mut sess,
                    &tree,
                    &rules,
                    &kf,
                    &fonts,
                    vp,
                    &img_cache,
                    Some(1003),
                    &format!("w3-dash-canvas-{idx}"),
                );
                assert!(
                    sess.last_used_incremental_solve(),
                    "shadow-root absolute canvas append {idx} must use incremental OofShow"
                );
            }

            // Mutating a cell interior inside the fixed-layout table must stay incremental.
            let st1 = tree.get_element_by_id("st1").unwrap();
            let mut detached = Vec::new();
            tree.set_element_text_single_borrow(
                st1,
                "updated +3.2%",
                &|_| false,
                true,
                &mut detached,
            );
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(1003),
                "w3-dash-cell-edit",
            );
            assert!(
                sess.last_used_incremental_solve(),
                "cell interior edit in table-layout:fixed definite-width table must stay incremental"
            );
        });
    }

    #[test]
    fn wave7_post_solve_expanded_flex_grid_slot_oof_matches_pre_solve_exact() {
        let fonts = font_book();
        let vp = (800.0, 400.0);
        let css = r#"
            body { margin: 0; }
            .cb { position: relative; width: 320px; padding: 10px 14px; }
            .fx-center { display: flex; justify-content: center; align-items: center; height: 90px; padding: 6px; }
            .fx-end-rev { display: flex; flex-direction: row-reverse; justify-content: flex-end; align-items: flex-end; height: 80px; }
            .fx-col { display: flex; flex-direction: column; justify-content: space-around; align-items: center; height: 100px; }
            .ta-center { text-align: center; padding: 8px; }
            .grid-box { display: grid; grid-template-columns: 1fr 1fr; justify-items: center; align-items: end; height: 84px; padding: 5px; }
            .fixed-hdr { position: fixed; top: 12px; left: 20px; width: 300px; height: 60px; }
            .hdr-inner { display: flex; align-items: center; justify-content: flex-end; height: 50px; padding: 4px; }
            .oof { position: absolute; width: 44px; height: 18px; }
            .oof-m { position: absolute; width: 40px; height: 20px; margin: auto 0; }
            .oof-pct { position: absolute; width: 36px; height: 16px; margin-left: 5%; margin-top: 2%; }
            .oof-self { position: absolute; width: 30px; height: 14px; align-self: flex-end; }
            .tall-spacer { height: 700px; }
        "#;
        let html = r#"<html><head></head><body>
            <div class="cb">
                <div class="fx-center"><div class="oof" id="o-fxc">A</div></div>
            </div>
            <div class="cb">
                <div class="fx-end-rev"><div class="oof-self" id="o-fxrev">B</div></div>
            </div>
            <div class="cb">
                <div class="fx-col"><div class="oof-m" id="o-fxcol">C</div></div>
            </div>
            <div class="cb">
                <div class="ta-center"><div class="oof" id="o-tac">D</div></div>
            </div>
            <div class="cb">
                <div class="grid-box"><div class="oof-pct" id="o-grid">E</div></div>
            </div>
            <div class="fixed-hdr">
                <div class="hdr-inner"><div class="oof" id="o-in-fixed">F</div></div>
            </div>
            <div class="cb" id="slot-host"><div class="oof" id="o-slotted">S</div></div>
            <div class="tall-spacer"></div>
        </body></html>"#;
        let tree = parse_html(html);
        let host = tree.get_element_by_id("slot-host").unwrap();
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let wrap = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(
            wrap,
            "style",
            "display: flex; justify-content: center; padding: 12px;",
        );
        let slot = tree.new_plain_html_element(LocalName::from("slot"), false);
        tree.append_child(wrap, slot);
        tree.append_child(sr, wrap);

        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let styles = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);

        // Verify plan_static_positions takes PostSolve (not NeedsPreSolve) on the whole tree.
        let root_id = tree.query_selector("html").unwrap().unwrap();
        let mut taffy_check = crate::flow_tree::FlowTree::new();
        let mut nm = FxHashMap::default();
        let mut fl = FxHashMap::default();
        let mut rw = FxHashSet::default();
        let mut tm = TableBuildMeta::default();
        let rn = build_element_with_flags(
            &tree,
            root_id,
            &styles,
            &HashMap::new(),
            &fonts,
            &mut taffy_check,
            &mut nm,
            &mut fl,
            &mut rw,
            &mut tm,
            false,
        )
        .unwrap();
        let icb = taffy_check
            .new_leaf(diting_taffy::prelude::Style {
                display: diting_taffy::prelude::Display::Block,
                size: diting_taffy::prelude::Size {
                    width: diting_taffy::prelude::Dimension::length(vp.0),
                    height: diting_taffy::prelude::Dimension::length(vp.1),
                },
                ..Default::default()
            })
            .unwrap();
        let _ = taffy_check.add_child(icb, rn);
        let plan = crate::solve_fixup::plan_static_positions(
            &tree,
            &styles,
            &taffy_check,
            &nm,
            &nm,
            None,
            icb,
        );
        assert!(
            matches!(plan, crate::solve_fixup::StaticHarvestPlan::PostSolve(ref v) if v.len() >= 7),
            "all expanded Flex/Grid/text-align/Slot/OOF-in-Fixed cases must plan as PostSolve"
        );

        // Compare PostSolve directly against forced NeedsPreSolve (`harvest_needs_static_into`)
        // including vertical scrollbar overflow (`with_scrollbars_hidden(false, ...)`).
        crate::with_scrollbars_hidden(false, || {
            let solved_fast = layout_solve(&tree, &styles, &fonts, vp.0, vp.1, None, None);
            let (rects_fast, _, _, _) =
                layout_collect_geometry(&tree, &styles, &fonts, &solved_fast, vp.0);

            // Force NeedsPreSolve by appending one calc-margin OOF sibling at the end of body.
            let body = tree.query_selector("body").unwrap().unwrap();
            let force_cb = tree.new_plain_html_element(LocalName::from("div"), false);
            tree.set_attribute_noted(force_cb, "style", "position: relative; width: 100px;");
            let force_wrap = tree.new_plain_html_element(LocalName::from("div"), false);
            tree.set_attribute_noted(force_wrap, "style", "writing-mode: vertical-rl;");
            let force_oof = tree.new_plain_html_element(LocalName::from("div"), false);
            tree.set_attribute_noted(
                force_oof,
                "style",
                "position: absolute; width: 10px; height: 10px;",
            );
            tree.append_child(force_wrap, force_oof);
            tree.append_child(force_cb, force_wrap);
            tree.append_child(body, force_cb);
            let styles2 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);
            let solved_pre = layout_solve(&tree, &styles2, &fonts, vp.0, vp.1, None, None);
            let (rects_pre, _, _, _) =
                layout_collect_geometry(&tree, &styles2, &fonts, &solved_pre, vp.0);

            for id_str in [
                "o-fxc",
                "o-fxrev",
                "o-fxcol",
                "o-tac",
                "o-grid",
                "o-in-fixed",
                "o-slotted",
            ] {
                let nid = tree.get_element_by_id(id_str).unwrap();
                let rf = rects_fast[&nid];
                let rp = rects_pre[&nid];
                assert!(
                    (rf.x - rp.x).abs() <= 1e-4
                        && (rf.y - rp.y).abs() <= 1e-4
                        && (rf.width - rp.width).abs() <= 1e-4
                        && (rf.height - rp.height).abs() <= 1e-4,
                    "PostSolve mismatch on #{id_str}: fast={rf:?} vs pre={rp:?}"
                );
            }
        });
    }

    #[test]
    fn wave7_incremental_img_card_edit_and_comment_nodes_stay_incremental_exact() {
        let fonts = font_book();
        let vp = (800.0, 600.0);
        // 1x1 valid PNG data URL for DimensionsOnly image cache resolution.
        let png_1x1 = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let css = r#"
            body { margin: 0; }
            .feed { display: flex; flex-direction: column; gap: 8px; padding: 8px; }
            .card { position: relative; display: flex; gap: 12px; padding: 8px; }
            .thumb { width: 120px; height: 80px; }
            .title { font-size: 16px; }
            .todo-list { list-style: none; padding: 0; margin: 0; }
            .todo-list li { position: relative; padding: 4px 8px; }
        "#;
        let html = format!(
            r#"<html><head></head><body>
                <div class="feed" id="feed">
                    <!--$-->
                    <article class="card" id="card1">
                        <!--lit-part-->
                        <img class="thumb" id="img1" src="{png_1x1}" width="120" height="80">
                        <span class="title" id="t1">Headline One</span>
                    </article>
                    <article class="card" id="card2">
                        <img class="thumb" id="img2" src="{png_1x1}" width="120" height="80">
                        <span class="title" id="t2">Headline Two</span>
                    </article>
                </div>
                <ul class="todo-list" id="list">
                    <!--lit-part-->
                    <li id="li1">Item 1</li>
                    <!--lit-part-->
                    <li id="li2">Item 2</li>
                    <li id="li3">Item 3</li>
                </ul>
            </body></html>"#
        );
        let tree = parse_html(&html);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let img_cache = PersistentImageCache::new();
        crate::with_scrollbars_hidden(true, || {
            let mut sess = PersistentLayoutSession::new(None);
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(7001),
                "w7-img-cold",
            );

            // Edit a card containing an <img> + comment sibling: must stay incremental!
            let card1 = tree.get_element_by_id("card1").unwrap();
            let extra = tree.new_plain_html_element(LocalName::from("span"), false);
            tree.append_text(extra, "Breaking");
            tree.append_child(card1, extra);
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(7001),
                "w7-img-card-edit",
            );
            assert!(
                sess.last_used_incremental_solve(),
                "localized edit inside card with <img> must stay incremental"
            );

            // Insert a brand-new card with a fresh <img>: must stay incremental!
            let feed = tree.get_element_by_id("feed").unwrap();
            let card3 = tree.new_plain_html_element(LocalName::from("article"), false);
            tree.set_attribute_noted(card3, "class", "card");
            let img3 = tree.new_plain_html_element(LocalName::from("img"), false);
            tree.set_attribute_noted(img3, "class", "thumb");
            tree.set_attribute_noted(img3, "src", png_1x1);
            tree.set_attribute_noted(img3, "width", "120");
            tree.set_attribute_noted(img3, "height", "80");
            tree.append_child(card3, img3);
            let t3 = tree.new_plain_html_element(LocalName::from("span"), false);
            tree.set_attribute_noted(t3, "class", "title");
            tree.append_text(t3, "Headline Three");
            tree.append_child(card3, t3);
            tree.append_child(feed, card3);
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(7001),
                "w7-img-card-insert",
            );
            assert!(
                sess.last_used_incremental_solve(),
                "inserting a card with <img> must stay incremental"
            );
        });
    }

    #[test]
    fn p1_26_toggle_transform_backdrop_filter_reparents_oof_fixed_descendant() {
        let html = r#"<!doctype html><html><body style="margin:0">
            <div id="wrap" style="margin-top:80px;margin-left:60px;width:200px;height:200px;">
                <div id="fixed" style="position:fixed;top:10px;left:15px;width:40px;height:20px;"></div>
            </div>
        </body></html>"#;
        let tree = parse_html(html);
        let wrap = tree.get_element_by_id("wrap").unwrap();
        let fixed = tree.get_element_by_id("fixed").unwrap();
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full("", vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut sess = PersistentLayoutSession::new(None);

        let base_style = "margin-top:80px;margin-left:60px;width:200px;height:200px;";
        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(2601),
            "fixed-cold",
        );
        let r0 = sess.output().rects[&fixed];
        assert!(
            (r0.x - 15.0).abs() < 0.5 && (r0.y - 10.0).abs() < 0.5,
            "got {r0:?}"
        );

        // 1) Toggle `transform`: fixed descendant re-parents under `#wrap` (+ transform).
        tree.set_attribute_noted(
            wrap,
            "style",
            &format!("{base_style}transform:translateX(5px);"),
        );
        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(2601),
            "fixed-tf-on",
        );
        let r1 = sess.output().rects[&fixed];
        assert!(
            (r1.x - 80.0).abs() < 0.5 && (r1.y - 90.0).abs() < 0.5,
            "got {r1:?}"
        );

        tree.set_attribute_noted(wrap, "style", base_style);
        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(2601),
            "fixed-tf-off",
        );
        let r2 = sess.output().rects[&fixed];
        assert!(
            (r2.x - 15.0).abs() < 0.5 && (r2.y - 10.0).abs() < 0.5,
            "got {r2:?}"
        );

        // 2) Toggle `backdrop-filter`: fixed descendant re-parents under `#wrap`.
        tree.set_attribute_noted(
            wrap,
            "style",
            &format!("{base_style}backdrop-filter:blur(4px);"),
        );
        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(2601),
            "fixed-bd-on",
        );
        let r3 = sess.output().rects[&fixed];
        assert!(
            (r3.x - 75.0).abs() < 0.5 && (r3.y - 90.0).abs() < 0.5,
            "got {r3:?}"
        );

        tree.set_attribute_noted(wrap, "style", base_style);
        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(2601),
            "fixed-bd-off",
        );
        let r4 = sess.output().rects[&fixed];
        assert!(
            (r4.x - 15.0).abs() < 0.5 && (r4.y - 10.0).abs() < 0.5,
            "got {r4:?}"
        );

        // 3) Toggle `filter`: fixed descendant re-parents under `#wrap`.
        tree.set_attribute_noted(wrap, "style", &format!("{base_style}filter:blur(2px);"));
        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(2601),
            "fixed-flt-on",
        );
        let r5 = sess.output().rects[&fixed];
        assert!(
            (r5.x - 75.0).abs() < 0.5 && (r5.y - 90.0).abs() < 0.5,
            "got {r5:?}"
        );

        tree.set_attribute_noted(wrap, "style", base_style);
        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(2601),
            "fixed-flt-off",
        );
        let r6 = sess.output().rects[&fixed];
        assert!(
            (r6.x - 15.0).abs() < 0.5 && (r6.y - 10.0).abs() < 0.5,
            "got {r6:?}"
        );
    }

    #[test]
    fn p1_26_transform_and_origin_change_updates_descendants_in_patch_packed_maps() {
        let html = r#"<!doctype html><html><body style="margin:0">
            <div id="parent" style="width:100px;height:100px;transform:translateX(10px);">
                <div id="child" style="width:40px;height:20px;"><span id="inline">hi</span></div>
            </div>
        </body></html>"#;
        let tree = parse_html(html);
        let parent = tree.get_element_by_id("parent").unwrap();
        let child = tree.get_element_by_id("child").unwrap();
        let inline = tree.get_element_by_id("inline").unwrap();
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full("", vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut sess = PersistentLayoutSession::new(None);

        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(2602));
        sess.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );
        let mut rmap: HashMap<NodeId, [f32; 4]> = sess
            .output()
            .rects
            .iter()
            .map(|(&k, r)| (k, [r.x, r.y, r.width, r.height]))
            .collect();
        let mut lmap: HashMap<NodeId, ([f32; 4], [f32; 6])> = sess
            .output()
            .local_geom
            .iter()
            .map(|(&k, &(r, xf))| (k, ([r.x, r.y, r.width, r.height], xf)))
            .collect();
        assert!((rmap[&child][0] - 10.0).abs() < 0.5);

        let patch_and_assert = |sess: &PersistentLayoutSession,
                                rmap: &mut HashMap<NodeId, [f32; 4]>,
                                lmap: &mut HashMap<NodeId, ([f32; 4], [f32; 6])>,
                                label: &str| {
            let (dirty_doms, removed_doms) = sess.last_dirty_output_doms();
            sess.output()
                .patch_packed_maps(dirty_doms, removed_doms, rmap, lmap);
            for (name, id) in [("parent", parent), ("child", child), ("inline", inline)] {
                let want = sess.output().rects[&id];
                assert_eq!(
                    rmap[&id],
                    [want.x, want.y, want.width, want.height],
                    "[{label}] stale packed rect for {name}"
                );
            }
            let (want_lr, want_xf) = sess.output().local_geom[&child];
            assert_eq!(
                lmap[&child],
                (
                    [want_lr.x, want_lr.y, want_lr.width, want_lr.height],
                    want_xf
                ),
                "[{label}] stale packed local_geom for child"
            );
        };

        // Paint-only transform change: must propagate to child + flattened inline in packed maps.
        tree.set_attribute_noted(
            parent,
            "style",
            "width:100px;height:100px;transform:translateX(60px);",
        );
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(2602));
        sess.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );
        assert!(sess.last_used_incremental_solve());
        assert!(!sess.last_size_changed());
        patch_and_assert(&sess, &mut rmap, &mut lmap, "translate-60");
        assert!((rmap[&child][0] - 60.0).abs() < 0.5);
        assert!((rmap[&inline][0] - 60.0).abs() < 0.5);

        // Paint-only transform-origin change with scale(2): must propagate to descendants.
        tree.set_attribute_noted(
            parent,
            "style",
            "width:100px;height:100px;transform:scale(2);transform-origin:0 0;",
        );
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(2602));
        sess.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );
        assert!(sess.last_used_incremental_solve());
        patch_and_assert(&sess, &mut rmap, &mut lmap, "scale-origin-0");
        let child_x_origin0 = rmap[&child][0];

        tree.set_attribute_noted(
            parent,
            "style",
            "width:100px;height:100px;transform:scale(2);transform-origin:100% 100%;",
        );
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(2602));
        sess.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );
        assert!(sess.last_used_incremental_solve());
        patch_and_assert(&sess, &mut rmap, &mut lmap, "scale-origin-100");
        assert!(
            (rmap[&child][0] - child_x_origin0).abs() > 10.0,
            "transform-origin change must move descendant rect"
        );

        // Paint-only `transform: X -> none` under `will-change: transform`: stays paint-only and updates descendants!
        tree.set_attribute_noted(
            parent,
            "style",
            "width:100px;height:100px;will-change:transform;transform:translateX(40px);",
        );
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(2602));
        sess.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );
        rmap = sess
            .output()
            .rects
            .iter()
            .map(|(&k, r)| (k, [r.x, r.y, r.width, r.height]))
            .collect();
        lmap = sess
            .output()
            .local_geom
            .iter()
            .map(|(&k, &(r, xf))| (k, ([r.x, r.y, r.width, r.height], xf)))
            .collect();
        assert!((rmap[&child][0] - 40.0).abs() < 0.5);

        tree.set_attribute_noted(
            parent,
            "style",
            "width:100px;height:100px;will-change:transform;transform:none;",
        );
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(2602));
        sess.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );
        assert!(sess.last_used_incremental_solve());
        assert!(!sess.last_size_changed());
        patch_and_assert(&sess, &mut rmap, &mut lmap, "will-change-tf-none");
        assert!(rmap[&child][0].abs() < 0.5);
    }

    #[test]
    fn p1_26_pseudo_before_transform_change_updates_pseudo_hit() {
        let html = r#"<!doctype html><html><body style="margin:0">
            <div id="host" class="a"></div>
            <div id="sib" style="width:40px;height:20px;color:red">s</div>
        </body></html>"#;
        let css = r#"
            #host { width: 100px; height: 40px; }
            #host::before { content: ""; display: block; width: 20px; height: 20px; }
            #host.a::before { transform: translateX(10px); }
            #host.b::before { transform: translateX(50px); }
        "#;
        let tree = parse_html(html);
        let host = tree.get_element_by_id("host").unwrap();
        let sib = tree.get_element_by_id("sib").unwrap();
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut sess = PersistentLayoutSession::new(None);

        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(2603),
            "pseudo-cold",
        );
        let hit0 = sess
            .solved_geometry()
            .unwrap()
            .pseudo_hits()
            .into_iter()
            .find(|h| h.host == host && h.before)
            .expect("before PseudoHit present");
        assert!((hit0.rect.x - 10.0).abs() < 0.5, "got {hit0:?}");

        // Paint-only transform change on `::before`: must invalidate TextLeaf::Pseudo in SubtreeCollectCache.
        tree.set_attribute_noted(host, "class", "b");
        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(2603),
            "pseudo-tf-50",
        );
        assert!(sess.last_used_incremental_solve());
        assert!(sess.last_skipped_harvest());
        let hit1 = sess
            .solved_geometry()
            .unwrap()
            .pseudo_hits()
            .into_iter()
            .find(|h| h.host == host && h.before)
            .expect("updated before PseudoHit present");
        assert!(
            (hit1.rect.x - 50.0).abs() < 0.5,
            "expected x=50, got {hit1:?}"
        );

        // Unrelated sibling paint edit: SubtreeCollectCache replay must keep x=50 (not stale 10).
        tree.set_attribute_noted(sib, "style", "width:40px;height:20px;color:blue");
        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(2603),
            "pseudo-sib-replay",
        );
        let hit2 = sess
            .solved_geometry()
            .unwrap()
            .pseudo_hits()
            .into_iter()
            .find(|h| h.host == host && h.before)
            .expect("replayed before PseudoHit present");
        assert!(
            (hit2.rect.x - 50.0).abs() < 0.5,
            "replayed x must stay 50, got {hit2:?}"
        );
    }

    #[test]
    fn p1_29_sync_style_overrides_retains_dirty_updates_across_clean_noop_frame() {
        let html = r#"<!doctype html><html><body style="margin:0">
            <div id="host" class="a"></div>
        </body></html>"#;
        let css = r#"
            #host { width: 100px; height: 40px; }
            #host::before { content: ""; display: block; width: 120px; height: 20px; color: rgb(1, 2, 3); }
            #host.b::before { color: rgb(200, 10, 20); }
        "#;
        let tree = parse_html(html);
        let host = tree.get_element_by_id("host").unwrap();
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut sess = PersistentLayoutSession::new(None);

        // Frame 0 (cold): warm cached_overrides.
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(2901));
        sess.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );
        let ov0 = sess.sync_style_overrides().clone();
        assert_eq!(
            ov0[&host]
                .pseudos
                .as_deref()
                .and_then(|p| p.before.as_ref())
                .and_then(|b| b.color),
            Some(diting_css::Color(1, 2, 3, 255))
        );

        // Frame 1 (dirty paint-only on pseudo host): intentionally SKIP `sync_style_overrides()`.
        tree.set_attribute_noted(host, "class", "b");
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(2901));
        sess.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );
        assert!(sess.last_used_incremental_solve());

        // Frame 2 (clean no-op): clears `last_dirty_output_doms()`, MUST NOT wipe pending overrides.
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(2901));
        sess.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );
        assert!(sess.last_dirty_output_doms().0.is_empty());

        // Now `sync_style_overrides()` must still apply Frame 1's update!
        let ov_after = sess.sync_style_overrides().clone();
        let fresh = sess.style_overrides();
        assert_eq!(ov_after.len(), fresh.len());
        assert_eq!(ov_after.get(&host), fresh.get(&host));
        assert_eq!(
            ov_after[&host]
                .pseudos
                .as_deref()
                .and_then(|p| p.before.as_ref())
                .and_then(|b| b.color),
            Some(diting_css::Color(200, 10, 20, 255))
        );
    }

    #[test]
    fn p1_30_pure_svg_descendant_attr_mutation_emits_dirty_visual_rects_without_style_dirty() {
        let html = r#"<!doctype html><html><body style="margin:0">
            <svg id="s" width="200" height="100" style="display:block">
                <path id="p" d="M 0 0 L 10 10" />
                <rect id="r" x="0" y="0" width="20" height="20" fill="red" />
            </svg>
        </body></html>"#;
        let tree = parse_html(html);
        let svg = tree.get_element_by_id("s").unwrap();
        let path = tree.get_element_by_id("p").unwrap();
        let rect = tree.get_element_by_id("r").unwrap();
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full("", vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut sess = PersistentLayoutSession::new(None);

        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(3001));
        sess.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );
        let style_rev0 = sess.style_tree().style_revision;
        let svg_rect = sess.output().rects[&svg];
        assert!(svg_rect.width > 0.0 && svg_rect.height > 0.0);

        // Pure `<path d="...">` mutation (no structural DOM edit!).
        let _ = tree.set_attribute_fast(path, "d", "M 0 0 L 80 40", false, false);
        assert_eq!(
            tree.dirty_bits(path) & diting_dom::tree::DIRTY_STYLE_MASK,
            0,
            "SVG `d` mutation must not stamp style dirty bits"
        );
        assert_ne!(
            tree.dirty_bits(path) & diting_dom::tree::DIRTY_LAYOUT_SELF,
            0,
            "SVG `d` mutation must stamp DIRTY_LAYOUT_SELF for repaint"
        );
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(3001));
        assert_eq!(sess.style_tree().style_revision, style_rev0);
        sess.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );
        assert!(sess.last_used_incremental_solve());
        assert!(sess.last_skipped_harvest());
        assert!(
            sess.output().dirty_visual_rects.contains(&svg_rect),
            "pure SVG `<path d>` edit must emit enclosing <svg> dirty_visual_rect"
        );

        // Pure `<rect fill="...">` mutation must also emit enclosing <svg> dirty_visual_rect.
        let _ = tree.set_attribute_fast(rect, "fill", "blue", false, false);
        assert_eq!(
            tree.dirty_bits(rect) & diting_dom::tree::DIRTY_STYLE_MASK,
            0
        );
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(3001));
        assert_eq!(sess.style_tree().style_revision, style_rev0);
        sess.sync_layout_incremental(
            &tree,
            &fonts,
            vp,
            &img_cache,
            ImageDecodeMode::DimensionsOnly,
        );
        assert!(sess.last_used_incremental_solve());
        assert!(sess.last_skipped_harvest());
        assert!(
            sess.output().dirty_visual_rects.contains(&svg_rect),
            "pure SVG `<rect fill>` edit must emit enclosing <svg> dirty_visual_rect"
        );
    }

    #[test]
    fn perf_dashboard_shadow_root_new_icb_oof_canvas_stays_incremental() {
        let mut pad = String::new();
        for i in 0..24 {
            pad.push_str(&format!("<div style=\"height:10px\">row {i}</div>"));
        }
        let html = format!(
            r#"<!doctype html><html><body style="margin:0">
            <div id="grid" style="display:block;width:600px">
                <interactive-time-series-chart id="c1" style="display:block;width:300px;height:120px"></interactive-time-series-chart>
                <interactive-time-series-chart id="c2" style="display:block;width:300px;height:120px"></interactive-time-series-chart>
                {pad}
            </div>
        </body></html>"#
        );
        let tree = parse_html(&html);
        let c1 = tree.get_element_by_id("c1").unwrap();
        let c2 = tree.get_element_by_id("c2").unwrap();
        let sr1 = tree.attach_shadow_root(c1, ShadowRootMode::Open).unwrap();
        let sr2 = tree.attach_shadow_root(c2, ShadowRootMode::Open).unwrap();
        let d1 = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(d1, "style", "width:200px;height:40px");
        tree.append_child(sr1, d1);
        let d2 = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(d2, "style", "width:200px;height:40px");
        tree.append_child(sr2, d2);

        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full("", vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut sess = PersistentLayoutSession::new(None);

        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(3101),
            "init",
        );

        // Case 1 (Perf-Dashboard dirty=1): append definite-inset absolute <canvas> directly to sr1.
        let canvas1 = tree.new_plain_html_element(LocalName::from("canvas"), false);
        tree.set_attribute_noted(canvas1, "width", "220");
        tree.set_attribute_noted(canvas1, "height", "80");
        tree.set_attribute_noted(
            canvas1,
            "style",
            "display:block;position:absolute;left:0px;top:0px",
        );
        tree.append_child(sr1, canvas1);
        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(3101),
            "append-canvas1",
        );
        assert!(
            sess.last_used_incremental_solve(),
            "appending definite-inset ICB OOF <canvas> into ShadowRoot must stay incremental"
        );

        // Case 2 (Perf-Dashboard batch): append canvas2 into sr2 AND mutate sibling divs.
        let canvas2 = tree.new_plain_html_element(LocalName::from("canvas"), false);
        tree.set_attribute_noted(canvas2, "width", "180");
        tree.set_attribute_noted(canvas2, "height", "60");
        tree.set_attribute_noted(
            canvas2,
            "style",
            "display:block;position:absolute;left:12px;top:24px",
        );
        tree.append_child(sr2, canvas2);
        let extra = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.set_attribute_noted(extra, "style", "width:100px;height:20px");
        tree.append_child(sr2, extra);
        tree.set_attribute_noted(d1, "style", "width:210px;height:40px");
        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(3101),
            "batch-canvas2",
        );
        assert!(
            sess.last_used_incremental_solve(),
            "batch append of shadow-root ICB OOF <canvas> + sibling edits must stay incremental"
        );

        // Case 3: remove canvas1 from sr1 and verify exact cold parity.
        tree.remove(canvas1);
        assert_matches_cold(
            &mut sess,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(3101),
            "remove-canvas1",
        );
    }

    #[test]
    fn newssite_oof_in_place_preserves_ancestor_caches_and_matches_cold() {
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <div class="shell">
                <div class="flex-cb">
                    <div class="inflow">Flex Sibling</div>
                    <div id="dd-flex" class="dd-flex">
                        <a class="item">Item A</a>
                        <a class="item">Item B</a>
                    </div>
                </div>
                <div class="block-cb">
                    <div class="inflow">Block Sibling</div>
                    <div id="dd-block" class="dd-block">
                        <span>Block OOF Content</span>
                    </div>
                </div>
                <div class="grid-cb">
                    <div class="cell">G1</div>
                    <div class="cell">G2</div>
                    <div id="dd-grid" class="dd-grid"><span>Grid OOF</span></div>
                </div>
                <div id="fixed-toast" class="toast"><span>Fixed Toast</span></div>
            </div>
        </body></html>"#;
        let css = r#"
            .shell { display: flex; flex-direction: column; width: 600px; padding: 8px; }
            .flex-cb { position: relative; display: flex; padding: 6px; border: 2px solid #000; }
            .block-cb { position: relative; display: block; padding: 8px; border: 1px solid #333; margin-top: 10px; }
            .grid-cb { position: relative; display: grid; grid-template-columns: 1fr 1fr; gap: 8px; padding: 4px; border: 2px solid #666; }
            .dd-flex { position: absolute; top: 100%; left: 4px; width: 160px; display: none; flex-direction: column; z-index: 10; }
            .dd-flex.open { display: flex; }
            .dd-block { position: absolute; bottom: 0; right: 10px; display: none; padding: 4px; }
            .dd-block.open { display: block; }
            .dd-grid { position: absolute; top: 4px; right: 4px; width: 90px; display: none; }
            .dd-grid.open { display: block; }
            .toast { position: fixed; left: 0; bottom: 0; width: 100%; height: 48px; display: none; }
            .toast.open { display: flex; }
            .item { height: 22px; }
        "#;
        let vp = (800.0, 600.0);
        let tree = parse_html(html);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut sess = PersistentLayoutSession::new(None);
        crate::with_scrollbars_hidden(true, || {
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(4101),
                "oof-cold",
            );
            let baseline_caches = sess.live_taffy_cache_count();
            for (id, cls_open, cls_close, label) in [
                ("dd-flex", "dd-flex open", "dd-flex", "flex"),
                ("dd-block", "dd-block open", "dd-block", "block"),
                ("dd-grid", "dd-grid open", "dd-grid", "grid"),
                ("fixed-toast", "toast open", "toast", "fixed"),
            ] {
                let el = tree.get_element_by_id(id).unwrap();
                tree.set_attribute_noted(el, "class", cls_open);
                assert_matches_cold(
                    &mut sess,
                    &tree,
                    &rules,
                    &kf,
                    &fonts,
                    vp,
                    &img_cache,
                    Some(4101),
                    &format!("oof-open-{label}"),
                );
                assert!(sess.last_used_incremental_solve());
                assert!(
                    sess.live_taffy_cache_count() >= baseline_caches,
                    "in-place OOF show ({label}) must preserve ancestor caches"
                );
                tree.set_attribute_noted(el, "class", cls_close);
                assert_matches_cold(
                    &mut sess,
                    &tree,
                    &rules,
                    &kf,
                    &fonts,
                    vp,
                    &img_cache,
                    Some(4101),
                    &format!("oof-close-{label}"),
                );
                assert!(sess.last_used_incremental_solve());
                assert_eq!(
                    sess.live_taffy_cache_count(),
                    baseline_caches,
                    "in-place OOF hide ({label}) must preserve exact ancestor cache count"
                );
            }
            // Mixed simultaneous show + hide in one frame.
            let f = tree.get_element_by_id("dd-flex").unwrap();
            let b = tree.get_element_by_id("dd-block").unwrap();
            tree.set_attribute_noted(f, "class", "dd-flex open");
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(4101),
                "oof-mix-1",
            );
            tree.set_attribute_noted(f, "class", "dd-flex");
            tree.set_attribute_noted(b, "class", "dd-block open");
            assert_matches_cold(
                &mut sess,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(4101),
                "oof-mix-2",
            );
            assert!(sess.last_used_incremental_solve());
        });
    }

    #[test]
    #[ignore = "profiling harness for real Speedometer Complex-DOM & NewsSite layout phases"]
    fn profile_real_complex_dom_and_newssite_layout_phases() {
        use std::path::Path;
        use std::time::Instant;
        let spd = Path::new(
            "/Users/sophiehe/.gemini/antigravity-cli/brain/e8815681-9feb-4214-8981-e033ad3a1ea1/scratch/Speedometer",
        );
        let preact_dir = spd.join("resources/todomvc/architecture-examples/preact-complex/dist");
        if !preact_dir.exists() {
            return;
        }
        let html = std::fs::read_to_string(preact_dir.join("index.html")).unwrap();
        let css_app = std::fs::read_to_string(preact_dir.join("app.css")).unwrap();
        let css_big = std::fs::read_to_string(
            preact_dir.join("big-dom-with-stacking-context-scrollable.css"),
        )
        .unwrap();
        let mut full_css = String::with_capacity(css_app.len() + css_big.len() + 30000);
        full_css.push_str(&css_app);
        full_css.push('\n');
        full_css.push_str(&css_big);
        full_css.push('\n');
        let mut hrest = html.as_str();
        while let Some(s) = hrest.find("<style>") {
            let after = &hrest[s + 7..];
            if let Some(e) = after.find("</style>") {
                full_css.push_str(&after[..e]);
                full_css.push('\n');
                hrest = &after[e + 8..];
            } else {
                break;
            }
        }
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full(&full_css, vp, CssMediaType::Screen, &Default::default());
        let tree = parse_html(&html);
        let html_el = tree.query_selector("html").unwrap().unwrap();
        tree.detach(html_el);
        tree.set_subdoc_root(html_el, true);
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let mut sess = PersistentLayoutSession::new(Some(html_el));
        sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(0x5555));
        let styles = sess.styles();

        crate::with_scrollbars_hidden(true, || {
            let mut build_us = 0u128;
            let mut taffy_us = 0u128;
            let mut fixup_us = 0u128;
            let mut collect_us = 0u128;
            let mut total_solve_us = 0u128;
            let runs = 5u128;
            for _ in 0..runs {
                let t0 = Instant::now();
                let mut taffy_tree = crate::flow_tree::FlowTree::new();
                let mut node_map =
                    FxHashMap::with_capacity_and_hasher(styles.len(), Default::default());
                let mut flattened =
                    FxHashMap::with_capacity_and_hasher(styles.len() / 4, Default::default());
                let mut run_wrappers =
                    FxHashSet::with_capacity_and_hasher(styles.len() / 4, Default::default());
                let mut table_meta = TableBuildMeta::default();
                let images = HashMap::new();
                let page_has_floats = styles.values().any(|s| s.float_side.is_some());
                let root_node = build_element_with_flags(
                    &tree,
                    html_el,
                    styles,
                    &images,
                    &fonts,
                    &mut taffy_tree,
                    &mut node_map,
                    &mut flattened,
                    &mut run_wrappers,
                    &mut table_meta,
                    page_has_floats,
                )
                .unwrap();
                let icb_node = taffy_tree
                    .new_leaf(diting_taffy::Style {
                        display: diting_taffy::Display::Block,
                        size: diting_taffy::Size {
                            width: diting_taffy::Dimension::length(vp.0),
                            height: diting_taffy::Dimension::length(vp.1),
                        },
                        ..Default::default()
                    })
                    .unwrap();
                let _ = taffy_tree.add_child(icb_node, root_node);
                let t1 = Instant::now();
                let avail = diting_taffy::Size {
                    width: diting_taffy::AvailableSpace::Definite(vp.0),
                    height: diting_taffy::AvailableSpace::MaxContent,
                };
                crate::solve_fixup::re_solve_taffy(&mut taffy_tree, &fonts, icb_node, avail)
                    .ok()
                    .expect("re_solve");
                let t2 = Instant::now();
                let (solved, _, _) = layout_solve_rooted_core(
                    &tree,
                    styles,
                    &fonts,
                    vp.0,
                    vp.1,
                    None,
                    None,
                    Some(html_el),
                    Some(&img_cache),
                    ImageDecodeMode::DimensionsOnly,
                    true,
                );
                let t3 = Instant::now();
                let mut cache = crate::layout_collect::SubtreeCollectCache::default();
                let mut rects = FxHashMap::default();
                let mut order = Vec::new();
                let mut local_g = FxHashMap::default();
                let mut dvr = Vec::new();
                let _ = layout_collect_geometry_incremental_shared(
                    &tree,
                    styles,
                    &fonts,
                    &solved,
                    vp.0,
                    true,
                    None,
                    &FxHashSet::default(),
                    &[],
                    &[],
                    None,
                    None,
                    &mut cache,
                    &mut rects,
                    &mut order,
                    &mut local_g,
                    &mut dvr,
                );
                let t4 = Instant::now();
                build_us += (t1 - t0).as_micros();
                taffy_us += (t2 - t1).as_micros();
                total_solve_us += (t3 - t2).as_micros();
                fixup_us += (t3 - t2).as_micros().saturating_sub((t2 - t0).as_micros());
                collect_us += (t4 - t3).as_micros();
            }
            eprintln!(
                "=== REAL COMPLEX-DOM COLD LAYOUT (avg/{runs}) === build={}us taffy={}us other_solve~={}us full_solve={}us collect={}us TOTAL={}us",
                build_us / runs,
                taffy_us / runs,
                fixup_us / runs,
                total_solve_us / runs,
                collect_us / runs,
                (total_solve_us + collect_us) / runs,
            );
        });

        // Also profile REAL NewsSite-Nuxt 150x dropdown toggle (full style + layout, split Show vs Hide!)
        let nuxt_css_path = spd.join("resources/newssite/news-nuxt/dist/_nuxt/entry.4163a698.css");
        if nuxt_css_path.exists() {
            let nuxt_css = std::fs::read_to_string(&nuxt_css_path).unwrap();
            let (n_rules, n_kf, _) =
                parse_stylesheet_full(&nuxt_css, vp, CssMediaType::Screen, &Default::default());
            let mut body_html = String::from(
                r##"<div id="__nuxt"><div class="_page_1"><header class="_header_1"><nav class="_navbar_1">
                <input type="checkbox" id="_navbar-toggle_19jec_1" class="_navbar-toggle_1">
                <label for="_navbar-toggle_19jec_1" class="_navbar-label_19jec_19"><div><span><span></span><span></span><span></span></span></div></label>
                <div class="_navbar-content_19jec_54"><ul class="_navbar-list_1">
                <li class="_navbar-item_19jec_69"><a href="#a">World</a></li>
                <li class="_navbar-item_19jec_69"><a href="#b">Politics</a></li>
                <li class="_navbar-item_19jec_69"><a href="#c">Business</a></li>
                <li class="_navbar-item_19jec_69"><a href="#d">Opinion</a></li>
                <li class="_navbar-item_19jec_69">
                  <div class="_dropdown_q5jug_1">
                    <input type="checkbox" id="navbar-dropdown-toggle" class="_dropdown-toggle_q5jug_8">
                    <label for="navbar-dropdown-toggle" class="_dropdown-label_q5jug_21">More<div><span><span></span><span></span></span></div></label>
                    <ul class="_dropdown-content_q5jug_58">
                      <li class="_navbar-dropdown-item_19jec_81"><a href="#us">US</a></li>
                      <li class="_navbar-dropdown-item_19jec_81"><a href="#world">World</a></li>
                      <li class="_navbar-dropdown-item_19jec_81"><a href="#tech">Tech</a></li>
                      <li class="_navbar-dropdown-item_19jec_81"><a href="#sci">Science</a></li>
                      <li class="_navbar-dropdown-item_19jec_81"><a href="#art">Arts</a></li>
                      <li class="_navbar-dropdown-item_19jec_81"><a href="#sport">Sports</a></li>
                    </ul>
                  </div>
                </li></ul></div></nav></header><main class="_page-main_1">"##,
            );
            for i in 0..120 {
                body_html.push_str(&format!(
                    r##"<article class="_article_1"><div class="_article-header_1"><h2><a href="#a{i}">Headline {i}</a></h2></div><ul class="_article-list_1esiw_153"><li class="_article-list-item_1esiw_161"><span class="text">Body {i}</span></li><li class="_article-list-item_1esiw_161"><span class="text">More {i}</span></li></ul></article>"##
                ));
            }
            body_html.push_str("</main></div></div>");
            let ntree = parse_html(&format!(
                "<!DOCTYPE html><html><body>{body_html}</body></html>"
            ));
            let nroot = ntree.query_selector("html").unwrap().unwrap();
            let toggle = ntree
                .query_selector("#navbar-dropdown-toggle")
                .unwrap()
                .unwrap();
            ntree.detach(nroot);
            ntree.set_subdoc_root(nroot, true);
            let mut nsess = PersistentLayoutSession::new(Some(nroot));
            crate::with_scrollbars_hidden(true, || {
                nsess.sync_styles(&ntree, &n_rules, &n_kf, None, &[], vp, Some(0x9999));
                let tc0 = Instant::now();
                nsess.sync_layout_incremental(
                    &ntree,
                    &fonts,
                    vp,
                    &img_cache,
                    ImageDecodeMode::DimensionsOnly,
                );
                let cold_ly_us = tc0.elapsed().as_micros();
                let mut checked = false;
                let (mut st_us, mut show_ly_us, mut hide_ly_us) = (0u128, 0u128, 0u128);
                let (mut show_n, mut hide_n) = (0u128, 0u128);
                for step in 0..150 {
                    checked = !checked;
                    ntree.with_node_mut(toggle, |n| {
                        if let diting_dom::tree::NodeData::Element { live_checked, .. } =
                            &mut n.data
                        {
                            *live_checked = Some(checked);
                        }
                    });
                    ntree.note_live_change_for(toggle);
                    let t0 = Instant::now();
                    nsess.sync_styles(&ntree, &n_rules, &n_kf, None, &[], vp, Some(0x9999));
                    let t1 = Instant::now();
                    nsess.sync_layout_incremental(
                        &ntree,
                        &fonts,
                        vp,
                        &img_cache,
                        ImageDecodeMode::DimensionsOnly,
                    );
                    let t2 = Instant::now();
                    assert!(
                        nsess.last_used_incremental_solve(),
                        "step {step} fell back to cold!"
                    );
                    st_us += (t1 - t0).as_micros();
                    if checked {
                        show_ly_us += (t2 - t1).as_micros();
                        show_n += 1;
                    } else {
                        hide_ly_us += (t2 - t1).as_micros();
                        hide_n += 1;
                    }
                }
                eprintln!(
                    "=== REAL NEWSSITE-NUXT 150x === cold_ly={}us | 150x st_avg={}us | show_ly_avg={}us ({}x) | hide_ly_avg={}us ({}x) | total_150={}us",
                    cold_ly_us,
                    st_us / 150,
                    show_ly_us / show_n.max(1),
                    show_n,
                    hide_ly_us / hide_n.max(1),
                    hide_n,
                    st_us + show_ly_us + hide_ly_us,
                );
            });
        }
    }

    #[test]
    fn nuxt_style_route_swap_noop_parent_dirty_and_flex_svg_pct_height_incremental() {
        let mut html = String::from(
            r#"<!doctype html><html><body style="margin:0"><div id="page" class="page">
                <header class="hdr"><a id="logo" class="title active"><svg width="24" height="24"></svg><span>News</span></a></header>
                <nav class="nav"><a id="nav-us" class="link active">US</a><a id="nav-w" class="link">World</a></nav>
                <div id="msg" class="msg">banner</div>
                <main id="main" class="main">"#,
        );
        for i in 0..30 {
            html.push_str(&format!(
                r#"<article class="card"><h3>Old {i}</h3><p>Body {i}</p></article>"#
            ));
        }
        html.push_str(r#"</main><footer class="ftr">"#);
        for i in 0..25 {
            html.push_str(&format!(
                r#"<div class="fcol"><span>Footer {i}</span><a>Link {i}</a></div>"#
            ));
        }
        html.push_str(r#"</footer></div><div id="toast" class="toast">cookie</div></body></html>"#);
        let css = r#"
            *, :after, :before { box-sizing: border-box; }
            svg { width: 100%; height: 100%; }
            .page { display: flex; flex-direction: column; position: relative; width: 100%; }
            .hdr { display: flex; height: 48px; }
            .title { display: flex; align-items: center; height: 32px; }
            .title.active { font-weight: 700; }
            .nav { display: flex; position: sticky; top: 0; height: 40px; }
            .nav:after { content: ""; position: absolute; bottom: 0; width: calc(100% - 32px); display: block; }
            .link { padding: 4px 8px; }
            .link.active { font-weight: 700; }
            .msg { display: none; padding: 12px; position: relative; }
            .msg:after { content: ""; position: absolute; bottom: 0; width: calc(100% - 32px); display: block; }
            .main { display: flex; flex-direction: column; width: 100%; }
            .card { display: flex; flex-direction: column; padding: 8px; }
            .ftr { display: flex; flex-direction: column; position: relative; }
            .toast { position: fixed; bottom: 0; left: 0; width: 100%; height: 60px; }
        "#;
        let tree = parse_html(&html);
        let vp = (1280.0, 800.0);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::default();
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
            "nuxt-init",
        );

        let mk_el = |tree: &DomTree, tag: &str| {
            tree.new_node(diting_dom::NodeData::Element {
                name: diting_html5ever::QualName::new(
                    None,
                    diting_html5ever::ns!(html),
                    LocalName::from(tag),
                ),
                attrs: Vec::new(),
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            })
        };

        // Route swap: toggle active link on header logo (containing <svg width:100% height:100%>),
        // remove fixed toast + insert comment under <body>, insert comment under #page (no-op rendered kids),
        // and replace >55% of the page inside <main>.
        let body = tree.query_selector("body").unwrap().unwrap();
        let page = tree.get_element_by_id("page").unwrap();
        let logo = tree.get_element_by_id("logo").unwrap();
        let nav_us = tree.get_element_by_id("nav-us").unwrap();
        let nav_w = tree.get_element_by_id("nav-w").unwrap();
        let main = tree.get_element_by_id("main").unwrap();
        let toast = tree.get_element_by_id("toast").unwrap();

        tree.set_attribute_noted(logo, "class", "title");
        tree.set_attribute_noted(nav_us, "class", "link");
        tree.set_attribute_noted(nav_w, "class", "link active");
        tree.remove(toast);
        let c1 = tree.new_node(diting_dom::NodeData::Comment {
            contents: "v-if".into(),
        });
        tree.append_child(body, c1);
        let c2 = tree.new_node(diting_dom::NodeData::Comment {
            contents: "v-if".into(),
        });
        tree.append_child(page, c2);
        for old in tree.children(main) {
            tree.remove(old);
        }
        for i in 0..32 {
            let art = mk_el(&tree, "article");
            tree.set_attribute_noted(art, "class", "card");
            let h = mk_el(&tree, "h3");
            let ht = tree.new_node(diting_dom::NodeData::Text {
                contents: format!("World {i}"),
            });
            tree.append_child(h, ht);
            tree.append_child(art, h);
            let p = mk_el(&tree, "p");
            let pt = tree.new_node(diting_dom::NodeData::Text {
                contents: format!("Story {i}"),
            });
            tree.append_child(p, pt);
            tree.append_child(art, p);
            tree.append_child(main, art);
        }

        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(1),
            "nuxt-swap",
        );
        assert!(
            session.last_used_incremental_solve(),
            "Nuxt-style route swap with flex <svg height:100%> and noop parent comment/toast mutations must stay incremental"
        );
    }

    #[test]
    fn walk_incremental_roots_clean_slot_skips_unchanged_assigned_nodes() {
        let mk_el = |tree: &DomTree, tag: &str| {
            tree.new_node(diting_dom::NodeData::Element {
                name: diting_html5ever::QualName::new(
                    None,
                    diting_html5ever::ns!(html),
                    LocalName::from(tag),
                ),
                attrs: Vec::new(),
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            })
        };
        let tree = parse_html(r#"<!doctype html><html><body><div id="host"></div></body></html>"#);
        let host = tree.get_element_by_id("host").unwrap();
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let wrap = mk_el(&tree, "div");
        tree.set_attribute_noted(wrap, "class", "wrap");
        let slot_a = mk_el(&tree, "slot");
        tree.set_attribute_noted(slot_a, "name", "a");
        let slot_b = mk_el(&tree, "slot");
        tree.set_attribute_noted(slot_b, "name", "b");
        tree.append_child(wrap, slot_a);
        tree.append_child(wrap, slot_b);
        tree.append_child(sr, wrap);

        let mut items = Vec::new();
        for i in 0..8 {
            let item = mk_el(&tree, "p");
            tree.set_attribute_noted(item, "slot", if i < 6 { "a" } else { "b" });
            tree.set_attribute_noted(item, "class", "item");
            let txt = tree.new_node(diting_dom::NodeData::Text {
                contents: format!("item {i}"),
            });
            tree.append_child(item, txt);
            tree.append_child(host, item);
            items.push(item);
        }

        let css = r#"
            .item { padding: 4px; color: #222; }
            .item.hi { color: #d00; padding: 10px; }
            .slot-red { color: #090; font-size: 20px; }
        "#;
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::default();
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
            "slot-init",
        );

        // 1. Mutate one slotted item while clean siblings share the same clean <slot>.
        tree.set_attribute_noted(items[2], "class", "item hi");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(7),
            "slot-one-item",
        );

        // 2. Mutate inherited properties on <slot name="a"> -> must propagate to all 6 assigned items.
        tree.set_attribute_noted(slot_a, "style", "color: #090; font-size: 20px;");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(7),
            "slot-inherit",
        );

        // 3. Reassign an item from slot "a" to slot "b".
        tree.set_attribute_noted(items[0], "slot", "b");
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(7),
            "slot-reassign",
        );
    }

    #[test]
    fn wave22c_batch_add_light_shadow_and_non_leaf_sibling_reuse_match_cold_bit_for_bit() {
        let mut decoys = String::new();
        for i in 0..120 {
            decoys.push_str(&format!(
                "<li class=\"nav-item\"><span>Row {i}</span><em>{i}</em></li>"
            ));
        }
        let html = format!(
            r#"<!doctype html><html><body style="margin:0">
            <div class="sidebar">
                <table><tr><td>cell-a</td><td>cell-b</td></tr></table>
                <ul class="nav">
                    {decoys}
                    <li class="nav-item" style="padding:2px"><span>Four</span><em>4</em></li>
                    <li class="nav-item" style="padding:2px"><span>Five</span><em>5</em></li>
                </ul>
            </div>
            <section class="todoapp">
                <main class="main"><ul id="list" class="todo-list"></ul></main>
            </section>
            <div id="shadow-host-list"></div>
        </body></html>"#
        );
        let html = html.as_str();
        let css = r#"
            body { font-size: 14px; color: #111; }
            .nav { margin: 0; padding: 0; list-style: none; }
            .nav-item { padding: 4px; color: #333; }
            .nav-item::before { content: ">"; display: inline-block; width: 6px; }
            .todoapp { position: relative; width: 500px; }
            .main { position: relative; border-top: 1px solid #e6e6e6; }
            .todo-list { margin: 0; padding: 0; list-style: none; }
            .todo-list li { position: relative; font-size: 24px; border-bottom: 1px solid #ededed; }
            .todo-list > li:last-child { border-bottom: none; }
            .todo-list li .toggle { position: absolute; top: 0; bottom: 0; width: 40px; opacity: 0; }
            .todo-list li label { display: block; padding: 12px 12px 12px 50px; color: #484848; }
            .todo-list li.completed label { color: #949494; text-decoration: line-through; }
            .todo-list li .destroy { display: none; position: absolute; top: 0; right: 10px; bottom: 0; width: 40px; height: 40px; }
            .todo-list li .destroy::after { content: "x"; display: block; }
            .todo-wrap { position: relative; border-bottom: 1px solid #ddd; }
        "#;
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();

        // 1. Light DOM batch add/complete/delete inside an iframe subdoc root with a
        //    sibling <table> (has_any_table = true) and non-leaf container siblings.
        let tree = parse_html(html);
        let root = tree.query_selector("html").unwrap().unwrap();
        let list = tree.get_element_by_id("list").unwrap();
        tree.detach(root);
        tree.set_subdoc_root(root, true);
        let mut session = PersistentLayoutSession::new(Some(root));

        crate::with_scrollbars_hidden(true, || {
            assert_matches_cold(
                &mut session,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(2201),
                "w22c-light-cold",
            );

            let mut items = Vec::new();
            for i in 0..60 {
                let li = tree.new_plain_html_element(LocalName::from("li"), false);
                tree.set_attribute_noted(li, "data-id", &i.to_string());
                let div = tree.new_plain_html_element(LocalName::from("div"), false);
                tree.set_attribute_noted(div, "class", "view");
                let chk = tree.new_plain_html_element(LocalName::from("input"), false);
                tree.set_attribute_noted(chk, "class", "toggle");
                tree.set_attribute_noted(chk, "type", "checkbox");
                let lbl = tree.new_plain_html_element(LocalName::from("label"), false);
                tree.append_text(lbl, &format!("Todo item {i}"));
                let btn = tree.new_plain_html_element(LocalName::from("button"), false);
                tree.set_attribute_noted(btn, "class", "destroy");
                tree.append_child(div, chk);
                tree.append_child(div, lbl);
                tree.append_child(div, btn);
                tree.append_child(li, div);
                tree.append_child(list, li);
                items.push((li, div, chk, lbl, btn));
            }
            assert_matches_cold(
                &mut session,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(2201),
                "w22c-light-add60",
            );
            assert!(
                session.last_used_incremental_solve(),
                "batch adding 60 items must stay incremental"
            );
            let uniq_li: FxHashSet<usize> = items
                .iter()
                .map(|&(li, ..)| Arc::as_ptr(&session.styles()[&li]) as usize)
                .collect();
            let uniq_lbl: FxHashSet<usize> = items
                .iter()
                .map(|&(_, _, _, lbl, _)| Arc::as_ptr(&session.styles()[&lbl]) as usize)
                .collect();
            assert!(
                uniq_li.len() <= 2 && uniq_lbl.len() == 1,
                "identical items must share Arc<ComputedStyle>: li={} lbl={}",
                uniq_li.len(),
                uniq_lbl.len()
            );

            for &(li, _, chk, _, _) in &items {
                tree.set_attribute_noted(li, "class", "completed");
                tree.with_node_mut(chk, |n| {
                    if let diting_dom::tree::NodeData::Element { live_checked, .. } = &mut n.data {
                        *live_checked = Some(true);
                    }
                });
                tree.note_live_change_for(chk);
            }
            assert_matches_cold(
                &mut session,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(2201),
                "w22c-light-comp60",
            );
            assert!(session.last_used_incremental_solve());

            for &(li, ..) in &items {
                tree.remove(li);
            }
            assert_matches_cold(
                &mut session,
                &tree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(2201),
                "w22c-light-del60",
            );
            assert!(session.last_used_incremental_solve());
        });

        // 2. Shadow DOM batch add of 40 <todo-item> hosts without light children.
        let stree = parse_html(html);
        let sroot = stree.query_selector("html").unwrap().unwrap();
        let shost_list = stree.get_element_by_id("shadow-host-list").unwrap();
        stree.detach(sroot);
        stree.set_subdoc_root(sroot, true);
        let mut ssession = PersistentLayoutSession::new(Some(sroot));
        crate::with_scrollbars_hidden(true, || {
            assert_matches_cold(
                &mut ssession,
                &stree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(2202),
                "w22c-shadow-cold",
            );
            let mut sh_items = Vec::new();
            for i in 0..40 {
                let ti = stree.new_plain_html_element(LocalName::from("todo-item"), false);
                stree.set_attribute_noted(ti, "data-priority", &(i % 5).to_string());
                let sr = stree.attach_shadow_root(ti, ShadowRootMode::Open).unwrap();
                let wrap = stree.new_plain_html_element(LocalName::from("div"), false);
                stree.set_attribute_noted(wrap, "class", "todo-wrap");
                let lbl = stree.new_plain_html_element(LocalName::from("label"), false);
                stree.append_text(lbl, &format!("Shadow todo {i}"));
                stree.append_child(wrap, lbl);
                stree.append_child(sr, wrap);
                stree.append_child(shost_list, ti);
                sh_items.push((ti, wrap, lbl));
            }
            assert_matches_cold(
                &mut ssession,
                &stree,
                &rules,
                &kf,
                &fonts,
                vp,
                &img_cache,
                Some(2202),
                "w22c-shadow-add40",
            );
            assert!(
                ssession.last_used_incremental_solve(),
                "batch adding 40 shadow todo-items must stay incremental"
            );
            let uniq_ti: FxHashSet<usize> = sh_items
                .iter()
                .map(|&(ti, ..)| Arc::as_ptr(&ssession.styles()[&ti]) as usize)
                .collect();
            let uniq_wrap: FxHashSet<usize> = sh_items
                .iter()
                .map(|&(_, wrap, _)| Arc::as_ptr(&ssession.styles()[&wrap]) as usize)
                .collect();
            assert_eq!(uniq_ti.len(), 1);
            assert_eq!(uniq_wrap.len(), 1);
        });
    }

    #[test]
    fn todomvc_backbone_incremental_layout_parity() {
        let css = r#"
            body { font: 14px Arial, sans-serif; line-height: 1.4em; max-width: 550px; margin: 0 auto; }
            .hidden { display: none; }
            .todoapp { background: #fff; margin: 130px 0 40px 0; position: relative; }
            .todoapp h1 { position: absolute; top: -140px; width: 100%; font-size: 80px; text-align: center; }
            .new-todo, .edit { position: relative; margin: 0; width: 100%; font-size: 24px; line-height: 1.4em; padding: 6px; border: 1px solid #999; box-sizing: border-box; }
            .new-todo { padding: 16px 16px 16px 60px; height: 65px; border: none; }
            .main { position: relative; z-index: 2; border-top: 1px solid #e6e6e6; }
            .toggle-all { width: 1px; height: 1px; border: none; opacity: 0; position: absolute; right: 100%; bottom: 100%; }
            .toggle-all + label { display: flex; align-items: center; justify-content: center; width: 45px; height: 65px; font-size: 0; position: absolute; top: -65px; left: 0; }
            .toggle-all + label:before { content: '>'; display: inline-block; font-size: 22px; padding: 10px 27px; }
            .todo-list { margin: 0; padding: 0; list-style: none; }
            .todo-list li { position: relative; font-size: 24px; border-bottom: 1px solid #ededed; }
            .todo-list li:last-child { border-bottom: none; }
            .todo-list li .toggle { text-align: center; width: 40px; height: 40px; position: absolute; top: 0; bottom: 0; margin: auto 0; border: none; opacity: 0; }
            .todo-list li label { word-break: break-all; padding: 15px 15px 15px 60px; display: block; line-height: 1.2; }
            .todo-list li.completed label { color: #949494; text-decoration: line-through; }
            .todo-list li .destroy { display: none; position: absolute; top: 0; right: 10px; bottom: 0; width: 40px; height: 40px; margin: auto 0; }
            .todo-list li .edit { display: none; }
            .footer { padding: 10px 15px; height: 20px; text-align: center; font-size: 15px; border-top: 1px solid #e6e6e6; }
            .footer:before { content: ''; position: absolute; right: 0; bottom: 0; left: 0; height: 50px; overflow: hidden; }
            .todo-count { float: left; text-align: left; }
            .filters { margin: 0; padding: 0; list-style: none; position: absolute; right: 0; left: 0; }
            .filters li { display: inline; }
            .filters li a { margin: 3px; padding: 3px 7px; border: 1px solid transparent; }
            .filters li a.selected { border-color: #CE4646; }
            .clear-completed { float: right; position: relative; line-height: 19px; }
            .info { margin: 65px auto 0; font-size: 11px; text-align: center; }
            "#;

        let tree = parse_html(
            r#"<!DOCTYPE html><html><body>
            <section class="todoapp">
                <header class="header">
                    <h1>todos</h1>
                    <input class="new-todo" placeholder="What needs to be done?">
                </header>
                <main class="main">
                    <div class="toggle-all-container">
                        <input class="toggle-all" id="toggle-all" type="checkbox">
                        <label for="toggle-all">Mark all as complete</label>
                    </div>
                    <ul class="todo-list show-priority" id="list"></ul>
                </main>
                <footer class="footer" id="footer"></footer>
            </section>
            <footer class="info">
                <p>Click on input field to write your todo.</p>
                <p>Double-click to edit a todo</p>
            </footer>
            </body></html>"#,
        );
        let root = tree.query_selector("html").unwrap().unwrap();
        let ul = tree.get_element_by_id("list").unwrap();
        let footer = tree.get_element_by_id("footer").unwrap();
        tree.detach(root);
        tree.set_subdoc_root(root, true);

        let make_li = |tree: &DomTree, title: &str, completed: bool| -> NodeId {
            let li = tree.new_plain_html_element(LocalName::from("li"), false);
            if completed {
                tree.set_attribute_noted(li, "class", "completed");
            }
            let view = tree.new_plain_html_element(LocalName::from("div"), false);
            tree.set_attribute_noted(view, "class", "view");
            let toggle = tree.new_plain_html_element(LocalName::from("input"), false);
            tree.set_attribute_noted(toggle, "class", "toggle");
            tree.set_attribute_noted(toggle, "type", "checkbox");
            let lbl = tree.new_plain_html_element(LocalName::from("label"), false);
            tree.append_text(lbl, title);
            let btn = tree.new_plain_html_element(LocalName::from("button"), false);
            tree.set_attribute_noted(btn, "class", "destroy");
            tree.append_child(view, toggle);
            tree.append_child(view, lbl);
            tree.append_child(view, btn);
            let edit = tree.new_plain_html_element(LocalName::from("input"), false);
            tree.set_attribute_noted(edit, "class", "edit");
            tree.append_child(li, view);
            tree.append_child(li, edit);
            li
        };
        let fill_footer = |tree: &DomTree, footer: NodeId, remaining: usize, completed: usize| {
            let old = tree.children(footer);
            for c in old {
                tree.remove(c);
            }
            let tc = tree.new_plain_html_element(LocalName::from("span"), false);
            tree.set_attribute_noted(tc, "class", "todo-count");
            let st = tree.new_plain_html_element(LocalName::from("strong"), false);
            tree.append_text(st, &remaining.to_string());
            tree.append_child(tc, st);
            tree.append_text(
                tc,
                if remaining == 1 {
                    " item left"
                } else {
                    " items left"
                },
            );
            let fl = tree.new_plain_html_element(LocalName::from("ul"), false);
            tree.set_attribute_noted(fl, "class", "filters");
            for (href, label, sel) in [
                ("#/", "All", true),
                ("#/active", "Active", false),
                ("#/completed", "Completed", false),
            ] {
                let fli = tree.new_plain_html_element(LocalName::from("li"), false);
                let fa = tree.new_plain_html_element(LocalName::from("a"), false);
                tree.set_attribute_noted(fa, "href", href);
                if sel {
                    tree.set_attribute_noted(fa, "class", "selected");
                }
                tree.append_text(fa, label);
                tree.append_child(fli, fa);
                tree.append_child(fl, fli);
            }
            tree.append_child(footer, tc);
            tree.append_child(footer, fl);
            if completed > 0 {
                let cb = tree.new_plain_html_element(LocalName::from("button"), false);
                tree.set_attribute_noted(cb, "class", "clear-completed");
                tree.append_text(cb, "Clear completed");
                tree.append_child(footer, cb);
            }
        };

        let mut lis = Vec::new();
        for i in 0..100 {
            let li = make_li(&tree, &format!("Something to do {i}"), false);
            tree.append_child(ul, li);
            lis.push(li);
        }
        fill_footer(&tree, footer, 100, 0);

        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        for hidden_sb in [true, false] {
            let mut session = PersistentLayoutSession::new(Some(root));
            crate::with_scrollbars_hidden(hidden_sb, || {
                assert_matches_cold(
                    &mut session,
                    &tree,
                    &rules,
                    &kf,
                    &fonts,
                    vp,
                    &img_cache,
                    Some(2401),
                    "bb-cold",
                );

                // 1. Add 1 item to ul.todo-list (simulates addOne, shifts footer by ~59.8px)
                let li_extra = make_li(&tree, "Something extra", false);
                tree.append_child(ul, li_extra);
                assert_matches_cold(
                    &mut session,
                    &tree,
                    &rules,
                    &kf,
                    &fonts,
                    vp,
                    &img_cache,
                    Some(2401),
                    "bb-add1",
                );
                assert!(
                    session.last_used_incremental_solve(),
                    "Backbone ADD1 (hidden_sb={hidden_sb}) must stay incremental"
                );

                // 2. Update footer only (0 -> 1 completed adds float:right button.clear-completed)
                fill_footer(&tree, footer, 100, 1);
                assert_matches_cold(
                    &mut session,
                    &tree,
                    &rules,
                    &kf,
                    &fonts,
                    vp,
                    &img_cache,
                    Some(2401),
                    "bb-footer-html-1",
                );
                assert!(
                    session.last_used_incremental_solve(),
                    "Backbone FOOTER 0->1 (hidden_sb={hidden_sb}) must stay incremental"
                );

                // 3. Add another item while footer has BOTH float:left and float:right rows!
                let li_extra2 = make_li(&tree, "Something extra 2", false);
                tree.append_child(ul, li_extra2);
                assert_matches_cold(
                    &mut session,
                    &tree,
                    &rules,
                    &kf,
                    &fonts,
                    vp,
                    &img_cache,
                    Some(2401),
                    "bb-add2-both-floats",
                );
                assert!(
                    session.last_used_incremental_solve(),
                    "Backbone ADD2 with both footer floats (hidden_sb={hidden_sb}) must stay incremental"
                );

                // 4. Toggle 1 item's completed class + replace children (simulates TodoView.render)
                let target_li = lis[50];
                for c in tree.children(target_li) {
                    tree.remove(c);
                }
                let view = tree.new_plain_html_element(LocalName::from("div"), false);
                tree.set_attribute_noted(view, "class", "view");
                let toggle = tree.new_plain_html_element(LocalName::from("input"), false);
                tree.set_attribute_noted(toggle, "class", "toggle");
                tree.set_attribute_noted(toggle, "type", "checkbox");
                let lbl = tree.new_plain_html_element(LocalName::from("label"), false);
                tree.append_text(lbl, "Something to do 50");
                let btn = tree.new_plain_html_element(LocalName::from("button"), false);
                tree.set_attribute_noted(btn, "class", "destroy");
                tree.append_child(view, toggle);
                tree.append_child(view, lbl);
                tree.append_child(view, btn);
                let edit = tree.new_plain_html_element(LocalName::from("input"), false);
                tree.set_attribute_noted(edit, "class", "edit");
                tree.append_child(target_li, view);
                tree.append_child(target_li, edit);
                tree.set_attribute_noted(target_li, "class", "completed");
                assert_matches_cold(
                    &mut session,
                    &tree,
                    &rules,
                    &kf,
                    &fonts,
                    vp,
                    &img_cache,
                    Some(2401),
                    "bb-toggle1",
                );
                assert!(
                    session.last_used_incremental_solve(),
                    "Backbone TOGGLE1 (hidden_sb={hidden_sb}) must stay incremental"
                );

                // 5. Delete both extra items (shifts footer back up by 2 * ~59.8px)
                tree.remove(li_extra2);
                assert_matches_cold(
                    &mut session,
                    &tree,
                    &rules,
                    &kf,
                    &fonts,
                    vp,
                    &img_cache,
                    Some(2401),
                    "bb-del2",
                );
                assert!(
                    session.last_used_incremental_solve(),
                    "Backbone DEL2 (hidden_sb={hidden_sb}) must stay incremental"
                );

                tree.remove(li_extra);
                assert_matches_cold(
                    &mut session,
                    &tree,
                    &rules,
                    &kf,
                    &fonts,
                    vp,
                    &img_cache,
                    Some(2401),
                    "bb-del1",
                );
                assert!(
                    session.last_used_incremental_solve(),
                    "Backbone DEL1 (hidden_sb={hidden_sb}) must stay incremental"
                );

                // 6. Reset footer to 0 completed for the next scrollbar-mode iteration
                fill_footer(&tree, footer, 100, 0);
                assert_matches_cold(
                    &mut session,
                    &tree,
                    &rules,
                    &kf,
                    &fonts,
                    vp,
                    &img_cache,
                    Some(2401),
                    "bb-footer-reset",
                );
                assert!(
                    session.last_used_incremental_solve(),
                    "Backbone FOOTER 1->0 (hidden_sb={hidden_sb}) must stay incremental"
                );
            });
        }
    }

    #[test]
    fn moving_flattened_inline_into_display_none_and_hidden_shadow_slot_clears_rect() {
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full("", vp, CssMediaType::Screen, &Default::default());

        // 1. Move flattened `<span>` into a pre-existing `display: none` parent.
        let tree = parse_html(
            r#"<!doctype html><html><body><div id="hidden" style="display: none"></div><span id="span">Text in light DOM</span></body></html>"#,
        );
        let hidden = tree.get_element_by_id("hidden").unwrap();
        let span = tree.get_element_by_id("span").unwrap();
        let mut session = PersistentLayoutSession::new(None);
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(9101),
            "move-dn-init",
        );
        assert!(
            session
                .output()
                .rects
                .get(&span)
                .is_some_and(|r| r.width > 0.0),
            "span must have positive width before move"
        );
        tree.append_child(hidden, span);
        assert_matches_cold(
            &mut session,
            &tree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(9101),
            "move-dn-after",
        );
        assert!(
            !session.output().rects.contains_key(&span),
            "moving flattened inline span into display:none parent must clear its rect"
        );

        // 2. Move flattened `<span>` from light DOM into a shadow host whose
        //    `<slot>` sits inside a `display: none` shadow container.
        let stree = parse_html(
            r#"<!doctype html><html><body><div id="host"></div><span id="span">Text in light DOM</span></body></html>"#,
        );
        let host = stree.get_element_by_id("host").unwrap();
        let sspan = stree.get_element_by_id("span").unwrap();
        let sr = stree
            .attach_shadow_root(host, ShadowRootMode::Open)
            .unwrap();
        let wrap = stree.new_plain_html_element(LocalName::from("div"), false);
        let hide_div = stree.new_plain_html_element(LocalName::from("div"), false);
        stree.set_attribute_noted(hide_div, "style", "display: none;");
        let slot = stree.new_plain_html_element(LocalName::from("slot"), false);
        stree.append_child(hide_div, slot);
        stree.append_child(wrap, hide_div);
        stree.append_child(sr, wrap);

        let mut ssession = PersistentLayoutSession::new(None);
        assert_matches_cold(
            &mut ssession,
            &stree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(9102),
            "move-shadow-init",
        );
        assert!(
            ssession
                .output()
                .rects
                .get(&sspan)
                .is_some_and(|r| r.width > 0.0)
        );
        stree.append_child(host, sspan);
        assert_matches_cold(
            &mut ssession,
            &stree,
            &rules,
            &kf,
            &fonts,
            vp,
            &img_cache,
            Some(9102),
            "move-shadow-after",
        );
        assert!(
            !ssession.output().rects.contains_key(&sspan),
            "moving flattened inline span into hidden shadow slot must clear its rect"
        );
    }

    #[test]
    fn namespaced_style_attr_does_not_clobber_null_ns_inline_style() {
        let tree = parse_html(r#"<!doctype html><html><body><div id="d">hi</div></body></html>"#);
        let div = tree.get_element_by_id("d").unwrap();
        tree.set_attribute_ns_noted(div, "https://example.com/attributes", "style", "after");
        tree.set_attribute_ns_noted(div, "", "style", "color: rgb(0, 128, 0)");

        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full("", vp, CssMediaType::Screen, &Default::default());
        let mut st = crate::style_tree::StyleTree::new(None);
        let styles = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(9103));
        assert_eq!(
            styles[&div].color,
            Some(diting_css::Color(0, 128, 0, 255)),
            "null-namespace style attribute must win over namespaced style attribute"
        );
    }
}
