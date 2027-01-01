//! Persistent `Arc<ComputedStyle>` style tree (`StyleTree`) supporting O(dirty)
//! incremental style recalculation and clean-subtree skipping.
//!
//! Works directly with `diting_dom`'s 1-byte per-node dirty flags (`dirty_bits`)
//! and `rule_match_sets_*_incremental_patched` so mutating a handful of nodes in
//! a large DOM recomputes only affected paths and stops descending as soon as
//! `style_inherited_hash` is unchanged.

use std::sync::Arc;

use diting_css::{ComputedStyle, ParsedRule};
use diting_dom::tree::{
    DIRTY_LAYOUT_MASK, DIRTY_STYLE_DESCENDANT, DIRTY_STYLE_MASK, DIRTY_STYLE_SELF,
    DIRTY_STYLE_SUBTREE, DomTree, NodeId,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::cascade::current_anim_custom_overrides;
use crate::cascade_walk::{ShareKey, StyleShareCache};
use crate::style_memo::{self, CachedNodeBuckets};
use crate::style_tree_full::{
    CompactRuleMap, ShareCacheEnvKey, clear_thread_iframe_share_cache,
    is_pure_fixed_cb_toggle_cached, lookup_or_compute_hashes, resolve_inc_pseudo_cached,
};
pub use crate::style_tree_hash::style_inherited_hash;
use crate::style_tree_hash::{CLEAN_PARENT_TAG, inspect_inc_style_element, sample_inc_animation};
use crate::style_tree_meta::StyleMetaTable;
use crate::style_tree_shadow::{
    prepare_shadow_host_for_walk, prune_purged_slots, prune_slot_fallbacks_if_present,
    recover_buckets_diff,
};
use crate::style_tree_var::{
    CustomSwapMemo, CustomSwapReq, classify_inherit_diff, commit_staged_updates,
    mark_patch_touched_slots, try_independent_custom_prop_update,
};

/// Persistent map of element `NodeId -> Arc<ComputedStyle>` shared between
/// `StyleTree`, `PersistentLayoutSession`, and `diting_js` style queries with
/// zero 1.7 KB per-node copies on hits.
pub type SharedStyleMap = FxHashMap<NodeId, Arc<ComputedStyle>>;

/// Per-element incremental metadata maintained alongside [`SharedStyleMap`].
#[derive(Clone, Copy, Debug)]
pub struct StyleNodeMeta {
    pub layout_hash: u64,
    pub inherited_hash: u64,
    pub child_root_fs_bits: u32,
    pub zoom_accum_bits: u32,
    pub attr_rev: u32,
    pub nid_raw: u32,
    pub has_pseudo: bool,
    pub is_uncacheable: bool,
    pub has_inline_inherit: bool,
    pub last_seen: u32,
    pub share_id: u32,
    pub inherit_face_id: u64,
    pub inherit_face_var: bool,
}

/// Persistent style tree holding `Arc<ComputedStyle>` across frames and
/// tracking exact `dirty_layout_nodes`, `dirty_paint_nodes`, and
/// `removed_nodes` deltas for incremental layout and repaint.
pub struct StyleTree {
    pub(super) within_root: Option<NodeId>,
    pub(super) styles: SharedStyleMap,
    pub(super) meta: StyleMetaTable,
    pub(super) buckets: Option<CachedNodeBuckets>,
    pub(super) shadow_inc: Option<Box<crate::style_tree_shadow_inc::ShadowIncState>>,
    pub(super) rules_len: usize,
    pub(super) css_key: Option<u64>,
    pub(super) effective_css_key: u64,
    pub(super) compact_map: CompactRuleMap,
    pub(super) rule_hashes: Vec<(u64, u64)>,
    pub(super) layer_ranks: Vec<u32>,
    pub(super) registry: diting_css::props::RegistrySnapshot,
    pub(super) viewport_bits: (u32, u32),
    /// True when any stylesheet rule uses `inherit` on a non-inherited property
    /// or sets a custom property containing `inherit`.
    pub(super) sheet_has_explicit_inherit: bool,
    /// True when any stylesheet rule sets a custom property containing `inherit`.
    pub(super) sheet_has_custom_inherit: bool,
    /// True when any stylesheet rule contains a relative `url(...)`.
    pub(super) sheet_has_relative_url: bool,
    /// True when any styled element's inline `style` contained `url(`.
    pub(super) tree_has_inline_url: bool,
    pub(super) share_cache: Option<StyleShareCache>,
    pub(super) share_cache_env: Option<ShareCacheEnvKey>,
    pub(super) canon_hashes: Vec<Option<(u64, u64, bool)>>,
    pub(super) fixed_cb_cache: FxHashMap<(u32, u32), bool>,
    /// True when at least one currently styled live element (or its pseudos)
    /// uses CSS counters or walk-dependent quotes. Checked instead of a global
    /// stylesheet flag so unused `quotes`/`counter-reset` rules in large UI
    /// bundles (e.g. AntDesign/Fusion) do not permanently disable incremental
    /// style recalculation.
    pub(super) tree_has_counters_or_quotes: bool,
    /// True when at least one styled element in the current scope is an HTML
    /// `<slot>` element. When `has_shadows` is true but no `<slot>` exists
    /// (e.g. Lit/WebComponent trees without slotting), structural mutations do
    /// not require a full-tree style rebuild.
    pub(super) tree_has_slots: bool,
    pub(super) has_inline_inherit: bool,
    pub(super) last_dom_tree_id: u64,
    pub(super) last_mutate_gen: u64,
    pub(super) last_layout_epoch: u64,
    pub(super) last_structure_epoch: u64,
    pub(super) last_within_epoch: u64,
    pub(super) last_within_structure_epoch: u64,
    pub(super) last_quirks: bool,
    pub(super) last_has_shadows: bool,
    pub(super) last_has_animation: bool,
    pub(super) animated_nodes: FxHashSet<NodeId>,
    pub(super) last_had_anim_custom: bool,
    pub(super) last_had_transitions: bool,
    pub(super) last_css_time: Option<f64>,
    pub(super) run_gen: u32,
    pub(super) always_check_nodes: Vec<NodeId>,
    pub(super) pseudo_nodes: FxHashSet<NodeId>,
    pub dirty_layout_nodes: Vec<NodeId>,
    pub dirty_paint_nodes: Vec<NodeId>,
    pub(crate) pure_live_check_nodes: Vec<NodeId>,
    pub removed_nodes: Vec<NodeId>,
    pub structural_change: bool,
    pub style_revision: u64,
    pub layout_revision: u64,
    pub full_rebuild_last_sync: bool,
    pub(super) last_incremental_visited: usize,
}

impl Drop for StyleTree {
    fn drop(&mut self) {
        self.return_share_cache_to_lru();
    }
}

impl StyleTree {
    /// Purge thread-local iframe `StyleShareCache` LRU entries.
    pub fn clear_thread_share_cache() {
        clear_thread_iframe_share_cache();
    }

    pub fn new(within_root: Option<NodeId>) -> Self {
        crate::style_tree_var::new_style_tree(within_root)
    }

    pub fn clear(&mut self) {
        crate::style_tree_var::clear_style_tree(self);
    }

    #[inline]
    pub fn within_root(&self) -> Option<NodeId> {
        self.within_root
    }

    #[inline]
    pub fn styles(&self) -> &SharedStyleMap {
        &self.styles
    }

    #[inline]
    pub fn meta(&self, id: NodeId) -> Option<&StyleNodeMeta> {
        self.meta.get(id)
    }

    #[inline]
    pub fn last_incremental_visited(&self) -> usize {
        self.last_incremental_visited
    }

    #[inline]
    pub fn pseudo_nodes(&self) -> &FxHashSet<NodeId> {
        &self.pseudo_nodes
    }

    /// Incrementally synchronize `self.styles` against `tree` and `rules`.
    ///
    /// - Clean frame: O(1) instant return.
    /// - Scoped mutation: O(dirty) DFS skipping clean subtrees and stopping
    ///   descent whenever `style_inherited_hash` is unchanged.
    /// - Cold frame / sheet change / shadow / counters / transitions: full
    ///   `Arc`-shared cascade walk populating exact `dirty_layout_nodes` and
    ///   `dirty_paint_nodes` diffs.
    #[allow(clippy::too_many_arguments)]
    pub fn recalc_incremental(
        &mut self,
        tree: &DomTree,
        rules: &[ParsedRule],
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        transitions: &[diting_css::CssTransition],
        viewport: (f32, f32),
        css_key: Option<u64>,
    ) -> &SharedStyleMap {
        if self.shadow_inc.take().is_some() {
            self.buckets = None;
            self.css_key = None;
        }
        tree.enable_dirty_tracking();
        self.dirty_layout_nodes.clear();
        self.dirty_paint_nodes.clear();
        self.pure_live_check_nodes.clear();
        self.removed_nodes.clear();
        self.structural_change = false;
        self.full_rebuild_last_sync = false;
        self.last_incremental_visited = 0;

        let dom_tree_id = tree.tree_id();
        let mutate_gen = tree.mutation_epoch();
        let layout_epoch = tree.layout_epoch();
        let structure_epoch = tree.structure_epoch();
        let within_epoch = tree.within_epoch();
        let within_structure_epoch = tree.within_structure_epoch();
        let quirks = tree.is_quirks();
        let has_shadows = match self.within_root {
            Some(root) => tree.subtree_has_shadow_roots(root),
            None => tree.has_connected_shadow_roots(),
        };
        let viewport_bits = (viewport.0.to_bits(), viewport.1.to_bits());
        let registry = diting_css::props::registry_snapshot();
        let anim_custom_arc = current_anim_custom_overrides();
        let anim_custom = anim_custom_arc.as_deref();
        let root_anchor = self.within_root.unwrap_or_else(|| tree.document());

        let is_warm = !self.styles.is_empty() && self.last_dom_tree_id == dom_tree_id;
        let same_env = is_warm
            && self.viewport_bits == viewport_bits
            && self.registry == registry
            && self.last_quirks == quirks
            && self.last_has_shadows == has_shadows;

        let same_rules = if same_env {
            let fast_same = css_key.is_some()
                && css_key != Some(0)
                && self.css_key == css_key
                && self.rules_len == rules.len();
            fast_same
                || (style_memo::layer_ranks_match(&self.layer_ranks, rules)
                    && self.rule_hashes.len() == rules.len()
                    && self
                        .rule_hashes
                        .iter()
                        .zip(rules)
                        .all(|(&fp, r)| fp == style_memo::rule_fingerprint(r)))
        } else {
            false
        };

        let relevant_epoch_unchanged = match self.within_root {
            None => {
                layout_epoch == self.last_layout_epoch
                    && structure_epoch == self.last_structure_epoch
            }
            Some(_) => {
                within_epoch == self.last_within_epoch
                    && within_structure_epoch == self.last_within_structure_epoch
            }
        };
        let relevant_structure_changed = match self.within_root {
            None => structure_epoch != self.last_structure_epoch,
            Some(_) => within_structure_epoch != self.last_within_structure_epoch,
        };
        if relevant_structure_changed {
            self.structural_change = true;
        }

        // Fast Path 0: zero DOM/style mutations in our scope and unchanged environment.
        let mut patch_touched_slots: Vec<usize> = Vec::new();
        let mut purged_slots: Vec<usize> = Vec::new();
        let mut buckets_synced = false;
        let any_dom_style_dirty = tree.has_dirty_in_subtree(root_anchor, DIRTY_STYLE_MASK);
        let any_dom_layout_dirty = tree.has_dirty_in_subtree(root_anchor, DIRTY_LAYOUT_MASK);
        if same_rules
            && self.buckets.is_some()
            && anim_custom.is_none()
            && !self.last_had_anim_custom
            && transitions.is_empty()
            && !self.last_had_transitions
            && (!self.last_has_animation || self.last_css_time == css_time)
            && relevant_epoch_unchanged
            && !any_dom_style_dirty
            && !any_dom_layout_dirty
            && (self.always_check_nodes.is_empty() || mutate_gen == self.last_mutate_gen)
        {
            // Verify zero pending match_dirty in our scope (returns O(1) mode==0 when clean).
            // Track slots so a small incremental patch (e.g. :focus / :hover flip) falls
            // through to O(dirty) incremental cascade instead of forcing a full rebuild.
            let (is_clean, buckets_incremental) = self.sync_buckets_patched(
                tree,
                rules,
                has_shadows,
                true,
                &mut patch_touched_slots,
                &mut purged_slots,
            );
            if is_clean {
                self.last_mutate_gen = mutate_gen;
                self.last_css_time = css_time;
                return &self.styles;
            }
            if !buckets_incremental || self.tree_has_counters_or_quotes {
                return self.recalc_full_shared_with_buckets(
                    tree,
                    rules,
                    keyframes,
                    css_time,
                    transitions,
                    viewport,
                    anim_custom,
                    has_shadows,
                );
            }
            buckets_synced = true;
        }

        // Refresh sheet metadata when the stylesheet or environment changed.
        if !same_rules {
            self.refresh_sheet_metadata(rules, css_key, registry, viewport_bits, quirks);
        }

        // Fall back to full Arc-shared walk for cold/sheet-change/counter/
        // transition/custom-property-animation paths. Plain CSS `@keyframes`
        // animations are handled incrementally by dirtying only `animated_nodes`.
        let can_try_incremental = same_rules
            && self.buckets.is_some()
            && !self.tree_has_counters_or_quotes
            && anim_custom.is_none()
            && !self.last_had_anim_custom
            && transitions.is_empty()
            && !self.last_had_transitions;

        if !can_try_incremental {
            return self.recalc_full_shared(
                tree,
                rules,
                keyframes,
                css_time,
                transitions,
                viewport,
                css_key,
                anim_custom,
                has_shadows,
            );
        }

        // Step 1: Incrementally sync per-node rule buckets and capture touched slots.
        if !buckets_synced {
            let (_, buckets_incremental) = self.sync_buckets_patched(
                tree,
                rules,
                has_shadows,
                true,
                &mut patch_touched_slots,
                &mut purged_slots,
            );

            if !buckets_incremental {
                return self.recalc_full_shared_with_buckets(
                    tree,
                    rules,
                    keyframes,
                    css_time,
                    transitions,
                    viewport,
                    anim_custom,
                    has_shadows,
                );
            }
        }

        // Snapshot total styled count BEFORE pruning detached nodes so a large
        // `<main>` swap (e.g. removing 550 of 1,000 elements and inserting 550
        // new ones) budgets against the full page size rather than the shrunk
        // survivor count.
        let pre_prune_len = self.styles.len();

        // Prune detached/removed nodes reported in Pass 1 `purged_slots`.
        if prune_purged_slots(
            tree,
            self.within_root,
            has_shadows,
            &mut purged_slots,
            &mut self.styles,
            &mut self.meta,
            &mut self.pseudo_nodes,
            &mut self.removed_nodes,
        ) {
            self.structural_change = true;
        }

        // Mark any live node whose matched rule list was touched by the patch.
        let patch_touched_in_scope = mark_patch_touched_slots(
            tree,
            &mut patch_touched_slots,
            &self.removed_nodes,
            &self.meta,
        );

        // Mark uncacheable (`dir="auto"`, `<dialog>`, `[popover]`) nodes so
        // they always re-evaluate when mutations occurred.
        if !self.always_check_nodes.is_empty() {
            let meta = &self.meta;
            self.always_check_nodes.retain(|&nid| meta.contains(nid));
            for &nid in &self.always_check_nodes {
                tree.mark_style_dirty(nid, false);
            }
        }

        // When CSS animation time advances, dirty only elements carrying active
        // CSS animations instead of rebuilding the entire style tree.
        if self.last_has_animation && self.last_css_time != css_time {
            let meta = &self.meta;
            self.animated_nodes.retain(|&nid| meta.contains(nid));
            for &nid in &self.animated_nodes {
                tree.mark_style_dirty(nid, false);
            }
            self.last_has_animation = !self.animated_nodes.is_empty();
        }

        // Check if we actually have any dirty style nodes to visit.
        if !tree.has_dirty_in_subtree(root_anchor, DIRTY_STYLE_MASK) {
            // Detached/iframe `within_structure_epoch` is shared across every
            // detached fragment in `DomTree`. When nothing inside `root_anchor`
            // is style-dirty, layout-dirty, purged, or touched by selector
            // matching, an unrelated detached mutation must not mark this
            // iframe structurally changed or trigger a cold rebuild.
            if self.within_root.is_some()
                && !tree.has_dirty_in_subtree(root_anchor, DIRTY_LAYOUT_MASK)
                && self.removed_nodes.is_empty()
                && !patch_touched_in_scope
            {
                self.structural_change = false;
                self.record_dom_stamps(tree, css_time, has_shadows);
                return &self.styles;
            }
            if has_shadows && self.tree_has_slots && self.structural_change {
                return self.recalc_full_shared_with_buckets(
                    tree,
                    rules,
                    keyframes,
                    css_time,
                    transitions,
                    viewport,
                    anim_custom,
                    has_shadows,
                );
            }
            self.record_dom_stamps(tree, css_time, has_shadows);
            if !self.removed_nodes.is_empty() {
                self.style_revision = self.style_revision.wrapping_add(1);
                self.layout_revision = self.layout_revision.wrapping_add(1);
            } else if self.structural_change {
                self.layout_revision = self.layout_revision.wrapping_add(1);
            }
            return &self.styles;
        }

        // Step 2: O(dirty) incremental DFS walk over `root_nodes`.
        let root_nodes: Vec<NodeId> = match self.within_root {
            Some(root) if tree.with_node(root, |n| n.is_element()).unwrap_or(false) => vec![root],
            Some(root) => tree.children(root),
            None => tree.children(tree.document()),
        };

        let buckets = self.buckets.take().expect("buckets checked Some above");
        let cache_persisted = self.share_cache_env.is_some();
        let mut share_cache = if cache_persisted {
            self.share_cache.take().unwrap_or_else(StyleShareCache::new)
        } else {
            StyleShareCache::new()
        };
        let mut visited = 0usize;
        let mut saw_animation = self.last_has_animation;
        let mut saw_counter_or_quote = false;
        let max_budget = pre_prune_len.max(64).saturating_mul(3) / 4 + 32;

        let walk_ok = self.walk_incremental_roots(
            tree,
            rules,
            &buckets,
            keyframes,
            css_time,
            viewport,
            has_shadows,
            &root_nodes,
            &mut share_cache,
            cache_persisted,
            &mut visited,
            max_budget,
            pre_prune_len,
            &mut saw_animation,
            &mut saw_counter_or_quote,
        );
        self.buckets = Some(buckets);
        if cache_persisted {
            self.share_cache = Some(share_cache);
        }
        self.last_incremental_visited = visited;

        if !walk_ok || saw_counter_or_quote {
            // Exceeded dirty threshold or encountered inline counter/quote:
            // finish cleanly with a full Arc-shared walk (reusing buckets!).
            return self.recalc_full_shared_with_buckets(
                tree,
                rules,
                keyframes,
                css_time,
                transitions,
                viewport,
                anim_custom,
                has_shadows,
            );
        }

        // Clear style dirty bits in O(dirty).
        tree.clear_dirty_subtree(root_anchor, DIRTY_STYLE_MASK);
        self.last_has_animation = saw_animation || !self.animated_nodes.is_empty();
        self.record_dom_stamps(tree, css_time, has_shadows);
        if !self.dirty_layout_nodes.is_empty()
            || !self.dirty_paint_nodes.is_empty()
            || !self.removed_nodes.is_empty()
        {
            self.style_revision = self.style_revision.wrapping_add(1);
        }
        if !self.dirty_layout_nodes.is_empty()
            || !self.removed_nodes.is_empty()
            || self.structural_change
        {
            self.layout_revision = self.layout_revision.wrapping_add(1);
        }
        &self.styles
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn walk_incremental_roots(
        &mut self,
        tree: &DomTree,
        rules: &[ParsedRule],
        buckets: &CachedNodeBuckets,
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        viewport: (f32, f32),
        has_shadows: bool,
        root_nodes: &[NodeId],
        share_cache: &mut StyleShareCache,
        cache_persisted: bool,
        visited: &mut usize,
        max_budget: usize,
        pre_prune_len: usize,
        saw_animation: &mut bool,
        saw_counter_or_quote: &mut bool,
    ) -> bool {
        const MAX_DEPTH: usize = 512;

        struct IncFrame {
            nid: NodeId,
            parent_cs: Option<Arc<ComputedStyle>>,
            alt_inherit_slot: Option<NodeId>,
            parent_inherited_changed: bool,
            force_subtree: bool,
            root_fs: f32,
            zoom_accum: f32,
            depth: usize,
            parent_share_id: Option<u64>,
            parent_inherit_face: Option<(u64, bool)>,
            custom_diff_mask: u64,
            parent_non_inh_dirty: bool,
        }

        enum CurStyle<'a> {
            Borrowed(&'a Arc<ComputedStyle>),
            Owned(Arc<ComputedStyle>),
        }
        impl CurStyle<'_> {
            #[inline(always)]
            fn as_arc(&self) -> &Arc<ComputedStyle> {
                match self {
                    Self::Borrowed(a) => a,
                    Self::Owned(a) => a,
                }
            }
        }

        let mut stack: Vec<IncFrame> = Vec::with_capacity(16);
        for &r in root_nodes.iter().rev() {
            stack.push(IncFrame {
                nid: r,
                parent_cs: None,
                alt_inherit_slot: None,
                parent_inherited_changed: false,
                force_subtree: false,
                root_fs: diting_css::DEFAULT_ROOT_FONT_SIZE,
                zoom_accum: 1.0,
                depth: 0,
                parent_share_id: Some(0),
                parent_inherit_face: None,
                custom_diff_mask: 0,
                parent_non_inh_dirty: false,
            });
        }

        let storage_for_pseudo = buckets;
        let has_pseudo = storage_for_pseudo.has_pseudo;
        let has_before_pseudo = has_pseudo && !storage_for_pseudo.node_pseudo[0].is_empty();
        let has_after_pseudo = has_pseudo && !storage_for_pseudo.node_pseudo[1].is_empty();
        let mut staged_updates: Vec<(NodeId, Arc<ComputedStyle>, StyleNodeMeta, bool)> = Vec::new();
        let mut staged_slot_styles: FxHashMap<NodeId, (Arc<ComputedStyle>, bool)> =
            FxHashMap::default();
        let mut force_descend: FxHashSet<NodeId> = FxHashSet::default();
        let mut staged_removed: Vec<NodeId> = Vec::new();
        let mut staged_dirty_layout: Vec<NodeId> = Vec::new();
        let mut staged_dirty_paint: Vec<NodeId> = Vec::new();
        let mut staged_structural = false;
        let mut staged_inline_inherit = false;
        let mut staged_inline_url = false;
        let mut staged_saw_slot = false;
        let mut arc_hashes: FxHashMap<usize, (u64, u64, bool)> = FxHashMap::default();
        let mut custom_swap_memo = CustomSwapMemo::default();
        // Hold ONE shared `DomReadView` across the entire incremental walk
        // (all helpers inside this loop borrow `tree` immutably only):
        // eliminates 3-5 `RefCell::borrow()` calls per visited node AND
        // borrows `tag_str` + `inline_opt` directly with zero `LocalName::clone`
        // or `String` heap allocation per dirty element.
        let view = tree.read_view();
        let node_cap = view.node_slot_count().saturating_add(16);

        while let Some(frame) = stack.pop() {
            if frame.depth > MAX_DEPTH {
                continue;
            }
            let (parent_cs, parent_inherited_changed) =
                if let Some(slot_id) = frame.alt_inherit_slot {
                    if let Some((scs, sinh)) = staged_slot_styles.get(&slot_id) {
                        (
                            Some(Arc::clone(scs)),
                            frame.parent_inherited_changed || *sinh,
                        )
                    } else {
                        (
                            self.styles.get(&slot_id).cloned().or(frame.parent_cs),
                            frame.parent_inherited_changed,
                        )
                    }
                } else {
                    (frame.parent_cs, frame.parent_inherited_changed)
                };
            let bits = view.dirty_bits(frame.nid);
            let force_here = has_shadows && force_descend.contains(&frame.nid);
            let existing_meta = self.meta.get(frame.nid);
            // O(1) clean subtree skip via dense generation-checked `StyleMetaTable`
            // (zero HashMap probe on clean siblings; `self.meta` and `self.styles` are 1:1).
            if existing_meta.is_some()
                && !parent_inherited_changed
                && !frame.force_subtree
                && !force_here
                && (bits & DIRTY_STYLE_MASK) == 0
            {
                continue;
            }
            let existing_cs = existing_meta.and_then(|_| self.styles.get(&frame.nid));
            let is_present = existing_cs.is_some() && existing_meta.is_some();

            let need_self = !is_present
                || parent_inherited_changed
                || frame.force_subtree
                || (bits & (DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE)) != 0;

            let (
                cur_cs,
                child_inherited_changed,
                child_non_inh_changed,
                child_root_fs,
                child_z,
                child_share_id,
                mut child_inherit_face,
                is_html_slot,
                child_custom_diff_mask,
                child_non_inh_dirty,
            ) = if !need_self {
                // This node itself is clean (`is_present` guarantees it is an element);
                // borrow `Arc<ComputedStyle>` without refcount churn on clean ancestors.
                let cs = existing_cs.expect("checked is_present");
                let meta = existing_meta.expect("checked is_present");
                let clean_share_id = if cache_persisted {
                    if meta.share_id != 0 {
                        u64::from(meta.share_id)
                    } else {
                        share_cache.alloc_unique_id()
                    }
                } else {
                    ((Arc::as_ptr(cs) as u64) & ((1u64 << 62) - 1)) | CLEAN_PARENT_TAG
                };
                let clean_face = if cache_persisted && meta.inherit_face_id != 0 {
                    Some((meta.inherit_face_id, meta.inherit_face_var))
                } else {
                    None
                };
                (
                    CurStyle::Borrowed(cs),
                    false,
                    false,
                    f32::from_bits(meta.child_root_fs_bits),
                    f32::from_bits(meta.zoom_accum_bits),
                    Some(clean_share_id),
                    clean_face,
                    false,
                    0u64,
                    false,
                )
            } else if frame.custom_diff_mask != 0
                && is_present
                && !frame.force_subtree
                && !force_here
                && frame.alt_inherit_slot.is_none()
                && (bits & (DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE)) == 0
                && let Some(node) = view.get(frame.nid)
                && let Some(el) = node.as_element()
                && let Some(p_cs) = parent_cs.as_ref()
                && let Some((swapped_cs, swapped_meta)) = try_independent_custom_prop_update(
                    CustomSwapReq {
                        nid: frame.nid,
                        rules,
                        buckets: storage_for_pseudo,
                        old_cs: existing_cs.expect("checked is_present"),
                        old_meta: existing_meta.expect("checked is_present"),
                        parent_cs: p_cs,
                        inline_opt: node.get_attribute_ns("", "style"),
                        live_attr_rev: view.attr_rev(frame.nid),
                        root_fs: frame.root_fs,
                        zoom_accum: frame.zoom_accum,
                        changed_var_mask: frame.custom_diff_mask,
                        parent_non_inh_dirty: frame.parent_non_inh_dirty,
                        parent_has_var_inh: frame.parent_inherit_face.map_or(
                            self.sheet_has_custom_inherit
                                || self.has_inline_inherit
                                || staged_inline_inherit,
                            |(_, v)| v,
                        ),
                        is_html_slot: &*el.ns == "http://www.w3.org/1999/xhtml"
                            && el.local.as_str() == "slot",
                        run_gen: self.run_gen,
                    },
                    share_cache,
                    &mut custom_swap_memo,
                )
            {
                staged_updates.push((frame.nid, Arc::clone(&swapped_cs), swapped_meta, false));
                (
                    CurStyle::Owned(swapped_cs),
                    true,
                    false,
                    frame.root_fs,
                    1.0,
                    Some(share_cache.alloc_unique_id()),
                    None,
                    false,
                    frame.custom_diff_mask,
                    false,
                )
            } else {
                let Some(node) = view.get(frame.nid) else {
                    continue;
                };
                let Some(el) = node.as_element() else {
                    continue;
                };
                let tag_str = el.local.as_str();
                let is_html_ns = &*el.ns == "http://www.w3.org/1999/xhtml";
                let insp = inspect_inc_style_element(
                    tag_str,
                    is_html_ns,
                    node,
                    !self.tree_has_inline_url && !staged_inline_url,
                );
                let is_uncacheable = insp.is_uncacheable;
                let elem_has_inline_inherit = insp.has_inline_inherit;
                let inline_opt = insp.inline_style;
                let share_flags = insp.share_flags;
                let live_attr_rev = view.attr_rev(frame.nid);
                let is_checkable = insp.is_checkable_input;
                let focus_visible = view.is_focus_visible(frame.nid);
                *visited += 1;
                if *visited > max_budget && pre_prune_len > 256 {
                    return false;
                }
                let matched_idx = storage_for_pseudo.get_normal(frame.nid.index());
                if elem_has_inline_inherit {
                    staged_inline_inherit = true;
                }
                if insp.has_inline_url {
                    staged_inline_url = true;
                }

                let mut my_share_id = None;
                let mut my_face: Option<(u64, bool)> = None;
                let parent_key = share_flags.and_then(|_| {
                    share_cache.select_parent_key(
                        rules,
                        matched_idx,
                        inline_opt,
                        frame.parent_share_id,
                        frame.parent_inherit_face,
                    )
                });
                let mut cs = if let (Some(psid), Some(extra_flags)) = (parent_key, share_flags) {
                    let flags = (is_html_ns as u8) | ((focus_visible as u8) << 1) | extra_flags;
                    let sk = ShareKey {
                        parent_share_id: psid,
                        root_fs_bits: frame.root_fs.to_bits(),
                        flags,
                        tag: tag_str,
                        inline_style: inline_opt,
                        matched: matched_idx,
                    };
                    let h = StyleShareCache::key_hash(sk);
                    if let Some((sid, face, hit)) = share_cache.lookup(h, sk) {
                        my_share_id = Some(sid);
                        my_face = face;
                        Arc::clone(hit)
                    } else {
                        let mut computed = diting_css::cascade_element_indexed(
                            tag_str,
                            tree,
                            frame.nid,
                            rules,
                            matched_idx,
                            parent_cs.as_deref(),
                            inline_opt,
                            frame.root_fs,
                            viewport,
                        );
                        computed.zoom_accum = 1.0;
                        let has_var_inh = share_cache.compute_has_var_inherit(
                            rules,
                            matched_idx,
                            inline_opt,
                            frame.parent_inherit_face.is_some_and(|(_, v)| v),
                        );
                        let (sid, face, shared) =
                            share_cache.insert(h, sk, Arc::new(computed), has_var_inh);
                        my_share_id = Some(sid);
                        my_face = face;
                        shared
                    }
                } else {
                    let mut computed = diting_css::cascade_element_indexed(
                        tag_str,
                        tree,
                        frame.nid,
                        rules,
                        matched_idx,
                        parent_cs.as_deref(),
                        inline_opt,
                        frame.root_fs,
                        viewport,
                    );
                    computed.zoom_accum = 1.0;
                    Arc::new(computed)
                };

                if !cs.counter_reset.is_empty()
                    || !cs.counter_increment.is_empty()
                    || cs.quotes.is_some()
                {
                    *saw_counter_or_quote = true;
                    return false;
                }

                if cs.animation.is_some() {
                    *saw_animation = true;
                    sample_inc_animation(
                        &mut cs,
                        rules,
                        matched_idx,
                        inline_opt,
                        parent_cs.as_deref(),
                        keyframes,
                        css_time,
                        frame.root_fs,
                        viewport,
                    );
                    my_share_id = None;
                    my_face = None;
                }

                let raw_z = frame.zoom_accum * cs.zoom_declared.unwrap_or(1.0);
                let z = if raw_z.is_finite() && raw_z > 0.0 {
                    raw_z.clamp(1e-4, 1e4)
                } else {
                    1.0
                };
                let zoomed = (z - 1.0).abs() > f32::EPSILON;

                // Resolve cacheable walk-independent `::before` / `::after` pseudos.
                let mut elem_has_pseudo = false;
                if has_before_pseudo || has_after_pseudo {
                    let slot = frame.nid.index();
                    let b_bucket = if has_before_pseudo {
                        storage_for_pseudo.get_pseudo(0, slot)
                    } else {
                        &[]
                    };
                    let a_bucket = if has_after_pseudo {
                        storage_for_pseudo.get_pseudo(1, slot)
                    } else {
                        &[]
                    };
                    if !b_bucket.is_empty() || !a_bucket.is_empty() {
                        let pcr = &storage_for_pseudo.pseudo_content_rule;
                        let Ok((before, before_shared)) = resolve_inc_pseudo_cached(
                            tree,
                            frame.nid,
                            rules,
                            b_bucket,
                            pcr,
                            &cs,
                            frame.root_fs,
                            viewport,
                            0,
                            my_share_id,
                            share_cache,
                        ) else {
                            *saw_counter_or_quote = true;
                            return false;
                        };
                        let Ok((after, after_shared)) = resolve_inc_pseudo_cached(
                            tree,
                            frame.nid,
                            rules,
                            a_bucket,
                            pcr,
                            &cs,
                            frame.root_fs,
                            viewport,
                            1,
                            my_share_id,
                            share_cache,
                        ) else {
                            *saw_counter_or_quote = true;
                            return false;
                        };
                        if before.is_some() || after.is_some() {
                            elem_has_pseudo = true;
                            if !zoomed
                                && cs.zoom_accum == 1.0
                                && my_share_id.is_some_and(StyleShareCache::is_canonical_id)
                                && before_shared
                                && after_shared
                            {
                                cs = share_cache.get_or_insert_with_pseudos(
                                    my_share_id.expect("checked canonical"),
                                    &cs,
                                    before.as_ref(),
                                    after.as_ref(),
                                );
                            } else {
                                Arc::make_mut(&mut cs).pseudos =
                                    Some(Box::new(diting_css::PseudoPair {
                                        before: before.map(|a| {
                                            Arc::try_unwrap(a).unwrap_or_else(|s| (*s).clone())
                                        }),
                                        after: after.map(|a| {
                                            Arc::try_unwrap(a).unwrap_or_else(|s| (*s).clone())
                                        }),
                                        overflow_extent: None,
                                    }));
                            }
                        }
                    }
                }

                if zoomed {
                    let cs_mut = Arc::make_mut(&mut cs);
                    diting_css::scale_computed_px(cs_mut, z);
                    if let Some(pp) = cs_mut.pseudos.as_mut() {
                        if let Some(b) = pp.before.as_mut() {
                            diting_css::scale_computed_px(b, z);
                        }
                        if let Some(a) = pp.after.as_mut() {
                            diting_css::scale_computed_px(a, z);
                        }
                    }
                    cs_mut.zoom_accum = z;
                } else if cs.zoom_accum != 1.0 {
                    Arc::make_mut(&mut cs).zoom_accum = 1.0;
                }

                let canon_sid = if cache_persisted
                    && my_share_id.is_some_and(StyleShareCache::is_canonical_id)
                {
                    my_share_id.expect("checked canonical") as u32
                } else {
                    0
                };
                let (iface_id, iface_var) = if cache_persisted && !zoomed {
                    my_face.unwrap_or((0, false))
                } else {
                    (0, false)
                };
                let child_root_fs = if parent_cs.is_none() {
                    cs.font_size.unwrap_or(diting_css::DEFAULT_ROOT_FONT_SIZE)
                } else {
                    frame.root_fs
                };
                let (new_layout_hash, new_inherited_hash) = match (&existing_cs, &existing_meta) {
                    (Some(old_cs), Some(old_meta)) if Arc::ptr_eq(old_cs, &cs) => {
                        (old_meta.layout_hash, old_meta.inherited_hash)
                    }
                    _ => {
                        let (lh, ih, _) = lookup_or_compute_hashes(
                            &cs,
                            canon_sid,
                            &mut self.canon_hashes,
                            &mut arc_hashes,
                        );
                        (lh, ih)
                    }
                };

                let idiff = match (&existing_cs, &existing_meta) {
                    (Some(old_cs), Some(old_meta)) => {
                        let any_diff = if (old_meta.layout_hash != new_layout_hash
                            && !is_pure_fixed_cb_toggle_cached(
                                tree,
                                has_shadows,
                                frame.nid,
                                old_cs,
                                &cs,
                                old_meta,
                                canon_sid,
                                elem_has_pseudo,
                                zoomed,
                                &mut self.fixed_cb_cache,
                            ))
                            || (is_checkable
                                && old_meta.attr_rev != live_attr_rev
                                && (bits & DIRTY_LAYOUT_MASK) != 0)
                        {
                            staged_dirty_layout.push(frame.nid);
                            staged_dirty_paint.push(frame.nid);
                            true
                        } else if !Arc::ptr_eq(old_cs, &cs) && old_cs.as_ref() != cs.as_ref() {
                            if is_checkable && old_meta.attr_rev == live_attr_rev {
                                self.pure_live_check_nodes.push(frame.nid);
                            }
                            staged_dirty_paint.push(frame.nid);
                            true
                        } else {
                            if is_checkable
                                && old_meta.attr_rev == live_attr_rev
                                && (bits & DIRTY_LAYOUT_MASK) != 0
                            {
                                self.pure_live_check_nodes.push(frame.nid);
                            }
                            false
                        };
                        classify_inherit_diff(
                            old_cs,
                            &cs,
                            old_meta,
                            new_inherited_hash,
                            child_root_fs,
                            z,
                            any_diff,
                            self.sheet_has_explicit_inherit
                                || self.has_inline_inherit
                                || staged_inline_inherit,
                        )
                    }
                    _ => {
                        staged_dirty_layout.push(frame.nid);
                        staged_dirty_paint.push(frame.nid);
                        staged_structural = true;
                        crate::style_tree_var::InheritDiff {
                            inherited_changed: true,
                            non_inh_changed: false,
                            custom_only_mask: 0,
                            parent_non_inh_dirty: false,
                        }
                    }
                };

                staged_updates.push((
                    frame.nid,
                    Arc::clone(&cs),
                    StyleNodeMeta {
                        layout_hash: new_layout_hash,
                        inherited_hash: new_inherited_hash,
                        child_root_fs_bits: child_root_fs.to_bits(),
                        zoom_accum_bits: z.to_bits(),
                        attr_rev: live_attr_rev,
                        nid_raw: frame.nid.raw(),
                        has_pseudo: elem_has_pseudo,
                        is_uncacheable,
                        has_inline_inherit: elem_has_inline_inherit,
                        last_seen: self.run_gen,
                        share_id: canon_sid,
                        inherit_face_id: iface_id,
                        inherit_face_var: iface_var,
                    },
                    is_uncacheable,
                ));
                (
                    CurStyle::Owned(cs),
                    idiff.inherited_changed,
                    idiff.non_inh_changed,
                    child_root_fs,
                    z,
                    my_share_id,
                    if zoomed { None } else { my_face },
                    is_html_ns && tag_str == "slot",
                    idiff.custom_only_mask,
                    idiff.parent_non_inh_dirty,
                )
            };

            if has_shadows && is_html_slot {
                staged_saw_slot = true;
                if !self.tree_has_slots && (self.structural_change || staged_structural) {
                    return false;
                }
                let slot_inh = child_inherited_changed
                    || child_non_inh_changed
                    || (bits & DIRTY_STYLE_SELF) != 0;
                staged_slot_styles.insert(frame.nid, (Arc::clone(cur_cs.as_arc()), slot_inh));
            }

            let mut sr_force_subtree = false;
            let mut sr_descendant_dirty = false;
            if has_shadows && let Some(sr) = view.shadow_root(frame.nid) {
                let sr_bits = view.dirty_bits(sr);
                sr_force_subtree = (sr_bits & (DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE)) != 0;
                sr_descendant_dirty = (sr_bits & DIRTY_STYLE_MASK) != 0;
                if view.get(frame.nid).is_some_and(|n| n.first_child.is_some())
                    || (is_present && self.tree_has_slots)
                {
                    prepare_shadow_host_for_walk(
                        &view,
                        frame.nid,
                        sr,
                        &self.styles,
                        self.structural_change || staged_structural || sr_force_subtree,
                        &mut force_descend,
                        &mut staged_removed,
                        &mut staged_structural,
                    );
                }
            }

            let has_force_descend = has_shadows && !force_descend.is_empty();
            let child_force_subtree =
                frame.force_subtree || (bits & DIRTY_STYLE_SUBTREE) != 0 || sr_force_subtree;
            let should_descend = child_inherited_changed
                || child_non_inh_changed
                || child_force_subtree
                || (bits & DIRTY_STYLE_DESCENDANT) != 0
                || sr_descendant_dirty
                || force_here
                || (has_force_descend && force_descend.contains(&frame.nid));
            if !should_descend {
                continue;
            }
            let parent_has_var_inh = child_inherit_face.map(|(_, v)| v).unwrap_or_else(|| {
                self.sheet_has_custom_inherit || self.has_inline_inherit || staged_inline_inherit
            });

            // Collect element children (crossing shadow roots & `<slot>` assignments)
            // in reverse order onto DFS stack reusing the active `DomReadView` borrow.
            // `register_inherit_face` runs lazily only when at least one child is pushed.
            let check_slots =
                has_shadows && (self.tree_has_slots || self.structural_change || staged_structural);
            let parent_is_slot = check_slots && view.is_html_slot_element(frame.nid);
            let mut prune_slot_fallbacks = false;
            if parent_is_slot
                && view
                    .assigned_nodes(frame.nid)
                    .is_some_and(|a| !a.is_empty())
            {
                prune_slot_fallbacks = true;
            } else {
                let container = if has_shadows {
                    view.shadow_root(frame.nid).unwrap_or(frame.nid)
                } else {
                    frame.nid
                };
                let mut cur = view.get(container).and_then(|n| n.last_child);
                let mut steps = 0usize;
                let filter_clean = !child_inherited_changed && !child_force_subtree;
                let fast_clean = !self.structural_change
                    && !staged_structural
                    && !sr_force_subtree
                    && !has_force_descend
                    && !parent_is_slot
                    && frame.depth < MAX_DEPTH - 2;
                let push_child = |stack: &mut Vec<IncFrame>,
                                  share_cache: &mut StyleShareCache,
                                  face: &mut Option<(u64, bool)>,
                                  cid: NodeId,
                                  inh: bool,
                                  force_sub: bool,
                                  cmask: u64,
                                  nid_d: bool| {
                    if face.is_none() && cmask == 0 {
                        *face =
                            share_cache.register_inherit_face(cur_cs.as_arc(), parent_has_var_inh);
                    }
                    stack.push(IncFrame {
                        nid: cid,
                        parent_cs: Some(Arc::clone(cur_cs.as_arc())),
                        alt_inherit_slot: None,
                        parent_inherited_changed: inh,
                        force_subtree: force_sub,
                        root_fs: child_root_fs,
                        zoom_accum: child_z,
                        depth: frame.depth + 1,
                        parent_share_id: child_share_id,
                        parent_inherit_face: *face,
                        custom_diff_mask: cmask,
                        parent_non_inh_dirty: nid_d,
                    });
                };
                if !check_slots && !has_force_descend && filter_clean && !child_non_inh_changed {
                    while let Some(cid) = cur {
                        steps += 1;
                        if steps > node_cap {
                            break;
                        }
                        let Some(cn) = view.get(cid) else { break };
                        cur = cn.prev_sibling;
                        if !cn.is_element()
                            || ((view.dirty_bits(cid) & DIRTY_STYLE_MASK) == 0
                                && (fast_clean || self.meta.contains(cid)))
                        {
                            continue;
                        }
                        push_child(
                            &mut stack,
                            share_cache,
                            &mut child_inherit_face,
                            cid,
                            false,
                            false,
                            child_custom_diff_mask,
                            child_non_inh_dirty,
                        );
                    }
                } else {
                    while let Some(cid) = cur {
                        steps += 1;
                        if steps > node_cap {
                            break;
                        }
                        let Some(cn) = view.get(cid) else { break };
                        cur = cn.prev_sibling;
                        let Some(el) = cn.as_element() else {
                            continue;
                        };
                        if check_slots
                            && el.local.as_str() == "slot"
                            && &*el.ns == "http://www.w3.org/1999/xhtml"
                        {
                            let slot_clean = filter_clean
                                && !child_non_inh_changed
                                && (view.dirty_bits(cid) & DIRTY_STYLE_MASK) == 0
                                && !(has_force_descend && force_descend.contains(&cid))
                                && self.meta.contains(cid);
                            let inh = child_inherited_changed || child_non_inh_changed;
                            if let Some(assigned) = view.assigned_nodes(cid) {
                                for a in assigned.into_iter().rev() {
                                    if !view.get(a).is_some_and(|n| n.is_element())
                                        || (slot_clean
                                            && (view.dirty_bits(a) & DIRTY_STYLE_MASK) == 0
                                            && !(has_force_descend && force_descend.contains(&a))
                                            && self.meta.contains(a))
                                    {
                                        continue;
                                    }
                                    stack.push(IncFrame {
                                        nid: a,
                                        parent_cs: Some(Arc::clone(cur_cs.as_arc())),
                                        alt_inherit_slot: Some(cid),
                                        parent_inherited_changed: inh,
                                        force_subtree: child_force_subtree,
                                        root_fs: child_root_fs,
                                        zoom_accum: child_z,
                                        depth: frame.depth + 1,
                                        parent_share_id: None,
                                        parent_inherit_face: None,
                                        custom_diff_mask: 0,
                                        parent_non_inh_dirty: false,
                                    });
                                }
                            }
                            if !slot_clean {
                                push_child(
                                    &mut stack,
                                    share_cache,
                                    &mut child_inherit_face,
                                    cid,
                                    inh,
                                    child_force_subtree,
                                    0,
                                    false,
                                );
                            }
                            continue;
                        }
                        let mut child_inh_flag = child_inherited_changed;
                        if filter_clean && !(has_force_descend && force_descend.contains(&cid)) {
                            let dirty_bits = view.dirty_bits(cid) & DIRTY_STYLE_MASK;
                            if !child_non_inh_changed {
                                if dirty_bits == 0 && (fast_clean || self.meta.contains(cid)) {
                                    continue;
                                }
                            } else if let Some(cm) = self.meta.get(cid) {
                                let uses_non_inh = cm.has_inline_inherit
                                    || !share_cache.can_use_inherit_face(
                                        rules,
                                        storage_for_pseudo.get_normal(cid.index()),
                                        parent_has_var_inh
                                            .then(|| cn.get_attribute_ns("", "style"))
                                            .flatten(),
                                        parent_has_var_inh,
                                    );
                                if uses_non_inh {
                                    child_inh_flag = true;
                                } else if dirty_bits == 0 {
                                    continue;
                                }
                            }
                        } else if has_shadows && child_non_inh_changed {
                            child_inh_flag = true;
                        }
                        push_child(
                            &mut stack,
                            share_cache,
                            &mut child_inherit_face,
                            cid,
                            child_inh_flag,
                            child_force_subtree,
                            child_custom_diff_mask,
                            child_non_inh_dirty,
                        );
                    }
                }
            }
            if prune_slot_fallbacks {
                prune_slot_fallbacks_if_present(
                    tree,
                    frame.nid,
                    &self.styles,
                    &mut staged_removed,
                    &mut staged_structural,
                );
            }
        }
        drop(view);
        if staged_inline_inherit {
            self.has_inline_inherit = true;
        }
        if staged_inline_url {
            self.tree_has_inline_url = true;
        }
        if staged_saw_slot {
            self.tree_has_slots = true;
        }
        if staged_structural {
            self.structural_change = true;
        }
        commit_staged_updates(
            &mut self.styles,
            &mut self.meta,
            &mut self.pseudo_nodes,
            &mut self.animated_nodes,
            &mut self.always_check_nodes,
            &mut self.removed_nodes,
            &mut self.dirty_layout_nodes,
            &mut self.dirty_paint_nodes,
            staged_removed,
            staged_dirty_layout,
            staged_dirty_paint,
            staged_updates,
        );
        *saw_animation = !self.animated_nodes.is_empty();
        true
    }

    /// Synchronize `self.buckets` via `rule_match_sets_*_incremental_patched`.
    /// Returns `(clean_noop, buckets_incremental)`.
    fn sync_buckets_patched(
        &mut self,
        tree: &DomTree,
        rules: &[ParsedRule],
        has_shadows: bool,
        track_slots: bool,
        patch_touched: &mut Vec<usize>,
        purged: &mut Vec<usize>,
    ) -> (bool, bool) {
        let rule_selectors = self.compact_map.match_selectors(rules);
        let eff_key = self.compact_map.match_css_key(self.effective_css_key);
        let expected_rev = self.buckets.as_ref().map(|b| b.match_rev);
        let current_rev = match self.within_root {
            None => tree.main_match_cache_rev(),
            Some(root) => tree.within_match_cache_rev(root),
        };
        let rev_aligned = expected_rev.is_some() && expected_rev == current_rev;
        let mut any_apply_called = false;
        let compact = &self.compact_map;
        let buckets_slot = &mut self.buckets;
        let mut apply = |op: u8, a1: &[usize], a2: &[usize], triples: &[(usize, usize, u32)]| {
            if !rev_aligned {
                return;
            }
            any_apply_called = true;
            if let Some(b) = buckets_slot.as_mut() {
                if compact.is_identity {
                    b.apply_patch_op(op, a1, a2, triples, rules);
                } else {
                    b.apply_patch_op_mapped(op, a1, a2, triples, rules, compact);
                }
            }
            if track_slots {
                match op {
                    0 => {
                        purged.extend_from_slice(a1);
                        patch_touched.extend_from_slice(a1);
                    }
                    1 => patch_touched.extend_from_slice(a2),
                    2..=4 => patch_touched.extend(triples.iter().map(|&(s, _, _)| s)),
                    _ => {}
                }
            }
        };
        let (sets, prev_rev, new_rev, mode) = match self.within_root {
            None => tree.rule_match_sets_incremental_patched(
                &rule_selectors,
                eff_key,
                has_shadows,
                &mut apply,
            ),
            Some(root) => tree.rule_match_sets_within_incremental_patched(
                &rule_selectors,
                root,
                eff_key,
                &mut apply,
            ),
        };
        match (mode, expected_rev) {
            (0, Some(exp)) if exp == new_rev => (true, true),
            (1, Some(exp)) if exp == prev_rev => {
                if let Some(b) = self.buckets.as_mut() {
                    b.finalize_patched(new_rev, sets.hits.len());
                }
                (false, true)
            }
            _ => {
                let new_b = CachedNodeBuckets::build_from_sets_mapped(
                    eff_key,
                    rules,
                    new_rev,
                    &sets,
                    self.compact_map.rule_to_compact_opt(),
                );
                let prev_b = self.buckets.take();
                let recovered = track_slots
                    && !any_apply_called
                    && self.styles.len() > 256
                    && (!has_shadows || !self.tree_has_slots)
                    && prev_b.as_ref().is_some_and(|old_b| {
                        recover_buckets_diff(self, tree, has_shadows, old_b, &new_b, patch_touched)
                    });
                self.buckets = Some(new_b);
                (false, recovered)
            }
        }
    }

    pub(super) fn record_dom_stamps(
        &mut self,
        tree: &DomTree,
        css_time: Option<f64>,
        has_shadows: bool,
    ) {
        self.last_dom_tree_id = tree.tree_id();
        self.last_mutate_gen = tree.mutation_epoch();
        self.last_layout_epoch = tree.layout_epoch();
        self.last_structure_epoch = tree.structure_epoch();
        self.last_within_epoch = tree.within_epoch();
        self.last_within_structure_epoch = tree.within_structure_epoch();
        self.last_quirks = tree.is_quirks();
        self.last_has_shadows = has_shadows;
        self.last_css_time = css_time;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cascade_walk::{CascadeBucketStorage, CascadeWalkCtx, visit};
    use crate::compute_styles_timed;
    use crate::counters::CounterState;
    use crate::style_tree_hash::{
        build_shadowed_rule_mask, effective_rule_selectors, salt_css_key,
    };
    use diting_css::{CssMediaType, parse_stylesheet_full};
    use diting_dom::tree_sink::parse_html;
    use diting_html5ever::LocalName;

    #[test]
    fn style_tree_skips_clean_subtrees_and_matches_cold_across_mutations() {
        let mut items = String::new();
        for i in 0..80 {
            items.push_str(&format!(
                "<li id=\"item-{i}\" class=\"row\"><span class=\"lbl\">item {i}</span></li>"
            ));
        }
        let tree = parse_html(&format!(
            "<html><body><ul id=\"list\">{items}</ul></body></html>"
        ));
        let vp = (800.0, 600.0);
        let css = r#"
            body { font-size: 16px; color: rgb(10, 10, 10); }
            .row { padding: 4px; color: rgb(20, 20, 20); }
            .row.completed { color: rgb(128, 128, 128); }
            .row.completed .lbl { text-decoration: line-through; }
            .row.wide { width: 240px; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());

        let mut st = StyleTree::new(None);
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(10));

        // 1. Clean frame is O(1) with 0 visited nodes.
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(10));
        assert_eq!(st.last_incremental_visited(), 0);
        assert!(st.dirty_layout_nodes.is_empty());
        assert!(st.dirty_paint_nodes.is_empty());

        // 2. Paint-only class toggle on item-42: visits ONLY item-42 + its 1 span
        // (2 nodes out of 163!), reports 0 dirty_layout_nodes, and matches cold bit-for-bit!
        let item42 = tree.get_element_by_id("item-42").unwrap();
        tree.set_attribute_noted(item42, "class", "row completed");
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(10));
        assert!(
            st.last_incremental_visited() <= 3,
            "expected O(dirty) incremental visit, got {}",
            st.last_incremental_visited()
        );
        assert!(
            st.dirty_layout_nodes.is_empty(),
            "color + text-decoration toggle must not dirty layout"
        );
        assert!(!st.dirty_paint_nodes.is_empty());

        let cold = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);
        assert_eq!(st.styles().len(), cold.len());
        for (nid, cs) in &cold {
            assert_eq!(st.styles().get(nid).map(Arc::as_ref), Some(cs));
        }

        // 3. Layout-changing toggle on item-5 (non-inherited `width`) stops descending
        // immediately because `inherited_hash` is unchanged!
        let item5 = tree.get_element_by_id("item-5").unwrap();
        tree.set_attribute_noted(item5, "class", "row wide");
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(10));
        assert_eq!(
            st.last_incremental_visited(),
            1,
            "non-inherited width change must stop descending immediately"
        );
        assert_eq!(st.dirty_layout_nodes, vec![item5]);
        let cold2 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);
        for (nid, cs) in &cold2 {
            assert_eq!(st.styles().get(nid).map(Arc::as_ref), Some(cs));
        }

        // 4. Child add + child remove match cold bit-for-bit.
        let list = tree.get_element_by_id("list").unwrap();
        let added = tree.new_plain_html_element(LocalName::from("li"), false);
        tree.set_attribute_noted(added, "class", "row wide");
        tree.append_child(list, added);
        let item0 = tree.get_element_by_id("item-0").unwrap();
        tree.remove(item0);
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(10));
        assert!(st.removed_nodes.contains(&item0));
        let cold3 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);
        assert_eq!(st.styles().len(), cold3.len());
        for (nid, cs) in &cold3 {
            assert_eq!(st.styles().get(nid).map(Arc::as_ref), Some(cs));
        }
    }

    #[test]
    #[ignore = "profiling harness for Speedometer Complex-DOM and NewsSite-Nuxt"]
    fn profile_complex_dom_and_newssite_style_tree() {
        use std::path::Path;
        use std::time::Instant;
        let spd = Path::new(
            "/Users/sophiehe/.gemini/antigravity-cli/brain/e8815681-9feb-4214-8981-e033ad3a1ea1/scratch/Speedometer",
        );
        let preact_dir = spd.join("resources/todomvc/architecture-examples/preact-complex/dist");
        if !preact_dir.exists() {
            eprintln!("Speedometer dir missing, skipping");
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

        // Measure sub-phases independently using the production shadowed-suppressed path!
        let shadowed_mask = build_shadowed_rule_mask(&rules);
        let rule_sels = effective_rule_selectors(&rules, shadowed_mask.as_deref());
        let match_key = salt_css_key(0x1234_5678, shadowed_mask.is_some());
        let t_m0 = Instant::now();
        let (sets, _, rev, _) = tree.rule_match_sets_within_incremental_patched(
            &rule_sels,
            html_el,
            match_key,
            |_, _, _, _| {},
        );
        let d_match = t_m0.elapsed();

        let t_b0 = Instant::now();
        let buckets = CachedNodeBuckets::build_from_sets(match_key, &rules, rev, &sets);
        let d_buckets = t_b0.elapsed();
        let total_bucket_entries = buckets.total_matched_entries();

        // Walk WITH memo (current StyleTree path)
        let storage_memo = CascadeBucketStorage::CachedIframe(html_el, buckets);
        let walk_ctx = CascadeWalkCtx {
            tree: &tree,
            rules: &rules,
            buckets: &storage_memo,
            has_pseudo: storage_memo.has_pseudo(),
            has_shadows: false,
            keyframes: &kf,
            css_time: None,
            gated: None,
            viewport: vp,
            styles_trace: false,
            anim_custom: None,
        };
        let t_mb0 = Instant::now();
        let mut memo = Some(style_memo::MemoRun::begin(
            &tree,
            &rules,
            vp,
            Some(0x1234_5678),
            Some(html_el),
        ));
        let d_memo_begin = t_mb0.elapsed();

        let mut fresh_memo: SharedStyleMap = FxHashMap::default();
        let mut counters = CounterState::default();
        let t_w0 = Instant::now();
        visit(
            &walk_ctx,
            html_el,
            None,
            diting_css::DEFAULT_ROOT_FONT_SIZE,
            &mut fresh_memo,
            &mut counters,
            0,
            1.0,
            &mut memo,
            Some(style_memo::ROOT_PARENT),
        );
        let d_walk_with_memo = t_w0.elapsed();

        let t_mf0 = Instant::now();
        if let Some(m) = memo {
            m.finish(&tree, true);
        }
        let d_memo_finish = t_mf0.elapsed();

        // Count unique Arc<ComputedStyle> pointers!
        let unique_arcs: FxHashSet<usize> = fresh_memo
            .values()
            .map(|a| Arc::as_ptr(a) as usize)
            .collect();

        // Walk WITHOUT memo on the exact same storage (with trace counters on!)
        crate::cascade_walk::reset_styles_trace_counters();
        let walk_ctx_traced = CascadeWalkCtx {
            styles_trace: true,
            ..walk_ctx
        };
        let mut fresh_nomemo: SharedStyleMap = FxHashMap::default();
        let mut counters2 = CounterState::default();
        let mut no_memo: Option<style_memo::MemoRun> = None;
        let t_w1 = Instant::now();
        visit(
            &walk_ctx_traced,
            html_el,
            None,
            diting_css::DEFAULT_ROOT_FONT_SIZE,
            &mut fresh_nomemo,
            &mut counters2,
            0,
            1.0,
            &mut no_memo,
            Some(style_memo::ROOT_PARENT),
        );
        let d_walk_no_memo = t_w1.elapsed();
        let (a_cas, a_pse, a_ch, _, _) = crate::cascade_walk::read_styles_trace_counters();
        eprintln!(
            "walk_no_memo breakdown: total={:?} cascade={:?} pseudo={:?} children={:?}",
            d_walk_no_memo,
            std::time::Duration::from_nanos(a_cas),
            std::time::Duration::from_nanos(a_pse),
            std::time::Duration::from_nanos(a_ch),
        );
        // Time individual cascade_element_indexed calls on the top unique-style elements!
        {
            let v = tree.read_view();
            let mut slow_elems: Vec<(std::time::Duration, String, usize, bool)> = Vec::new();
            let mut seen_arcs: FxHashSet<usize> = FxHashSet::default();
            for (&nid, arc) in &fresh_nomemo {
                if !seen_arcs.insert(Arc::as_ptr(arc) as usize) {
                    continue;
                }
                let Some(node) = v.get(nid) else { continue };
                let Some(el) = node.as_element() else {
                    continue;
                };
                let matched = storage_memo.get_normal(nid.index());
                let p_cs = node
                    .parent
                    .and_then(|p| fresh_nomemo.get(&p))
                    .map(Arc::as_ref);
                let inline = node.get_attribute_ns("", "style");
                let tc = Instant::now();
                let _ = diting_css::cascade_element_indexed(
                    el.local.as_str(),
                    &tree,
                    nid,
                    &rules,
                    matched,
                    p_cs,
                    inline,
                    16.0,
                    vp,
                );
                let dt = tc.elapsed();
                let cls = node.get_attribute("class").unwrap_or("");
                let label = format!(
                    "<{} class=\"{}\">",
                    el.local.as_str(),
                    &cls[..cls.len().min(40)]
                );
                slow_elems.push((dt, label, matched.len(), inline.is_some()));
            }
            slow_elems.sort_unstable_by_key(|x| std::cmp::Reverse(x.0));
            let sum_unique: std::time::Duration = slow_elems.iter().map(|x| x.0).sum();
            eprintln!(
                "Sum of 1x cascade_element_indexed across all {} unique_arcs = {:?}",
                slow_elems.len(),
                sum_unique
            );
            eprintln!("Top 15 slowest unique_arc elements:");
            for (dt, lbl, mlen, has_inl) in slow_elems.iter().take(15) {
                eprintln!("  {dt:?} matched={mlen} inline={has_inl} {lbl}");
            }
        }

        // Inspect WHICH elements missed StyleShareCache (top tags/classes among unique_arcs)
        let mut by_tag_unique: FxHashMap<String, (usize, usize, usize)> = FxHashMap::default();
        let mut unique_seen: FxHashSet<usize> = FxHashSet::default();
        let mut max_matched_len = 0usize;
        let mut over_50_matched = 0usize;
        {
            let v = tree.read_view();
            for (&nid, arc) in &fresh_memo {
                let tag = v
                    .get(nid)
                    .and_then(|n| n.as_element())
                    .map(|e| e.local.as_str().to_string())
                    .unwrap_or_default();
                let mlen = storage_memo.get_normal(nid.index()).len();
                max_matched_len = max_matched_len.max(mlen);
                if mlen > 50 {
                    over_50_matched += 1;
                }
                let is_new = unique_seen.insert(Arc::as_ptr(arc) as usize);
                let e = by_tag_unique.entry(tag).or_default();
                e.0 += 1; // total elems
                if is_new {
                    e.1 += 1; // unique arcs
                }
                e.2 += mlen;
            }
        }
        let mut tag_rows: Vec<(String, usize, usize, usize)> = by_tag_unique
            .into_iter()
            .map(|(t, (a, b, c))| (t, a, b, c))
            .collect();
        tag_rows.sort_unstable_by_key(|r| std::cmp::Reverse(r.2));
        eprintln!(
            "Top tags by unique_arcs (tag, total, unique_arcs, sum_matched): max_matched={max_matched_len} elems_over_50={over_50_matched}"
        );
        for r in tag_rows.iter().take(15) {
            eprintln!("  {:?}", r);
        }

        // Measure post-pass hashing cost over all 6624 elements
        let t_p0 = Instant::now();
        let mut arc_h: FxHashMap<usize, (u64, u64)> = FxHashMap::default();
        for new_cs in fresh_memo.values() {
            let ptr_key = Arc::as_ptr(new_cs) as usize;
            arc_h.entry(ptr_key).or_insert_with(|| {
                (
                    style_memo::style_layout_fields_hash(new_cs),
                    style_inherited_hash(new_cs),
                )
            });
        }
        eprintln!(
            "post-pass arc_hashes ({} unique arcs): {:?}",
            arc_h.len(),
            t_p0.elapsed()
        );
        let t_p1 = Instant::now();
        let mut all_h = 0u64;
        for new_cs in fresh_memo.values() {
            all_h ^= style_memo::style_layout_fields_hash(new_cs);
        }
        eprintln!(
            "un-deduped style_layout_fields_hash ({} elems, sink={all_h}): {:?}",
            fresh_memo.len(),
            t_p1.elapsed()
        );

        // Now measure full cold StyleTree::recalc_incremental on a fresh tree
        let tree2 = parse_html(&html);
        let html_el2 = tree2.query_selector("html").unwrap().unwrap();
        let body_el2 = tree2.query_selector("body").unwrap().unwrap();
        let todo_list = tree2
            .query_selector(".todo-list")
            .unwrap()
            .unwrap_or_else(|| {
                let ul = tree2.new_plain_html_element(LocalName::from("ul"), false);
                tree2.set_attribute_noted(ul, "class", "todo-list");
                tree2.append_child(body_el2, ul);
                ul
            });
        tree2.detach(html_el2);
        tree2.set_subdoc_root(html_el2, true);
        let mut st = StyleTree::new(Some(html_el2));
        let t_st0 = Instant::now();
        let _ = st.recalc_incremental(&tree2, &rules, &kf, None, &[], vp, Some(0x1234_5678));
        let d_st_cold = t_st0.elapsed();

        // Verify 100% bit-for-bit parity of all 6,624 elements against cold uncached cascade!
        let oracle =
            crate::compute_styles_timed_within(&tree2, &rules, &kf, None, html_el2, &[], vp);
        assert_eq!(st.styles().len(), oracle.len(), "element count parity");
        for (nid, expected) in &oracle {
            let got = st.styles().get(nid).map(Arc::as_ref).expect("node styled");
            assert_eq!(got, expected, "style parity mismatch on {nid:?}");
        }

        eprintln!("=== COMPLEX-DOM STYLE_TREE PROFILE ===");
        eprintln!(
            "rules={} styled_elems={} unique_arcs={} total_bucket_entries={}",
            rules.len(),
            fresh_memo.len(),
            unique_arcs.len(),
            total_bucket_entries
        );
        eprintln!(
            "subphases: match={:?} buckets_build={:?} memo_begin={:?} walk_with_memo={:?} memo_finish={:?} | walk_no_memo={:?}",
            d_match, d_buckets, d_memo_begin, d_walk_with_memo, d_memo_finish, d_walk_no_memo
        );
        eprintln!("TOTAL StyleTree::recalc_incremental COLD = {:?}", d_st_cold);

        // Simulate Adding 100 items + Completing 100 items + Deleting 100 items
        let mut items = Vec::new();
        for i in 0..100 {
            let li = tree2.new_plain_html_element(LocalName::from("li"), false);
            let div = tree2.new_plain_html_element(LocalName::from("div"), false);
            tree2.set_attribute_noted(div, "class", "view");
            let chk = tree2.new_plain_html_element(LocalName::from("input"), false);
            tree2.set_attribute_noted(chk, "class", "toggle");
            tree2.set_attribute_noted(chk, "type", "checkbox");
            let lbl = tree2.new_plain_html_element(LocalName::from("label"), false);
            tree2.append_text(lbl, &format!("Todo {i}"));
            let btn = tree2.new_plain_html_element(LocalName::from("button"), false);
            tree2.set_attribute_noted(btn, "class", "destroy");
            tree2.append_child(div, chk);
            tree2.append_child(div, lbl);
            tree2.append_child(div, btn);
            tree2.append_child(li, div);
            tree2.append_child(todo_list, li);
            items.push((li, chk));
        }
        let t_add = Instant::now();
        let _ = st.recalc_incremental(&tree2, &rules, &kf, None, &[], vp, Some(0x1234_5678));
        eprintln!(
            "Complex-DOM +100 items: {:?} visited={} full={}",
            t_add.elapsed(),
            st.last_incremental_visited(),
            st.full_rebuild_last_sync
        );

        for &(li, chk) in &items {
            tree2.set_attribute_noted(li, "class", "completed");
            tree2.with_node_mut(chk, |n| {
                if let diting_dom::tree::NodeData::Element { live_checked, .. } = &mut n.data {
                    *live_checked = Some(true);
                }
            });
            tree2.note_live_change_for(chk);
        }
        let t_comp = Instant::now();
        let _ = st.recalc_incremental(&tree2, &rules, &kf, None, &[], vp, Some(0x1234_5678));
        eprintln!(
            "Complex-DOM complete 100 items: {:?} visited={} full={}",
            t_comp.elapsed(),
            st.last_incremental_visited(),
            st.full_rebuild_last_sync
        );

        for &(li, _) in &items {
            tree2.remove(li);
        }
        let t_del = Instant::now();
        let _ = st.recalc_incremental(&tree2, &rules, &kf, None, &[], vp, Some(0x1234_5678));
        eprintln!(
            "Complex-DOM delete 100 items: {:?} visited={} full={}",
            t_del.elapsed(),
            st.last_incremental_visited(),
            st.full_rebuild_last_sync
        );

        // === NewsSite-Nuxt 150x toggle profile ===
        let nuxt_css_path = spd.join("resources/newssite/news-nuxt/dist/_nuxt/entry.4163a698.css");
        if nuxt_css_path.exists() {
            let nuxt_css = std::fs::read_to_string(&nuxt_css_path).unwrap();
            let (n_rules, n_kf, _) =
                parse_stylesheet_full(&nuxt_css, vp, CssMediaType::Screen, &Default::default());
            // Build realistic ~850-element / 1242-node NewsSite-Nuxt DOM
            let mut body_html = String::from(
                r##"<div id="__nuxt"><header class="_header_1"><nav class="_navbar_1">
                <input type="checkbox" id="_navbar-toggle_19jec_1" class="_navbar-toggle_1">
                <label for="_navbar-toggle_19jec_1" class="_navbar-label_19jec_19"><div><span><span></span><span></span><span></span></span></div></label>
                <div class="_navbar-content_19jec_54"><ul class="_navbar-list_1">
                <li class="_navbar-item_19jec_69">
                  <input type="checkbox" id="navbar-dropdown-toggle" class="_dropdown-toggle_q5jug_8">
                  <label for="navbar-dropdown-toggle" class="_dropdown-label_q5jug_21"><div><span><span></span><span></span></span></div></label>
                  <ul class="_dropdown-content_q5jug_58"><li class="_navbar-dropdown-item_19jec_81"><a href="#us">US</a></li><li class="_navbar-dropdown-item_19jec_81"><a href="#world">World</a></li></ul>
                </li></ul></div></nav></header><main>"##,
            );
            for i in 0..120 {
                body_html.push_str(&format!(
                    r##"<article class="_article_1"><div class="_article-header_1"><h2><a href="#a{i}">Headline {i}</a></h2></div><ul class="_article-list_1esiw_153"><li class="_article-list-item_1esiw_161"><span class="text">Body {i}</span></li><li class="_article-list-item_1esiw_161"><span class="text">More {i}</span></li></ul></article>"##
                ));
            }
            body_html.push_str("</main></div>");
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
            let mut nst = StyleTree::new(Some(nroot));
            let t_nc = Instant::now();
            let _ = nst.recalc_incremental(&ntree, &n_rules, &n_kf, None, &[], vp, Some(0x9999));
            let d_nc = t_nc.elapsed();

            let mut checked = false;
            let mut total_150 = std::time::Duration::ZERO;
            let mut total_buckets = std::time::Duration::ZERO;
            for _ in 0..150 {
                checked = !checked;
                ntree.with_node_mut(toggle, |n| {
                    if let diting_dom::tree::NodeData::Element { live_checked, .. } = &mut n.data {
                        *live_checked = Some(checked);
                    }
                });
                ntree.note_live_change_for(toggle);
                let ts = Instant::now();
                let _ =
                    nst.recalc_incremental(&ntree, &n_rules, &n_kf, None, &[], vp, Some(0x9999));
                total_150 += ts.elapsed();
            }
            // Measure 150x bucket sync alone
            let n_sels: Vec<&str> = n_rules.iter().map(|r| r.selector.as_str()).collect();
            for _ in 0..150 {
                checked = !checked;
                ntree.with_node_mut(toggle, |n| {
                    if let diting_dom::tree::NodeData::Element { live_checked, .. } = &mut n.data {
                        *live_checked = Some(checked);
                    }
                });
                ntree.note_live_change_for(toggle);
                let tb = Instant::now();
                let _ = ntree.rule_match_sets_within_incremental_patched(
                    &n_sels,
                    nroot,
                    0x9999,
                    |_, _, _, _| {},
                );
                total_buckets += tb.elapsed();
            }
            eprintln!("=== NEWSSITE-NUXT PROFILE ===");
            eprintln!(
                "rules={} styled_elems={} cold={:?} 150x_recalc={:?} ({:?}/step) 150x_match={:?} ({:?}/step)",
                n_rules.len(),
                nst.styles().len(),
                d_nc,
                total_150,
                total_150 / 150,
                total_buckets,
                total_buckets / 150
            );
        }
    }

    #[test]
    fn shadowed_duplicates_nested_depth_inline_and_pseudo_sharing_match_cold_oracle() {
        // Synthetic Complex-DOM-shaped fixture:
        // - 100 identical duplicate SVG <style> rules (`.svg-fill { fill: #464646 }`)
        //   plus an intervening override rule verifying LAST identical rule wins
        // - Deeply nested identical TreeView `<ul><li><a><svg><path style="fill:#464646">`
        // - Element-independent `::before` pseudo (`content: ""`) shared across all `<a>`
        // - Element-dependent `::after` pseudo (`content: attr(data-tag)`) NEVER cross-shared!
        // - Explicit `style="color: INHERIT"` (uppercase ASCII) detected zero-alloc
        let mut css = String::from(
            r#"
            :root { --accent: rgb(10, 20, 30); color: rgb(20, 20, 20); font-size: 14px; }
            .tv { padding-left: 8px; }
            .tv-item { margin: 2px; }
            .tv-link { color: var(--accent); display: block; }
            .tv-link::before { content: ""; display: inline-block; width: 4px; height: 4px; }
            .badge::after { content: attr(data-tag); }
            .svg-fill { fill: rgb(70, 70, 70); }
            .override-fill { fill: rgb(200, 0, 0); }
            "#,
        );
        // Append 100 identical `.svg-fill` rules AFTER `.override-fill` so `.svg-fill`
        // (last copy) wins over `.override-fill` at equal specificity!
        for _ in 0..100 {
            css.push_str(".svg-fill { fill: rgb(70, 70, 70); }\n");
        }

        let mut body = String::from(r#"<div class="root">"#);
        // 4 nested levels of identical TreeView branches + inline-styled paths + attr() badges
        let mut open = String::new();
        let mut close = String::new();
        for lvl in 0..5 {
            open.push_str(&format!(
                r#"<ul class="tv"><li class="tv-item"><a class="tv-link"><svg><path class="svg-fill override-fill"/><path style="fill:#464646"/><rect class="svg-fill"/></svg><span class="badge" data-tag="L{lvl}">x</span></a>"#
            ));
            close.push_str("</li></ul>");
        }
        for _ in 0..6 {
            body.push_str(&open);
            body.push_str(&close);
        }
        body.push_str(r#"<div id="inh-box" style="color: INHERIT"><span>child</span></div></div>"#);

        let tree = parse_html(&format!("<!DOCTYPE html><html><body>{body}</body></html>"));
        let root = tree.query_selector("html").unwrap().unwrap();
        let inh_box = tree.query_selector("#inh-box").unwrap().unwrap();
        tree.detach(root);
        tree.set_subdoc_root(root, true);

        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full(&css, vp, CssMediaType::Screen, &Default::default());
        assert!(rules.len() > 100);

        let mut st = StyleTree::new(Some(root));
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(555));
        assert!(
            st.has_inline_inherit,
            "uppercase `INHERIT` in inline style must be detected"
        );

        let oracle = crate::compute_styles_timed_within(&tree, &rules, &kf, None, root, &[], vp);
        assert_eq!(st.styles().len(), oracle.len());
        for (nid, expected) in &oracle {
            let got = st.styles().get(nid).map(Arc::as_ref).expect("styled");
            assert_eq!(got, expected, "cold style parity mismatch on {nid:?}");
        }

        // Verify `::after` with `attr(data-tag)` preserved distinct resolved strings!
        let mut seen_tags = FxHashSet::default();
        for cs in st.styles().values() {
            if let Some(after) = cs.pseudos.as_deref().and_then(|p| p.after.as_ref())
                && let Some(txt) = after.content_resolved.as_deref()
            {
                seen_tags.insert(txt.to_string());
            }
        }
        assert_eq!(
            seen_tags.len(),
            5,
            "attr(data-tag) pseudos must never cross-share across distinct attributes"
        );

        // Verify substantial Arc sharing across identical nested `<a>`, `<path>`, `<rect>` nodes!
        let unique_arcs: FxHashSet<usize> = st
            .styles()
            .values()
            .map(|a| Arc::as_ptr(a) as usize)
            .collect();
        assert!(
            unique_arcs.len() * 3 < st.styles().len(),
            "expected >3x Arc sharing across nested TreeView + pseudos + inline paths, got {}/{}",
            unique_arcs.len(),
            st.styles().len()
        );

        // Incremental mutation on `#inh-box` must match cold oracle bit-for-bit!
        tree.set_attribute_noted(inh_box, "style", "color: rgb(1, 2, 3)");
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(555));
        let oracle2 = crate::compute_styles_timed_within(&tree, &rules, &kf, None, root, &[], vp);
        assert_eq!(st.styles().len(), oracle2.len());
        for (nid, expected) in &oracle2 {
            let got = st.styles().get(nid).map(Arc::as_ref).expect("styled");
            assert_eq!(got, expected, "incremental parity mismatch on {nid:?}");
        }
    }

    #[test]
    fn inherit_face_sharing_and_explicit_inherit_isolation() {
        let css = r#"
            :root { color: rgb(15, 25, 35); font-size: 16px; font-family: sans-serif; }
            .p1 { width: 120px; height: 40px; padding: 4px; border-left: 2px solid red; }
            .p2 { width: 260px; height: 90px; padding: 12px; border-left: 6px solid blue; }
            .p2.tall { height: 150px; }
            .var-scope-a { --w: 111px; }
            .var-scope-b { --w: 222px; }
            .btn { color: inherit; font-family: inherit; padding: 6px; }
            .h-inh { height: inherit; }
            .bw-var-fb { border-left-width: var(--missing, inherit); }
            .w-var { width: var(--w); }
            .all-inh { all: inherit; }
        "#;
        let html = r#"<!DOCTYPE html><html><body>
            <div id="p1" class="p1">
                <button id="b1" class="btn">One</button>
                <span id="h1" class="h-inh">H1</span>
                <span id="bw1" class="bw-var-fb">BW1</span>
                <span id="all1" class="all-inh">ALL1</span>
                <div id="sib1" class="btn"><span>clean</span></div>
            </div>
            <div id="p2" class="p2">
                <button id="b2" class="btn">Two</button>
                <span id="h2" class="h-inh"><em id="deep-target">H2</em></span>
                <span id="bw2" class="bw-var-fb">BW2</span>
                <span id="all2" class="all-inh">ALL2</span>
                <div id="sib2" class="btn"><span>clean</span></div>
            </div>
            <div class="var-scope-a"><span id="vw1" class="w-var">W1</span></div>
            <div class="var-scope-b"><span id="vw2" class="w-var">W2</span></div>
            <div class="p1"><span id="inl1" style="width: inherit">I1</span></div>
            <div class="p2"><span id="inl2" style="width: inherit">I2</span></div>
            <table><tr>
                <td id="td1">a</td><td id="td2">b</td><td id="tdw" width="100">c</td>
            </tr></table>
            <div id="inputs">
                <input id="chk1" type="checkbox"><input id="chk2" type="checkbox">
                <input id="hid" type="hidden"><input id="tel" type="tel">
                <span id="hdisp1" hidden>x</span><span id="hdisp2" hidden="">y</span>
                <span id="huf" hidden="until-found">z</span>
            </div>
        </body></html>"#;

        let tree = parse_html(html);
        let root = tree.query_selector("html").unwrap().unwrap();
        let p2 = tree.query_selector("#p2").unwrap().unwrap();
        let b1 = tree.query_selector("#b1").unwrap().unwrap();
        let b2 = tree.query_selector("#b2").unwrap().unwrap();
        let h1 = tree.query_selector("#h1").unwrap().unwrap();
        let h2 = tree.query_selector("#h2").unwrap().unwrap();
        let bw1 = tree.query_selector("#bw1").unwrap().unwrap();
        let bw2 = tree.query_selector("#bw2").unwrap().unwrap();
        let all1 = tree.query_selector("#all1").unwrap().unwrap();
        let all2 = tree.query_selector("#all2").unwrap().unwrap();
        let vw1 = tree.query_selector("#vw1").unwrap().unwrap();
        let vw2 = tree.query_selector("#vw2").unwrap().unwrap();
        let inl1 = tree.query_selector("#inl1").unwrap().unwrap();
        let inl2 = tree.query_selector("#inl2").unwrap().unwrap();
        let td1 = tree.query_selector("#td1").unwrap().unwrap();
        let td2 = tree.query_selector("#td2").unwrap().unwrap();
        let tdw = tree.query_selector("#tdw").unwrap().unwrap();
        let chk1 = tree.query_selector("#chk1").unwrap().unwrap();
        let chk2 = tree.query_selector("#chk2").unwrap().unwrap();
        let hid = tree.query_selector("#hid").unwrap().unwrap();
        let hdisp1 = tree.query_selector("#hdisp1").unwrap().unwrap();
        let hdisp2 = tree.query_selector("#hdisp2").unwrap().unwrap();
        let huf = tree.query_selector("#huf").unwrap().unwrap();
        let deep_target = tree.query_selector("#deep-target").unwrap().unwrap();
        tree.detach(root);
        tree.set_subdoc_root(root, true);

        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let mut st = StyleTree::new(Some(root));
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(777));

        // 1. Exact parity against cold uncached oracle on every node.
        let oracle = crate::compute_styles_timed_within(&tree, &rules, &kf, None, root, &[], vp);
        assert_eq!(st.styles().len(), oracle.len());
        for (nid, expected) in &oracle {
            let got = st.styles().get(nid).map(Arc::as_ref).expect("styled");
            assert_eq!(got, expected, "cold parity mismatch on {nid:?}");
        }

        // 2. Children under parents with different non-inherited styles SHARE via inherit_face_id!
        assert!(
            Arc::ptr_eq(&st.styles()[&b1], &st.styles()[&b2]),
            "buttons with inherited-only `color:inherit;font-family:inherit` must share across parents with different padding/width"
        );
        assert!(Arc::ptr_eq(&st.styles()[&td1], &st.styles()[&td2]));
        assert!(!Arc::ptr_eq(&st.styles()[&td1], &st.styles()[&tdw]));
        assert!(Arc::ptr_eq(&st.styles()[&chk1], &st.styles()[&chk2]));
        assert!(!Arc::ptr_eq(&st.styles()[&chk1], &st.styles()[&hid]));
        assert!(Arc::ptr_eq(&st.styles()[&hdisp1], &st.styles()[&hdisp2]));
        assert!(!Arc::ptr_eq(&st.styles()[&hdisp1], &st.styles()[&huf]));

        // 3. Explicit non-inherited `inherit` / `var(--missing, inherit)` / `all: inherit` / inline `width: inherit` / distinct `--w` stay isolated!
        assert_ne!(st.styles()[&h1].height, st.styles()[&h2].height);
        assert_ne!(
            st.styles()[&bw1].border_width.left,
            st.styles()[&bw2].border_width.left
        );
        assert_ne!(
            st.styles()[&all1].padding.left,
            st.styles()[&all2].padding.left
        );
        assert_ne!(st.styles()[&vw1].width, st.styles()[&vw2].width);
        assert_ne!(st.styles()[&inl1].width, st.styles()[&inl2].width);

        // 4. Incremental non-inherited parent change (`p2` height 90px -> 150px)
        //    plus a dirty grandchild under `h2` (`DIRTY_STYLE_DESCENDANT` on `h2`)
        //    MUST update `h2`'s inherited height while skipping clean siblings (`b2`, `sib2`)!
        tree.set_attribute_noted(p2, "class", "p2 tall");
        tree.set_attribute_noted(deep_target, "style", "font-weight: 700");
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(777));
        assert!(!st.full_rebuild_last_sync);
        let oracle2 = crate::compute_styles_timed_within(&tree, &rules, &kf, None, root, &[], vp);
        assert_eq!(st.styles().len(), oracle2.len());
        for (nid, expected) in &oracle2 {
            let got = st.styles().get(nid).map(Arc::as_ref).expect("styled");
            assert_eq!(got, expected, "incremental parity mismatch on {nid:?}");
        }
        assert_eq!(st.styles()[&h2].height, Some(diting_css::Length::Px(150.0)));
        // `p2`, `h2`, `deep_target`, `bw2`, `all2` visited — NOT `b2` or `sib2`!
        assert!(
            st.last_incremental_visited() <= 6,
            "clean non-inheriting siblings should be skipped when only parent height changed; visited={}",
            st.last_incremental_visited()
        );
    }

    #[test]
    fn unused_counter_or_quotes_rule_keeps_incremental_recalc_active() {
        let mut items = String::new();
        for i in 0..300 {
            items.push_str(&format!(r#"<div class="row" id="r{i}">item {i}</div>"#));
        }
        let html = format!("<!doctype html><html><body><div id='app'>{items}</div></body></html>");
        // Global UI bundle declares counter-reset & quotes on unused selectors
        // (AntDesign/Fusion pattern) plus 200 custom properties on :root.
        let mut root_vars = String::new();
        for i in 0..200 {
            root_vars.push_str(&format!("--tok-{i}: {i}px;"));
        }
        let css = format!(
            ":root {{ {root_vars} }} \
             .unused-steps {{ counter-reset: step; quotes: '\"' '\"'; }} \
             .row {{ padding: 4px; color: #333; }} \
             .row.hi {{ color: #f00; }}"
        );
        let tree = parse_html(&html);
        let vp = (1280.0, 800.0);
        let (rules, kf, _) =
            parse_stylesheet_full(&css, vp, CssMediaType::Screen, &Default::default());
        let mut st = StyleTree::new(None);
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(888));

        let target = tree.query_selector("#r42").unwrap().unwrap();
        tree.set_attribute_noted(target, "class", "row hi");
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(888));
        assert!(
            !st.full_rebuild_last_sync,
            "unused counter/quotes rule must not force full rebuild"
        );
        assert!(
            st.last_incremental_visited() <= 4,
            "mutating one leaf should visit O(1) nodes, visited={}",
            st.last_incremental_visited()
        );
        assert_eq!(
            st.styles()[&target].color,
            Some(diting_css::Color(255, 0, 0, 255))
        );
    }

    #[test]
    fn css_animation_time_advance_updates_only_animated_nodes_incrementally() {
        let mut items = String::new();
        for i in 0..300 {
            items.push_str(&format!(r#"<div class="row" id="r{i}">item {i}</div>"#));
        }
        let html = format!(
            "<!doctype html><html><body><div id='spin' class='spin'></div>{items}</body></html>"
        );
        let css = "@keyframes fade { from { opacity: 0; } to { opacity: 1; } } \
                   .spin { animation: fade 1s linear; } \
                   .row { padding: 4px; }";
        let tree = parse_html(&html);
        let spin = tree.query_selector("#spin").unwrap().unwrap();
        let vp = (1280.0, 800.0);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let mut st = StyleTree::new(None);
        let _ = st.recalc_incremental(&tree, &rules, &kf, Some(0.0), &[], vp, Some(999));
        assert!((st.styles()[&spin].opacity.unwrap_or(-1.0) - 0.0).abs() < 0.01);

        // Advancing css_time should re-sample ONLY the 1 animated node, not all 300 rows.
        let _ = st.recalc_incremental(&tree, &rules, &kf, Some(0.5), &[], vp, Some(999));
        assert!(
            st.last_incremental_visited() <= 4,
            "advancing css_time with 1 spinner must only visit animated nodes, visited={}",
            st.last_incremental_visited()
        );
        let oracle = compute_styles_timed(&tree, &rules, &kf, Some(0.5), &[], vp, None);
        assert_eq!(st.styles().len(), oracle.len());
        for (nid, expected) in &oracle {
            let got = st.styles().get(nid).map(Arc::as_ref).expect("styled");
            assert_eq!(
                got, expected,
                "animated incremental parity mismatch on {nid:?}"
            );
        }
        assert!((st.styles()[&spin].opacity.unwrap_or(-1.0) - 0.5).abs() < 0.05);
    }

    #[test]
    fn focus_transition_on_deep_leaf_skips_clean_ancestors_and_preserves_focus_within_parity() {
        // 10-deep nesting + 100 sibling rows: focusing the leaf `<input>` must
        // re-cascade ONLY the leaf (and any ancestor that actually matches `:focus-within`),
        // NOT every clean ancestor in the chain.
        let mut rows = String::new();
        for i in 0..100 {
            rows.push_str(&format!(r#"<div class="row" id="r{i}">row {i}</div>"#));
        }
        let html = format!(
            "<!doctype html><html><body>\
             <div class='d1'><div class='d2'><div class='d3'><div class='d4'>\
             <div class='d5' id='fw'><div class='d6'><div class='d7'><div class='d8'>\
             <input id='inp' type='text' /><button id='btn'>ok</button>\
             </div></div></div></div></div></div></div></div>\
             {rows}</body></html>"
        );
        let css = "\
            .row { padding: 4px; color: #222; } \
            .d1, .d2, .d3, .d4, .d5, .d6, .d7, .d8 { padding: 2px; } \
            #inp:focus { color: #00f; } \
            #inp:focus-visible { opacity: 0.9; } \
            #fw:focus-within { background-color: #ff0; } \
            .row:hover { color: #0f0; }";
        let tree = parse_html(&html);
        let inp = tree.query_selector("#inp").unwrap().unwrap();
        let fw = tree.query_selector("#fw").unwrap().unwrap();
        let vp = (1280.0, 800.0);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let mut st = StyleTree::new(None);
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(7001));

        tree.set_focus_visible(Some(inp), true, Some(true));
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(7001));
        assert!(!st.full_rebuild_last_sync);
        assert!(
            st.last_incremental_visited() <= 4,
            "focusing deep leaf should visit only touched nodes (#inp + #fw), visited={}",
            st.last_incremental_visited()
        );
        assert_eq!(
            st.styles()[&inp].color,
            Some(diting_css::Color(0, 0, 255, 255))
        );
        assert_eq!(
            st.styles()[&fw].background_color,
            Some(diting_css::Color(255, 255, 0, 255))
        );
        let oracle = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);
        assert_eq!(st.styles().len(), oracle.len());
        for (nid, expected) in &oracle {
            assert_eq!(st.styles()[nid].as_ref(), expected);
        }

        // Blur back to None: again O(1) visited and 100% cold parity.
        tree.set_focus_visible(None, false, Some(false));
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(7001));
        assert!(!st.full_rebuild_last_sync);
        assert!(
            st.last_incremental_visited() <= 4,
            "blurring deep leaf should visit only touched nodes, visited={}",
            st.last_incremental_visited()
        );
        let oracle2 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);
        for (nid, expected) in &oracle2 {
            assert_eq!(st.styles()[nid].as_ref(), expected);
        }
    }

    #[test]
    fn p1_27_inherited_fields_eq_verifies_exact_custom_props_above_32_entries() {
        let mut base_map = std::collections::HashMap::new();
        for i in 0..40 {
            base_map.insert(format!("--v{i}"), Some(format!("val-{i}")));
        }
        let cp_a = diting_css::CustomProps::new().with_overlay(base_map.clone());
        let cp_b = diting_css::CustomProps::new().with_overlay(base_map);
        assert!(!cp_a.ptr_eq(&cp_b));
        assert_eq!(cp_a.len(), 40);

        let a = ComputedStyle {
            custom: cp_a.clone(),
            ..ComputedStyle::default()
        };
        let b = ComputedStyle {
            custom: cp_b,
            ..ComputedStyle::default()
        };
        assert!(crate::style_tree_hash::inherited_fields_eq(&a, &b));

        let mut delta = std::collections::HashMap::new();
        delta.insert("--v39".to_string(), Some("changed".to_string()));
        let cp_c = cp_a.with_overlay(delta);
        assert_eq!(cp_c.len(), 40);
        let c = ComputedStyle {
            custom: cp_c,
            ..ComputedStyle::default()
        };
        assert!(!crate::style_tree_hash::inherited_fields_eq(&a, &c));
    }

    #[test]
    fn p1_28_style_tree_dynamic_pseudo_activation_preserves_cold_rules() {
        let tree = parse_html("<html><body><div id='b' class='box'>x</div></body></html>");
        let b = tree.get_element_by_id("b").unwrap();
        let vp = (800.0, 600.0);
        let css = ".box::before { color: rgb(255, 0, 0); } .box.active::before { content: 'hi'; }";
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let mut st = StyleTree::new(None);
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(2801));
        assert!(st.styles()[&b].pseudos.is_none());

        tree.set_attribute_noted(b, "class", "box active");
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(2801));
        let before = st.styles()[&b]
            .pseudos
            .as_deref()
            .and_then(|p| p.before.as_ref())
            .expect("StyleTree incremental activation must generate ::before");
        assert_eq!(before.content_resolved.as_deref(), Some("hi"));
        assert_eq!(before.color, Some(diting_css::Color(255, 0, 0, 255)));
    }

    #[test]
    fn p1_32_inline_var_inherit_and_uppercase_var_recompute_on_parent_change() {
        // `--part: "inherit"` + `ident(var(--part))` resolves to the CSS-wide
        // `inherit` keyword without `"inherit"` appearing in the child's own
        // inline `style` attribute, exercising both `style_tree.rs` inline-style
        // forwarding (`parent_has_var_inh`) and case-insensitive `VAR(` matching.
        let html = r#"<!doctype html><html><body>
            <div id="p1" style="--part: 'inherit'; background-color: rgb(255, 0, 0);">
                <div id="c1" style="background-color: ident(var(--part));"></div>
                <div id="c2" style="background-color: ident(VAR(--part));"></div>
                <div id="c3" style="background-color: ident(Var(--part));"></div>
            </div>
            <div id="p2" style="--part: 'inherit'; background-color: rgb(0, 0, 255);">
                <div id="c4" style="background-color: ident(VAR(--part));"></div>
            </div>
        </body></html>"#;
        let tree = parse_html(html);
        let p1 = tree.get_element_by_id("p1").unwrap();
        let c1 = tree.get_element_by_id("c1").unwrap();
        let c2 = tree.get_element_by_id("c2").unwrap();
        let c3 = tree.get_element_by_id("c3").unwrap();
        let c4 = tree.get_element_by_id("c4").unwrap();
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full("", vp, CssMediaType::Screen, &Default::default());
        let mut st = StyleTree::new(None);
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(3201));

        let red = Some(diting_css::Color(255, 0, 0, 255));
        let blue = Some(diting_css::Color(0, 0, 255, 255));
        let green = Some(diting_css::Color(0, 255, 0, 255));
        assert_eq!(st.styles()[&c1].background_color, red);
        assert_eq!(st.styles()[&c2].background_color, red);
        assert_eq!(st.styles()[&c3].background_color, red);
        // c4 under p2 must NOT wrongly share c2's inherit face despite uppercase VAR(--part).
        assert_eq!(st.styles()[&c4].background_color, blue);

        // Mutate non-inherited `background-color` on `#p1`: all three children
        // (`var(...)`, `VAR(...)`, `Var(...)`) must recompute incrementally!
        tree.set_attribute_noted(
            p1,
            "style",
            "--part: 'inherit'; background-color: rgb(0, 255, 0);",
        );
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(3201));
        assert!(!st.full_rebuild_last_sync);
        assert_eq!(st.styles()[&c1].background_color, green);
        assert_eq!(st.styles()[&c2].background_color, green);
        assert_eq!(st.styles()[&c3].background_color, green);
        assert_eq!(st.styles()[&c4].background_color, blue);

        let oracle = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);
        for id in [c1, c2, c3, c4] {
            assert_eq!(st.styles()[&id].as_ref(), &oracle[&id]);
        }

        // Direct unit check for `can_use_inherit_face` case-insensitive `var(`.
        let mut sc = crate::style_tree_hash::StyleShareCache::new();
        assert!(!sc.can_use_inherit_face(&rules, &[], Some("background: var(--a)"), true));
        assert!(!sc.can_use_inherit_face(&rules, &[], Some("background: VAR(--a)"), true));
        assert!(!sc.can_use_inherit_face(&rules, &[], Some("background: Var(--a)"), true));
        assert!(sc.can_use_inherit_face(&rules, &[], Some("background: VAR(--a)"), false));
    }

    #[test]
    fn compact_rule_map_persistent_share_cache_and_iframe_lru_parity() {
        StyleTree::clear_thread_share_cache();
        let css = r#"
            .empty {}
            .dup { color: rgb(1, 2, 3); }
            .dup { color: rgb(1, 2, 3); }
            .dup { padding: 6px; }
            .dup { background-color: rgb(10, 20, 30); }
            .btn::before { content: ">"; color: rgb(4, 5, 6); }
            .btn.open::before { content: "v"; color: rgb(7, 8, 9); }
            .chev { display: inline-block; width: 10px; height: 10px; }
            .open .chev { transform: rotate(90deg); }
        "#;
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());

        let make_iframe_tree = || {
            let tree = parse_html(
                "<!doctype html><html><body>\
                 <div id=\"wrap\" class=\"dup\"><button id=\"btn\" class=\"btn\">Menu<span id=\"c1\" class=\"chev\"></span><span id=\"c2\" class=\"chev\"></span></button></div>\
                 </body></html>",
            );
            let root = tree
                .children(tree.document())
                .into_iter()
                .find(|&c| tree.with_node(c, |n| n.is_element()).unwrap_or(false))
                .unwrap();
            (tree, root)
        };

        let (tree1, root1) = make_iframe_tree();
        let mut st1 = StyleTree::new(Some(root1));
        let _ = st1.recalc_incremental(&tree1, &rules, &kf, None, &[], vp, Some(9101));
        assert!(!st1.compact_map.is_identity);
        assert!(st1.compact_map.unique_rep_rules.len() < rules.len());
        let cold1 = crate::compute_styles_timed_within(&tree1, &rules, &kf, None, root1, &[], vp);
        assert_eq!(st1.styles().len(), cold1.len());
        for (nid, cs) in &cold1 {
            assert_eq!(st1.styles().get(nid).map(Arc::as_ref), Some(cs));
        }

        // Toggle open -> close -> open to exercise persistent StyleShareCache,
        // cached pseudo resolution, and fixed_cb_cache on childless chevrons.
        let btn1 = tree1.get_element_by_id("btn").unwrap();
        let c1 = tree1.get_element_by_id("c1").unwrap();
        for &cls in &["btn open", "btn", "btn open"] {
            tree1.set_attribute_noted(btn1, "class", cls);
            let _ = st1.recalc_incremental(&tree1, &rules, &kf, None, &[], vp, Some(9101));
            assert!(!st1.full_rebuild_last_sync);
            assert!(
                !st1.dirty_layout_nodes.contains(&c1),
                "childless chevron transform toggle must stay paint-only"
            );
            let cold =
                crate::compute_styles_timed_within(&tree1, &rules, &kf, None, root1, &[], vp);
            assert_eq!(st1.styles().len(), cold.len());
            for (nid, cs) in &cold {
                assert_eq!(st1.styles().get(nid).map(Arc::as_ref), Some(cs));
            }
        }
        assert!(!st1.fixed_cb_cache.is_empty());

        // Dropping st1 returns its StyleShareCache to the thread-local iframe LRU;
        // a brand-new iframe with the same rules must reuse it with bit-for-bit parity.
        drop(st1);
        let (tree2, root2) = make_iframe_tree();
        let mut st2 = StyleTree::new(Some(root2));
        let _ = st2.recalc_incremental(&tree2, &rules, &kf, None, &[], vp, Some(9101));
        assert!(!st2.canon_hashes.is_empty());
        let cold2 = crate::compute_styles_timed_within(&tree2, &rules, &kf, None, root2, &[], vp);
        assert_eq!(st2.styles().len(), cold2.len());
        for (nid, cs) in &cold2 {
            assert_eq!(st2.styles().get(nid).map(Arc::as_ref), Some(cs));
        }
        drop(st2);

        // Inline `url(...)` must set `tree_has_inline_url` so it never pollutes the LRU.
        StyleTree::clear_thread_share_cache();
        let tree3 = parse_html(
            "<!doctype html><html><body><div style=\"background-image: url(a.png)\"></div></body></html>",
        );
        let root3 = tree3
            .children(tree3.document())
            .into_iter()
            .find(|&c| tree3.with_node(c, |n| n.is_element()).unwrap_or(false))
            .unwrap();
        let mut st3 = StyleTree::new(Some(root3));
        let _ = st3.recalc_incremental(&tree3, &rules, &kf, None, &[], vp, Some(9101));
        assert!(st3.tree_has_inline_url);
        drop(st3);
        StyleTree::clear_thread_share_cache();
    }

    #[test]
    fn wave25_s2b_sync_buckets_patched_rev_alignment_and_complex_dom_parity() {
        let css = r#"
            .new-todo::placeholder { color: rgb(150, 150, 150); }
            .heading:lang(ja), .heading:lang(ko), .heading:lang(zh) { letter-spacing: 2px; }
            .heading { color: rgb(20, 20, 20); }
            .todo-area :focus, .todo-area .toggle:focus + label { outline-width: 2px; }
            .todo-list li { padding: 4px; }
            .todo-list li.completed label { color: rgb(128, 128, 128); }
            .todo-list li .toggle:checked + label { font-weight: 700; }
            .inp:read-only { background-color: rgb(240, 240, 240); }
        "#;
        let html = r#"<!doctype html><html lang="en"><body>
            <h2 class="heading">Title</h2>
            <section class="todo-area">
                <input id="new-todo" class="new-todo inp" type="text">
                <input id="ro" class="inp" type="text" readonly>
                <ul id="list" class="todo-list"></ul>
            </section>
        </body></html>"#;
        let tree = parse_html(html);
        let root = tree.query_selector("html").unwrap().unwrap();
        let list = tree.get_element_by_id("list").unwrap();
        let new_todo = tree.get_element_by_id("new-todo").unwrap();
        tree.detach(root);
        tree.set_subdoc_root(root, true);
        tree.set_focused_node(Some(new_todo));

        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let mut st = StyleTree::new(Some(root));
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(2525));

        let assert_cold_eq = |st: &StyleTree, label: &str| {
            let cold = crate::compute_styles_timed_within(&tree, &rules, &kf, None, root, &[], vp);
            assert_eq!(st.styles().len(), cold.len(), "{label}: styled count");
            for (nid, cs) in &cold {
                assert_eq!(
                    st.styles().get(nid).map(Arc::as_ref),
                    Some(cs),
                    "{label}: style mismatch on {nid:?}"
                );
            }
        };
        assert_cold_eq(&st, "cold");

        // 1. Add 20 items incrementally.
        let mut items = Vec::new();
        for _ in 0..20 {
            let li = tree.new_plain_html_element(LocalName::from("li"), false);
            let cb = tree.new_plain_html_element(LocalName::from("input"), false);
            tree.set_attribute_noted(cb, "class", "toggle");
            tree.set_attribute_noted(cb, "type", "checkbox");
            let lbl = tree.new_plain_html_element(LocalName::from("label"), false);
            tree.append_child(li, cb);
            tree.append_child(li, lbl);
            tree.append_child(list, li);
            items.push((li, cb));
        }
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(2525));
        assert!(!st.full_rebuild_last_sync);
        assert_cold_eq(&st, "after add 20");

        // 2. Complete all 20 items incrementally (`class="completed"` + `live_checked=true`).
        for &(li, cb) in &items {
            tree.set_attribute_noted(li, "class", "completed");
            tree.with_node_mut(cb, |n| n.set_live_checked(true));
            tree.note_live_change_for(cb);
        }
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(2525));
        assert!(!st.full_rebuild_last_sync);
        assert_cold_eq(&st, "after complete 20");

        // 3. Simulate external `within_match_cache` advance behind StyleTree's back:
        //    mutate item 0 and call `rule_match_sets_within_incremental` directly
        //    so `within_match_cache.rev != st.buckets.match_rev`, then mutate item 1
        //    and sync `StyleTree`. `rev_aligned == false` must prevent applying a
        //    partial delta onto stale `self.buckets` and recover exact styles!
        tree.set_attribute_noted(items[0].0, "class", "");
        let ext_sels: Vec<&str> = rules.iter().map(|r| r.selector.as_str()).collect();
        let _ = tree.rule_match_sets_within_incremental(&ext_sels, root, 0);
        tree.set_attribute_noted(items[1].0, "class", "");
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(2525));
        assert_cold_eq(&st, "after external rev mismatch recovery");
    }
}
