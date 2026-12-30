//! Full `Arc`-shared cascade walk and delta diff for [`StyleTree`].
//!
//! Used on cold frames, stylesheet/environment changes, CSS counters/quotes,
//! active CSS transitions/custom-property animations, or when an incremental
//! dirty walk exceeds its visit budget.

use std::sync::Arc;

use diting_css::{ComputedStyle, ParsedRule};
use diting_dom::tree::{DIRTY_LAYOUT_MASK, DIRTY_STYLE_MASK, DomTree, Node, NodeId};
use rustc_hash::FxHashMap;

use crate::cascade_walk::{CascadeBucketStorage, CascadeWalkCtx, build_cascade_buckets, visit};
use crate::counters::CounterState;
use crate::style_memo;
use crate::style_tree::{SharedStyleMap, StyleNodeMeta, StyleTree};
use crate::style_tree_hash::{inspect_style_node_flags, style_inherited_hash};

#[inline]
fn is_checkable_input_node(n: &Node) -> bool {
    n.first_child.is_none()
        && n.as_element().is_some_and(|e| {
            e.local.as_str().eq_ignore_ascii_case("input")
                && n.get_attribute_ns("", "type").is_some_and(|ty| {
                    ty.eq_ignore_ascii_case("checkbox") || ty.eq_ignore_ascii_case("radio")
                })
        })
}

fn style_uses_counters_or_quotes(cs: &ComputedStyle) -> bool {
    if !cs.counter_reset.is_empty() || !cs.counter_increment.is_empty() || cs.quotes.is_some() {
        return true;
    }
    if let Some(pp) = cs.pseudos.as_deref() {
        for p in [pp.before.as_ref(), pp.after.as_ref()]
            .into_iter()
            .flatten()
        {
            if !p.counter_reset.is_empty()
                || !p.counter_increment.is_empty()
                || p.content
                    .as_ref()
                    .is_some_and(|cv| !cv.is_walk_independent())
            {
                return true;
            }
        }
    }
    false
}

impl StyleTree {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn recalc_full_shared(
        &mut self,
        tree: &DomTree,
        rules: &[ParsedRule],
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        transitions: &[diting_css::CssTransition],
        viewport: (f32, f32),
        css_key: Option<u64>,
        anim_custom: Option<&crate::cascade::AnimCustomOverrides>,
        has_shadows: bool,
    ) -> &SharedStyleMap {
        let eff_key = self.effective_css_key;
        let built = build_cascade_buckets(
            tree,
            rules,
            self.within_root,
            None,
            &[],
            Some(eff_key),
            None,
        );
        let storage = built.storage;
        self.run_full_walk_with_storage(
            tree,
            rules,
            keyframes,
            css_time,
            transitions,
            viewport,
            css_key,
            anim_custom,
            has_shadows,
            storage,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn recalc_full_shared_with_buckets(
        &mut self,
        tree: &DomTree,
        rules: &[ParsedRule],
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        transitions: &[diting_css::CssTransition],
        viewport: (f32, f32),
        anim_custom: Option<&crate::cascade::AnimCustomOverrides>,
        has_shadows: bool,
    ) -> &SharedStyleMap {
        let b = self
            .buckets
            .take()
            .expect("buckets present for full_shared_with_buckets");
        let storage = match self.within_root {
            None => CascadeBucketStorage::Cached(b),
            Some(r) => CascadeBucketStorage::CachedIframe(r, b),
        };
        let css_key = self.css_key;
        self.run_full_walk_with_storage(
            tree,
            rules,
            keyframes,
            css_time,
            transitions,
            viewport,
            css_key,
            anim_custom,
            has_shadows,
            storage,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_full_walk_with_storage(
        &mut self,
        tree: &DomTree,
        rules: &[ParsedRule],
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        transitions: &[diting_css::CssTransition],
        viewport: (f32, f32),
        _css_key: Option<u64>,
        anim_custom: Option<&crate::cascade::AnimCustomOverrides>,
        has_shadows: bool,
        storage: CascadeBucketStorage,
    ) -> &SharedStyleMap {
        let had_previous = !self.styles.is_empty() && self.last_dom_tree_id == tree.tree_id();
        self.full_rebuild_last_sync = !had_previous;
        self.run_gen = self.run_gen.wrapping_add(1).max(1);
        let run_gen = self.run_gen;

        let walk_ctx = CascadeWalkCtx {
            tree,
            rules,
            buckets: &storage,
            has_pseudo: storage.has_pseudo(),
            has_shadows,
            keyframes,
            css_time,
            gated: None,
            viewport,
            styles_trace: false,
            anim_custom,
        };
        // `StyleTree` persists its own `styles`, `meta`, and `buckets`; skip
        // redundant `StyleMemo` recording and clear any stale legacy digest.
        let mut memo: Option<style_memo::MemoRun> = None;

        let est_nodes = match &storage {
            CascadeBucketStorage::Cached(b) | CascadeBucketStorage::CachedIframe(_, b) => {
                b.estimated_node_count()
            }
            CascadeBucketStorage::Csr { .. } => 64,
        };
        let init_cap = self.styles.len().max(est_nodes);
        let mut fresh: SharedStyleMap =
            FxHashMap::with_capacity_and_hasher(init_cap, Default::default());
        let mut counters = CounterState::default();
        let root_nodes: Vec<NodeId> = match self.within_root {
            Some(root) if tree.with_node(root, |n| n.is_element()).unwrap_or(false) => vec![root],
            Some(root) => tree.children(root),
            None => tree.children(tree.document()),
        };
        for &node in &root_nodes {
            visit(
                &walk_ctx,
                node,
                None,
                diting_css::DEFAULT_ROOT_FONT_SIZE,
                &mut fresh,
                &mut counters,
                0,
                1.0,
                &mut memo,
                Some(style_memo::ROOT_PARENT),
            );
        }

        if !transitions.is_empty() && css_time.is_some() {
            // Apply active CSS transitions only to the targeted nodes instead
            // of cloning the entire style map.
            let mut tmp: std::collections::HashMap<NodeId, ComputedStyle> =
                std::collections::HashMap::with_capacity(transitions.len());
            for tr in transitions {
                let nid = NodeId(tr.nid as u32);
                if !tmp.contains_key(&nid)
                    && let Some(cs) = fresh.get(&nid)
                {
                    tmp.insert(nid, (**cs).clone());
                }
            }
            diting_css::sample_css_transitions(transitions, css_time, &mut tmp);
            for (k, v) in tmp {
                if fresh.get(&k).is_none_or(|old| old.as_ref() != &v) {
                    fresh.insert(k, Arc::new(v));
                }
            }
        }

        match self.within_root {
            Some(root) => style_memo::clear_last_layout_summary_within(tree, root),
            None => style_memo::clear_last_layout_summary(tree),
        }

        // Retain our own `CachedNodeBuckets` for subsequent O(dirty) incremental syncs.
        match storage {
            CascadeBucketStorage::Cached(b) | CascadeBucketStorage::CachedIframe(_, b) => {
                self.buckets = Some(b);
            }
            CascadeBucketStorage::Csr { .. } => {
                self.buckets = None;
            }
        }

        // Diff `fresh` against `self.styles` to populate exact layout/paint/removed deltas.
        self.always_check_nodes.clear();
        self.pseudo_nodes.clear();
        self.animated_nodes.clear();
        self.has_inline_inherit = false;
        let mut tree_has_counters_or_quotes = false;
        let mut tree_has_slots = false;
        let view = tree.read_view();
        let root_fs_default = diting_css::DEFAULT_ROOT_FONT_SIZE;
        let root_el_fs = match self.within_root {
            Some(r) => fresh
                .get(&r)
                .and_then(|s| s.font_size)
                .unwrap_or(root_fs_default),
            None => root_nodes
                .iter()
                .find_map(|c| fresh.get(c).and_then(|s| s.font_size))
                .unwrap_or(root_fs_default),
        };
        let root_el_fs_bits = root_el_fs.to_bits();

        let mut has_anim = false;
        if !had_previous {
            let n = fresh.len();
            self.slot_to_node.reserve(n);
            self.meta.reserve(n);
            self.dirty_layout_nodes.reserve(n);
            self.dirty_paint_nodes.reserve(n);
            let mut arc_hashes: FxHashMap<usize, (u64, u64, bool)> =
                FxHashMap::with_capacity_and_hasher((n / 4).clamp(64, 2048), Default::default());
            for (&nid, new_cs) in &fresh {
                if new_cs.animation.is_some() {
                    has_anim = true;
                    self.animated_nodes.insert(nid);
                }
                let node_opt = view.get(nid);
                if has_shadows
                    && !tree_has_slots
                    && node_opt.and_then(|n| n.as_element()).is_some_and(|e| {
                        e.local.as_str() == "slot" && &*e.ns == "http://www.w3.org/1999/xhtml"
                    })
                {
                    tree_has_slots = true;
                }
                let live_attr_rev = view.attr_rev(nid);
                let ptr_key = Arc::as_ptr(new_cs) as usize;
                let (new_layout_hash, new_inherited_hash, uses_cq) =
                    *arc_hashes.entry(ptr_key).or_insert_with(|| {
                        (
                            style_memo::style_layout_fields_hash(new_cs),
                            style_inherited_hash(new_cs),
                            style_uses_counters_or_quotes(new_cs),
                        )
                    });
                if uses_cq {
                    tree_has_counters_or_quotes = true;
                }
                let has_pseudo = new_cs.pseudos.is_some();
                if has_pseudo {
                    self.pseudo_nodes.insert(nid);
                }
                let (is_uncacheable, has_inline_inherit) = node_opt
                    .map(inspect_style_node_flags)
                    .unwrap_or((false, false));
                if has_inline_inherit {
                    self.has_inline_inherit = true;
                }
                if is_uncacheable {
                    self.always_check_nodes.push(nid);
                }
                self.dirty_layout_nodes.push(nid);
                self.dirty_paint_nodes.push(nid);
                self.slot_to_node.insert(nid.index() as u32, nid);
                self.meta.insert(
                    nid,
                    StyleNodeMeta {
                        layout_hash: new_layout_hash,
                        inherited_hash: new_inherited_hash,
                        child_root_fs_bits: root_el_fs_bits,
                        zoom_accum_bits: new_cs.zoom_accum.to_bits(),
                        attr_rev: live_attr_rev,
                        nid_raw: nid.raw(),
                        has_pseudo,
                        is_uncacheable,
                        has_inline_inherit,
                        last_seen: run_gen,
                    },
                );
            }
        } else {
            let mut arc_hashes: FxHashMap<usize, (u64, u64, bool)> =
                FxHashMap::with_capacity_and_hasher(256, Default::default());
            let mut style_eq_cache: FxHashMap<(usize, usize), bool> =
                FxHashMap::with_capacity_and_hasher(256, Default::default());
            diting_css::with_custom_props_eq_memo(|| {
                for (&nid, new_cs) in &fresh {
                    if new_cs.animation.is_some() {
                        has_anim = true;
                        self.animated_nodes.insert(nid);
                    }
                    let node_ref = if has_shadows && !tree_has_slots {
                        let nr = view.get(nid);
                        if nr.and_then(|n| n.as_element()).is_some_and(|e| {
                            e.local.as_str() == "slot" && &*e.ns == "http://www.w3.org/1999/xhtml"
                        }) {
                            tree_has_slots = true;
                        }
                        Some(nr)
                    } else {
                        None
                    };
                    let get_node = || node_ref.unwrap_or_else(|| view.get(nid));
                    let live_attr_rev = view.attr_rev(nid);
                    let ptr_key = Arc::as_ptr(new_cs) as usize;
                    if let Some(old_cs) = self.styles.get(&nid)
                        && Arc::ptr_eq(old_cs, new_cs)
                        && let Some(old_meta) = self.meta.get_mut(&nid)
                    {
                        if !tree_has_counters_or_quotes && style_uses_counters_or_quotes(new_cs) {
                            tree_has_counters_or_quotes = true;
                        }
                        let same_identity =
                            old_meta.nid_raw == nid.raw() && old_meta.attr_rev == live_attr_rev;
                        if !same_identity {
                            let (is_uncacheable, has_inline_inherit) = get_node()
                                .map(inspect_style_node_flags)
                                .unwrap_or((false, false));
                            old_meta.is_uncacheable = is_uncacheable;
                            old_meta.has_inline_inherit = has_inline_inherit;
                            old_meta.attr_rev = live_attr_rev;
                            if old_meta.nid_raw != nid.raw() {
                                old_meta.nid_raw = nid.raw();
                                self.slot_to_node.insert(nid.index() as u32, nid);
                            }
                        } else if get_node().is_some_and(is_checkable_input_node)
                            && (tree.dirty_bits(nid) & DIRTY_LAYOUT_MASK) != 0
                        {
                            self.pure_live_check_nodes.push(nid);
                        }
                        if old_meta.is_uncacheable {
                            self.always_check_nodes.push(nid);
                        }
                        if old_meta.has_inline_inherit {
                            self.has_inline_inherit = true;
                        }
                        if old_meta.has_pseudo {
                            self.pseudo_nodes.insert(nid);
                        }
                        old_meta.child_root_fs_bits = root_el_fs_bits;
                        old_meta.last_seen = run_gen;
                        continue;
                    }
                    let (new_layout_hash, new_inherited_hash, uses_cq) =
                        *arc_hashes.entry(ptr_key).or_insert_with(|| {
                            (
                                style_memo::style_layout_fields_hash(new_cs),
                                style_inherited_hash(new_cs),
                                style_uses_counters_or_quotes(new_cs),
                            )
                        });
                    if uses_cq {
                        tree_has_counters_or_quotes = true;
                    }
                    let has_pseudo = new_cs.pseudos.is_some();
                    if has_pseudo {
                        self.pseudo_nodes.insert(nid);
                    }
                    if let (Some(old_cs), Some(old_meta)) =
                        (self.styles.get(&nid), self.meta.get_mut(&nid))
                    {
                        let same_nid = old_meta.nid_raw == nid.raw();
                        let same_attr = same_nid && old_meta.attr_rev == live_attr_rev;
                        let (is_uncacheable, has_inline_inherit) = if same_attr {
                            (old_meta.is_uncacheable, old_meta.has_inline_inherit)
                        } else {
                            get_node()
                                .map(inspect_style_node_flags)
                                .unwrap_or((false, false))
                        };
                        if has_inline_inherit {
                            self.has_inline_inherit = true;
                        }
                        if is_uncacheable {
                            self.always_check_nodes.push(nid);
                        }
                        if old_meta.layout_hash != new_layout_hash
                            || (old_meta.attr_rev != live_attr_rev
                                && get_node().is_some_and(is_checkable_input_node)
                                && (tree.dirty_bits(nid) & DIRTY_LAYOUT_MASK) != 0)
                        {
                            self.dirty_layout_nodes.push(nid);
                            self.dirty_paint_nodes.push(nid);
                        } else if !Arc::ptr_eq(old_cs, new_cs) {
                            let same = if old_meta.inherited_hash != new_inherited_hash {
                                false
                            } else {
                                let pair = (Arc::as_ptr(old_cs) as usize, ptr_key);
                                *style_eq_cache
                                    .entry(pair)
                                    .or_insert_with(|| old_cs.as_ref() == new_cs.as_ref())
                            };
                            if !same {
                                if old_meta.attr_rev == live_attr_rev
                                    && get_node().is_some_and(is_checkable_input_node)
                                {
                                    self.pure_live_check_nodes.push(nid);
                                }
                                self.dirty_paint_nodes.push(nid);
                            } else if old_meta.attr_rev == live_attr_rev
                                && get_node().is_some_and(is_checkable_input_node)
                                && (tree.dirty_bits(nid) & DIRTY_LAYOUT_MASK) != 0
                            {
                                self.pure_live_check_nodes.push(nid);
                            }
                        } else if old_meta.attr_rev == live_attr_rev
                            && get_node().is_some_and(is_checkable_input_node)
                            && (tree.dirty_bits(nid) & DIRTY_LAYOUT_MASK) != 0
                        {
                            self.pure_live_check_nodes.push(nid);
                        }
                        if !same_nid {
                            self.slot_to_node.insert(nid.index() as u32, nid);
                        }
                        *old_meta = StyleNodeMeta {
                            layout_hash: new_layout_hash,
                            inherited_hash: new_inherited_hash,
                            child_root_fs_bits: root_el_fs_bits,
                            zoom_accum_bits: new_cs.zoom_accum.to_bits(),
                            attr_rev: live_attr_rev,
                            nid_raw: nid.raw(),
                            has_pseudo,
                            is_uncacheable,
                            has_inline_inherit,
                            last_seen: run_gen,
                        };
                        continue;
                    }
                    let (is_uncacheable, has_inline_inherit) = get_node()
                        .map(inspect_style_node_flags)
                        .unwrap_or((false, false));
                    if has_inline_inherit {
                        self.has_inline_inherit = true;
                    }
                    if is_uncacheable {
                        self.always_check_nodes.push(nid);
                    }
                    self.dirty_layout_nodes.push(nid);
                    self.dirty_paint_nodes.push(nid);
                    self.structural_change = true;
                    self.slot_to_node.insert(nid.index() as u32, nid);
                    self.meta.insert(
                        nid,
                        StyleNodeMeta {
                            layout_hash: new_layout_hash,
                            inherited_hash: new_inherited_hash,
                            child_root_fs_bits: root_el_fs_bits,
                            zoom_accum_bits: new_cs.zoom_accum.to_bits(),
                            attr_rev: live_attr_rev,
                            nid_raw: nid.raw(),
                            has_pseudo,
                            is_uncacheable,
                            has_inline_inherit,
                            last_seen: run_gen,
                        },
                    );
                }
            });
        }
        drop(view);

        if had_previous {
            for &old_nid in self.styles.keys() {
                if !fresh.contains_key(&old_nid) {
                    self.removed_nodes.push(old_nid);
                    self.meta.remove(&old_nid);
                    if self.slot_to_node.get(&(old_nid.index() as u32)) == Some(&old_nid) {
                        self.slot_to_node.remove(&(old_nid.index() as u32));
                    }
                    self.structural_change = true;
                }
            }
        }
        self.styles = fresh;

        let root_anchor = self.within_root.unwrap_or_else(|| tree.document());
        tree.clear_dirty_subtree(root_anchor, DIRTY_STYLE_MASK);
        self.tree_has_counters_or_quotes = tree_has_counters_or_quotes;
        self.tree_has_slots = tree_has_slots;
        self.last_has_animation = has_anim;
        self.last_had_anim_custom = anim_custom.is_some();
        self.last_had_transitions = !transitions.is_empty();
        self.record_dom_stamps(tree, css_time, has_shadows);

        if !had_previous
            || !self.dirty_layout_nodes.is_empty()
            || !self.dirty_paint_nodes.is_empty()
            || !self.removed_nodes.is_empty()
        {
            self.style_revision = self.style_revision.wrapping_add(1);
        }
        if !had_previous
            || !self.dirty_layout_nodes.is_empty()
            || !self.removed_nodes.is_empty()
            || self.structural_change
        {
            self.layout_revision = self.layout_revision.wrapping_add(1);
        }
        &self.styles
    }
}
