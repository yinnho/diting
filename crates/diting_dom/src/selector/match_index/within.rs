//! Incremental compiled selector index for subtree-scoped rule matching
//! ([`DomTree::rule_match_sets_within_incremental`]), used by fabricated
//! `<iframe>` subdocuments.
//!
//! Kept isolated from the main document's `match_cache` / `match_dirty` so
//! main-document cascades never steal iframe dirty stamps and vice versa, and
//! sized O(iframe subtree) using sparse `FxHashSet<usize>` tracking instead of
//! O(total arena slots) dense `Vec<bool>` tables.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use rustc_hash::FxHashSet;

#[path = "within_zone.rs"]
mod zone;

pub(in crate::selector) use zone::collect_within_probe_ids_scoped_inner;
use zone::{
    ZoneReach, build_zone_within, collect_descendants_inclusive_scoped_inner,
    compute_zone_anc_bloom, is_detached_root, is_live_inner, match_probe_attached_within_scoped,
};
pub(super) use zone::{collect_element_subtree_inclusive_inner, collect_within_probe_ids_inner};

use super::super::dirty::{
    MatchDirty, emit_scoped_hit_adds, extend_rule_match_sets, partition_anchored_state_rules,
    resolve_state_buckets, route_affected_rules,
};
use super::fast_match::{
    STATE_ACTIVE, STATE_FOCUS, STATE_HOVER, WithinWideCache, active_tree_state,
};
use super::invalidation::emit_wide_rule_diff;
use super::probe::{RuleIndex, RuleMatchSets, SubBuckets, SubBucketsCache, compact_hit_maps};
use super::{MatchCacheBox, collect_affected_rules, probe_rule_subset, selectors_fingerprint};
use crate::tree::{DomTree, NodeId, WithinMatchCache};

#[inline]
fn match_trace_enabled() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var_os("DITING_MATCH_TRACE").is_some())
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WithinSyncPath {
    /// Cache miss: compiled a fresh [`RuleIndex`] and probed `root`.
    ColdBuild,
    /// Zero dirty stamps: returned `Arc::clone` in O(1).
    ZeroDirtyHit,
    /// All dirty stamps belonged strictly outside detached `root`: returned `Arc::clone`.
    OutsideSkipHit,
    /// Incremental sync (Pass 1 / Pass 2) with the cached [`RuleIndex`] preserved.
    Incremental(usize),
    /// Full subtree re-probe reusing the compiled [`RuleIndex`] (zero selector recompilation).
    RebuildReuseIndex,
}

#[cfg(test)]
thread_local! {
    pub(crate) static LAST_WITHIN_PATH: std::cell::Cell<Option<WithinSyncPath>> =
        const { std::cell::Cell::new(None) };
}

/// Remove sorted `purge_sorted` node indices from sorted `rule_hits` using
/// range-skip + binary search when the purge set is small (avoids scanning
/// hundreds of thousands of entries on single-element edits).
#[inline]
fn purge_sorted_small(
    rule_hits: &mut Vec<(usize, u32)>,
    purge_sorted: &[usize],
    mut purged_out: Option<&mut Vec<usize>>,
) {
    if rule_hits.is_empty() || purge_sorted.is_empty() {
        return;
    }
    let min_p = purge_sorted[0];
    let max_p = purge_sorted[purge_sorted.len() - 1];
    if rule_hits[rule_hits.len() - 1].0 < min_p || rule_hits[0].0 > max_p {
        return;
    }
    for &p in purge_sorted.iter().rev() {
        if let Ok(mut pos) = rule_hits.binary_search_by_key(&p, |&(i, _)| i) {
            while pos > 0 && rule_hits[pos - 1].0 == p {
                pos -= 1;
            }
            let mut end = pos + 1;
            while end < rule_hits.len() && rule_hits[end].0 == p {
                end += 1;
            }
            rule_hits.drain(pos..end);
            if let Some(out) = purged_out.as_deref_mut() {
                out.push(p);
            }
        }
    }
}

const MAX_WIDE_CACHES: usize = 4;

#[allow(clippy::too_many_arguments)]
fn reprobe_wide_rules_within<F>(
    tree: &DomTree,
    cache_index: &RuleIndex,
    sub_cache: &mut SubBucketsCache,
    wide_caches: &mut Vec<WithinWideCache>,
    sets: &mut RuleMatchSets,
    root: NodeId,
    root_is_detached: bool,
    subtree_count: usize,
    budget: usize,
    rules: &[usize],
    isolate_outer_shadow: bool,
    emit_scoped: bool,
    on_patch: &mut F,
) where
    F: FnMut(u8, &[usize], &[usize], &[(usize, usize, u32)]),
{
    if rules.is_empty() {
        return;
    }
    let active_state = active_tree_state(tree);
    let mut live_req: Vec<(usize, u8)> = Vec::with_capacity(rules.len());
    for &r in rules {
        let leader = cache_index.leader_of(r);
        let req_state = cache_index
            .rule_hashes
            .get(leader)
            .map_or(0, |rh| rh.rule_req_state);
        if (req_state & !active_state) != 0 {
            let old_n = sets.hits.remove(&r);
            let old_p = sets.pseudo_hits.remove(&r);
            if emit_scoped && (old_n.is_some() || old_p.is_some()) {
                let on = old_n.unwrap_or_default();
                let [op0, op1] = old_p.unwrap_or_default();
                emit_wide_rule_diff(r, &on, &[], &op0, &[], &op1, &[], on_patch);
            }
            continue;
        }
        let mut req_kinds = 0u8;
        if (req_state & STATE_FOCUS) != 0 {
            req_kinds |= MatchDirty::STATE_KIND_FOCUS;
        }
        if (req_state & STATE_ACTIVE) != 0 {
            req_kinds |= MatchDirty::STATE_KIND_ACTIVE;
        }
        if (req_state & STATE_HOVER) != 0 {
            req_kinds |= MatchDirty::STATE_KIND_HOVER;
        }
        live_req.push((r, req_kinds));
    }
    if live_req.is_empty() {
        return;
    }

    let (anchored, active_rules) = partition_anchored_state_rules(
        tree,
        &live_req,
        &cache_index.rules,
        Some(root),
        root_is_detached,
        budget,
    );
    type WideSnapshot = (usize, Vec<(usize, u32)>, [Vec<(usize, u32)>; 2]);
    for (bucket_rules, cands) in anchored {
        let mut old_wide: Vec<WideSnapshot> = Vec::new();
        if emit_scoped {
            old_wide.reserve(bucket_rules.len());
            for &r in &bucket_rules {
                let on = sets.hits.remove(&r).unwrap_or_default();
                let op = sets.pseudo_hits.remove(&r).unwrap_or_default();
                old_wide.push((r, on, op));
            }
        } else {
            for &r in &bucket_rules {
                sets.hits.remove(&r);
                sets.pseudo_hits.remove(&r);
            }
        }
        let mut sub_hits = HashMap::new();
        let mut sub_pseudo = HashMap::new();
        if !cands.is_empty() {
            probe_rule_subset(
                tree,
                cache_index,
                sub_cache,
                &bucket_rules,
                &cands,
                isolate_outer_shadow,
                &mut sub_hits,
                &mut sub_pseudo,
            );
        }
        if emit_scoped {
            for (r, old_n, [old_p0, old_p1]) in old_wide {
                let new_n = sub_hits.get(&r).map_or(&[][..], Vec::as_slice);
                let (new_p0, new_p1) = match sub_pseudo.get(&r) {
                    Some([a, b]) => (a.as_slice(), b.as_slice()),
                    None => (&[][..], &[][..]),
                };
                emit_wide_rule_diff(r, &old_n, new_n, &old_p0, new_p0, &old_p1, new_p1, on_patch);
            }
        }
        extend_rule_match_sets(sets, sub_hits, sub_pseudo);
    }
    if active_rules.is_empty() {
        return;
    }

    let mut old_wide: Vec<WideSnapshot> = Vec::new();
    if emit_scoped {
        old_wide.reserve(active_rules.len());
        for &r in &active_rules {
            let on = sets.hits.remove(&r).unwrap_or_default();
            let op = sets.pseudo_hits.remove(&r).unwrap_or_default();
            old_wide.push((r, on, op));
        }
    } else {
        for &r in &active_rules {
            sets.hits.remove(&r);
            sets.pseudo_hits.remove(&r);
        }
    }

    let mut sub_hits = HashMap::new();
    let mut sub_pseudo = HashMap::new();
    let hit_idx = wide_caches
        .iter()
        .position(|wc| wc.root == root && wc.rules.as_ref() == active_rules.as_slice())
        .map(|idx| (idx, true))
        .or_else(|| {
            wide_caches
                .iter()
                .enumerate()
                .filter(|(_, wc)| {
                    wc.root == root
                        && RuleIndex::is_sorted_subset(&active_rules, &wc.rules)
                        && wc.candidate_elems.len().saturating_mul(4)
                            <= subtree_count.max(64).saturating_mul(3)
                })
                .min_by_key(|(_, wc)| wc.candidate_elems.len())
                .map(|(idx, _)| (idx, false))
        });
    if let Some((idx, exact)) = hit_idx {
        if idx != 0 {
            let entry = wide_caches.remove(idx);
            wide_caches.insert(0, entry);
        }
        let wc = &wide_caches[0];
        if !wc.candidate_elems.is_empty() {
            tree.probe_elements_into_view(
                &wc.sub.as_probe(cache_index),
                wc.candidate_elems.iter().copied(),
                isolate_outer_shadow,
                (!exact).then_some(active_rules.as_slice()),
                &mut sub_hits,
                &mut sub_pseudo,
            );
        }
    } else {
        let sub = SubBuckets::build(cache_index, &active_rules);
        let cross_shadows = !isolate_outer_shadow || sub.has_part_rules;
        let mut probe_ids = Vec::new();
        {
            let inner = tree.borrow_inner();
            collect_within_probe_ids_scoped_inner(
                &inner,
                root,
                cross_shadows,
                &mut probe_ids,
                None,
            );
        }
        let mut static_cands = Vec::new();
        tree.probe_elements_into_view_recording(
            &sub.as_probe(cache_index),
            probe_ids,
            isolate_outer_shadow,
            None,
            &mut sub_hits,
            &mut sub_pseudo,
            Some(&mut static_cands),
        );
        static_cands.sort_unstable_by_key(|n| n.index());
        let has_shadow_crossing = sub.has_part_rules
            || active_rules.iter().any(|&ri| {
                let leader = cache_index.leader_of(ri);
                cache_index.rule_hashes.get(leader).is_some_and(|rh| {
                    rh.plain.iter().any(|b| b.crosses_shadow)
                        || rh.before.iter().any(|b| b.crosses_shadow)
                        || rh.after.iter().any(|b| b.crosses_shadow)
                })
            });
        if wide_caches.len() >= MAX_WIDE_CACHES {
            wide_caches.pop();
        }
        wide_caches.insert(
            0,
            WithinWideCache {
                root,
                rules: active_rules.into_boxed_slice(),
                sub,
                candidate_elems: static_cands.into_boxed_slice(),
                has_shadow_crossing,
            },
        );
    }

    if emit_scoped {
        for (r, old_n, [old_p0, old_p1]) in old_wide {
            let new_n = sub_hits.get(&r).map_or(&[][..], Vec::as_slice);
            let (new_p0, new_p1) = match sub_pseudo.get(&r) {
                Some([a, b]) => (a.as_slice(), b.as_slice()),
                None => (&[][..], &[][..]),
            };
            emit_wide_rule_diff(r, &old_n, new_n, &old_p0, new_p0, &old_p1, new_p1, on_patch);
        }
    }
    extend_rule_match_sets(sets, sub_hits, sub_pseudo);
}

#[allow(clippy::too_many_arguments)]
fn reprobe_rules_within<F>(
    tree: &DomTree,
    cache_index: &RuleIndex,
    sub_cache: &mut SubBucketsCache,
    sets: &mut RuleMatchSets,
    rules: &[usize],
    zone_seen: &FxHashSet<usize>,
    zone_ids: &[NodeId],
    isolate_outer_shadow: bool,
    emit_scoped: bool,
    on_patch: &mut F,
) where
    F: FnMut(u8, &[usize], &[usize], &[(usize, usize, u32)]),
{
    if rules.is_empty() || zone_ids.is_empty() {
        return;
    }
    let mut purged_slots: Vec<usize> = Vec::new();
    let rec = emit_scoped;
    if zone_seen.len() <= 16 {
        let mut stack_buf = [0usize; 16];
        let mut len = 0usize;
        for &s in zone_seen {
            stack_buf[len] = s;
            len += 1;
        }
        let zone_sorted = &mut stack_buf[..len];
        zone_sorted.sort_unstable();
        for r in rules {
            if let Some(v) = sets.hits.get_mut(r) {
                purge_sorted_small(v, zone_sorted, rec.then_some(&mut purged_slots));
            }
            if let Some(s) = sets.pseudo_hits.get_mut(r) {
                for v in s.iter_mut() {
                    purge_sorted_small(v, zone_sorted, rec.then_some(&mut purged_slots));
                }
            }
        }
    } else {
        let (min_z, max_z) = zone_seen
            .iter()
            .fold((usize::MAX, 0usize), |(mn, mx), &s| (mn.min(s), mx.max(s)));
        let mut in_zone = |v: &mut Vec<(usize, u32)>| {
            if v.is_empty() || v[v.len() - 1].0 < min_z || v[0].0 > max_z {
                return;
            }
            v.retain(|&(i, _)| {
                if zone_seen.contains(&i) {
                    if rec {
                        purged_slots.push(i);
                    }
                    false
                } else {
                    true
                }
            });
        };
        for r in rules {
            if let Some(v) = sets.hits.get_mut(r) {
                in_zone(v);
            }
            if let Some(s) = sets.pseudo_hits.get_mut(r) {
                for v in s.iter_mut() {
                    in_zone(v);
                }
            }
        }
    }
    if emit_scoped && !purged_slots.is_empty() {
        if purged_slots.len() > 1 {
            purged_slots.sort_unstable();
            purged_slots.dedup();
        }
        on_patch(1, rules, &purged_slots, &[]);
    }
    let mut sub_hits = HashMap::new();
    let mut sub_pseudo = HashMap::new();
    let mut probe_rules_buf: Vec<usize> = Vec::new();
    let has_any_anc_mask = rules.iter().any(|&r| {
        let leader = cache_index.leader_of(r);
        cache_index
            .rule_hashes
            .get(leader)
            .is_some_and(|rh| !rh.rule_common_cum_mask().is_empty())
    });
    let probe_rules: &[usize] = if has_any_anc_mask {
        let zone_anc = compute_zone_anc_bloom(tree, zone_ids);
        let first_drop = rules.iter().position(|&r| {
            let leader = cache_index.leader_of(r);
            let req = cache_index
                .rule_hashes
                .get(leader)
                .map_or(super::invalidation::Bloom128::ZERO, |rh| {
                    rh.rule_common_cum_mask()
                });
            !zone_anc.contains_all(req)
        });
        if let Some(drop_at) = first_drop {
            probe_rules_buf.reserve(rules.len() - 1);
            probe_rules_buf.extend_from_slice(&rules[..drop_at]);
            for &r in &rules[drop_at + 1..] {
                let leader = cache_index.leader_of(r);
                let req = cache_index
                    .rule_hashes
                    .get(leader)
                    .map_or(super::invalidation::Bloom128::ZERO, |rh| {
                        rh.rule_common_cum_mask()
                    });
                if zone_anc.contains_all(req) {
                    probe_rules_buf.push(r);
                }
            }
            if probe_rules_buf.is_empty() {
                return;
            }
            &probe_rules_buf
        } else {
            rules
        }
    } else {
        rules
    };
    probe_rule_subset(
        tree,
        cache_index,
        sub_cache,
        probe_rules,
        zone_ids,
        isolate_outer_shadow,
        &mut sub_hits,
        &mut sub_pseudo,
    );
    if emit_scoped {
        emit_scoped_hit_adds(&sub_hits, &sub_pseudo, on_patch);
    }
    for (ri, v) in sub_hits {
        let dst = sets.hits.entry(ri).or_default();
        let need_sort = !dst.is_empty();
        dst.extend(v);
        if need_sort {
            dst.sort_unstable_by_key(|&(i, _)| i);
        }
    }
    for (ri, [a, b]) in sub_pseudo {
        let dst = sets.pseudo_hits.entry(ri).or_default();
        for (slot, v) in [a, b].into_iter().enumerate() {
            if !v.is_empty() {
                let need_sort = !dst[slot].is_empty();
                dst[slot].extend(v);
                if need_sort {
                    dst[slot].sort_unstable_by_key(|&(i, _)| i);
                }
            }
        }
    }
}

impl DomTree {
    /// Current revision of the persisted `within_match_cache` for `root`, if
    /// present (O(1) read without taking the cache or consuming dirty stamps).
    #[inline]
    pub fn within_match_cache_rev(&self, root: NodeId) -> Option<u64> {
        let inner = self.borrow_inner();
        inner
            .within_match_cache
            .as_ref()
            .filter(|c| c.root == root)
            .map(|c| c.cache.rev)
    }

    /// Incremental subtree-scoped rule matching for fabricated iframe
    /// subdocuments (`within_root`): caches the compiled [`RuleIndex`] and live
    /// hit sets in an isolated `within_match_cache` slot so repeated iframe
    /// style passes skip selector recompilation and re-probe only mutated nodes
    /// inside `root`.
    ///
    /// Bit-for-bit identical to [`DomTree::rule_match_sets_within`] for `[root]`.
    pub fn rule_match_sets_within_incremental(
        &self,
        rule_selectors: &[&str],
        root: NodeId,
        sheet_sig: u64,
    ) -> Arc<RuleMatchSets> {
        self.rule_match_sets_within_incremental_patched(
            rule_selectors,
            root,
            sheet_sig,
            |_, _, _, _| {},
        )
        .0
    }

    /// Patched variant of [`Self::rule_match_sets_within_incremental`] matching
    /// the exact `(sets, prev_rev, new_rev, mode)` and opcode `0..=4` contract
    /// of [`Self::rule_match_sets_incremental_patched`] so iframe cascades can
    /// maintain persistent per-node rule buckets in O(dirty) without rebuilding
    /// CSR buckets over hundreds of thousands of matched entries.
    pub fn rule_match_sets_within_incremental_patched<F>(
        &self,
        rule_selectors: &[&str],
        root: NodeId,
        sheet_sig: u64,
        on_patch: F,
    ) -> (Arc<RuleMatchSets>, u64, u64, u8)
    where
        F: FnMut(u8, &[usize], &[usize], &[(usize, usize, u32)]),
    {
        self.rule_match_sets_within_incremental_patched_impl(
            rule_selectors,
            root,
            sheet_sig,
            false,
            on_patch,
        )
    }

    /// Outer-document-isolated variant of [`Self::rule_match_sets_within_incremental_patched`]
    /// for iframes containing ShadowRoots (W3C CSS Scoping L1 §3.1): skips shadow
    /// descendants whenever the outer stylesheet has no `::part(...)` rules.
    pub fn rule_match_sets_within_outer_incremental_patched<F>(
        &self,
        rule_selectors: &[&str],
        root: NodeId,
        sheet_sig: u64,
        on_patch: F,
    ) -> (Arc<RuleMatchSets>, u64, u64, u8)
    where
        F: FnMut(u8, &[usize], &[usize], &[(usize, usize, u32)]),
    {
        self.rule_match_sets_within_incremental_patched_impl(
            rule_selectors,
            root,
            sheet_sig,
            true,
            on_patch,
        )
    }

    fn rule_match_sets_within_incremental_patched_impl<F>(
        &self,
        rule_selectors: &[&str],
        root: NodeId,
        sheet_sig: u64,
        isolate_outer_shadow: bool,
        mut on_patch: F,
    ) -> (Arc<RuleMatchSets>, u64, u64, u8)
    where
        F: FnMut(u8, &[usize], &[usize], &[(usize, usize, u32)]),
    {
        let trace = match_trace_enabled();
        let dirty = self.take_within_match_dirty();
        let current_quirks = self.is_quirks();
        let existing = self.take_within_match_cache();
        let fast_hit = existing.as_ref().is_some_and(|c| {
            sheet_sig != 0
                && c.root == root
                && c.cache.isolate_outer_shadow == isolate_outer_shadow
                && c.cache.index.quirks == current_quirks
                && c.cache.css_key == Some(sheet_sig)
                && c.cache.selectors_fp.0 == rule_selectors.len()
                && (rule_selectors.is_empty()
                    || (c.cache.selector_hashes.first().copied()
                        == rule_selectors.first().map(|s| super::hash_selector_pair(s))
                        && c.cache.selector_hashes.last().copied()
                            == rule_selectors.last().map(|s| super::hash_selector_pair(s))))
        });

        let mut cached = if fast_hit {
            existing.expect("checked Some above")
        } else {
            let incoming_fp = selectors_fingerprint(rule_selectors);
            match existing {
                Some(mut c)
                    if c.root == root
                        && c.cache.isolate_outer_shadow == isolate_outer_shadow
                        && c.cache.selectors_fp == incoming_fp
                        && c.cache.index.quirks == current_quirks =>
                {
                    c.cache.css_key = (sheet_sig != 0).then_some(sheet_sig);
                    c
                }
                Some(_) | None => {
                    let (index, selector_hashes) = super::rule_cache::get_or_compile_rule_index(
                        self,
                        rule_selectors,
                        incoming_fp,
                        current_quirks,
                    );
                    let cross_shadows = !isolate_outer_shadow || index.has_part_rules;
                    let mut probe_ids = Vec::new();
                    let mut cached_nodes = FxHashSet::default();
                    let root_is_detached = {
                        let inner = self.borrow_inner();
                        collect_within_probe_ids_scoped_inner(
                            &inner,
                            root,
                            cross_shadows,
                            &mut probe_ids,
                            Some(&mut cached_nodes),
                        );
                        is_detached_root(&inner, root)
                    };
                    let subtree_count = cached_nodes.len();
                    let mut hits = HashMap::new();
                    let mut pseudo_hits = HashMap::new();
                    self.probe_elements_into_scoped(
                        &index,
                        probe_ids,
                        isolate_outer_shadow,
                        &mut hits,
                        &mut pseudo_hits,
                    );
                    compact_hit_maps(&mut hits, &mut pseudo_hits);
                    let sets = Arc::new(RuleMatchSets {
                        hits,
                        specificity: index.specificity.clone(),
                        pseudo_hits,
                    });
                    let rev = super::next_match_set_rev();
                    self.set_within_match_cache(Box::new(WithinMatchCache {
                        root,
                        root_is_detached,
                        subtree_count,
                        cached_nodes,
                        wide_caches: Vec::new(),
                        cache: MatchCacheBox {
                            css_key: (sheet_sig != 0).then_some(sheet_sig),
                            rev,
                            selectors_fp: incoming_fp,
                            selector_hashes,
                            isolate_outer_shadow,
                            index,
                            sets: sets.clone(),
                            sub_buckets_cache: SubBucketsCache::default(),
                        },
                    }));
                    #[cfg(test)]
                    LAST_WITHIN_PATH.with(|c| c.set(Some(WithinSyncPath::ColdBuild)));
                    if trace {
                        eprintln!(
                            "[match-trace] WITHIN-COLD root={} sig={sheet_sig:#x} rules={} nodes={subtree_count}",
                            root.index(),
                            rule_selectors.len()
                        );
                    }
                    return (sets, 0, rev, 2);
                }
            }
        };

        let prev_rev = cached.cache.rev;
        let cross_shadows = !isolate_outer_shadow || cached.cache.index.has_part_rules;

        // Fast path 1: zero dirty mutations -> O(1) Arc clone.
        if !dirty.any() {
            let out = Arc::clone(&cached.cache.sets);
            self.set_within_match_cache(cached);
            #[cfg(test)]
            LAST_WITHIN_PATH.with(|c| c.set(Some(WithinSyncPath::ZeroDirtyHit)));
            return (out, prev_rev, prev_rev, 0);
        }

        let rebuild = |tree: &Self,
                       mut cached: Box<WithinMatchCache>|
         -> (Arc<RuleMatchSets>, u64, u64, u8) {
            cached.wide_caches.clear();
            let mut probe_ids = Vec::new();
            cached.cached_nodes.clear();
            {
                let inner = tree.borrow_inner();
                collect_within_probe_ids_scoped_inner(
                    &inner,
                    root,
                    cross_shadows,
                    &mut probe_ids,
                    Some(&mut cached.cached_nodes),
                );
            }
            cached.subtree_count = cached.cached_nodes.len();
            let mut hits = HashMap::new();
            let mut pseudo_hits = HashMap::new();
            tree.probe_elements_into_scoped(
                &cached.cache.index,
                probe_ids,
                isolate_outer_shadow,
                &mut hits,
                &mut pseudo_hits,
            );
            compact_hit_maps(&mut hits, &mut pseudo_hits);
            let sets = Arc::new(RuleMatchSets {
                hits,
                specificity: cached.cache.index.specificity.clone(),
                pseudo_hits,
            });
            let new_rev = super::next_match_set_rev();
            cached.cache.rev = new_rev;
            cached.cache.sets = sets.clone();
            tree.set_within_match_cache(cached);
            #[cfg(test)]
            LAST_WITHIN_PATH.with(|c| c.set(Some(WithinSyncPath::RebuildReuseIndex)));
            (sets, prev_rev, new_rev, 2)
        };

        if dirty.full || dirty.freed {
            if trace {
                eprintln!(
                    "[match-trace] WITHIN-REBUILD(full) root={} sig={sheet_sig:#x}",
                    root.index()
                );
            }
            return rebuild(self, cached);
        }

        let root_is_detached = {
            let inner = self.borrow_inner();
            is_detached_root(&inner, root)
        };
        cached.root_is_detached = root_is_detached;
        let budget = cached.subtree_count.max(64) / 4;

        // Fast path 2: for a detached root (fabricated iframe), if every
        // recorded mutation anchor lies strictly outside `root` and was not
        // previously in `cached_nodes`, nothing inside `root` can have flipped.
        let total_stamps = dirty.roots.len()
            + dirty.purge_roots.len()
            + dirty.elem_zones.len()
            + dirty.parent_zones.len()
            + dirty.state_nodes.len();
        let attr_keys_present =
            !dirty.classes.is_empty() || !dirty.ids.is_empty() || !dirty.attrs.is_empty();
        if root_is_detached
            && !dirty.state
            && !dirty.live
            && !dirty.elem_zone_full
            && !dirty.parent_zone_full
            && !(attr_keys_present && dirty.elem_zones.is_empty())
            && !(dirty.structure
                && dirty.roots.is_empty()
                && dirty.purge_roots.is_empty()
                && dirty.parent_zones.is_empty())
            && total_stamps <= cached.subtree_count.max(64).saturating_mul(4)
        {
            let any_inside = {
                let inner = self.borrow_inner();
                dirty
                    .roots
                    .iter()
                    .chain(dirty.purge_roots.iter())
                    .chain(dirty.elem_zones.iter())
                    .chain(dirty.parent_zones.iter())
                    .chain(dirty.state_nodes.iter())
                    .any(|&nid| {
                        cached.cached_nodes.contains(&nid)
                            || match_probe_attached_within_scoped(&inner, nid, root, cross_shadows)
                    })
            };
            if !any_inside {
                let out = Arc::clone(&cached.cache.sets);
                self.set_within_match_cache(cached);
                #[cfg(test)]
                LAST_WITHIN_PATH.with(|c| c.set(Some(WithinSyncPath::OutsideSkipHit)));
                return (out, prev_rev, prev_rev, 0);
            }
        }

        let stamp_count = dirty.roots.len() + dirty.purge_roots.len();
        // Repeated `innerHTML` churn on a single container (e.g. TodoMVC
        // Adding100Items) produces tens of thousands of ephemeral dead nodes
        // that Pass 1 skips in O(1) via `!live && !was_cached`; let Pass 1's
        // `purge_seen.len() > budget` gate decide whether real subtree churn
        // warrants a full rebuild.
        if stamp_count > cached.subtree_count.max(64).saturating_mul(24) {
            if trace {
                eprintln!(
                    "[match-trace] WITHIN-REBUILD(stamp-gate) root={} sig={sheet_sig:#x} stamps={stamp_count} nodes={}",
                    root.index(),
                    cached.subtree_count
                );
            }
            return rebuild(self, cached);
        }

        // Pass 1 — element-scoped: inserted, moved, detached, and freed
        // subtrees within `root`. Main-document nodes and ephemeral nodes
        // neither attached under `root` nor previously in `cached_nodes` are
        // skipped in O(1).
        let mut purge_seen: FxHashSet<usize> = FxHashSet::default();
        let mut probe_seen: FxHashSet<NodeId> = FxHashSet::default();
        let mut attached: Vec<NodeId> = Vec::new();
        let mut need_rebuild = false;

        if stamp_count > 0 {
            let inner = self.borrow_inner();
            // NewsSite-style `<main>` navigation replaces ~50–65% of the iframe
            // subtree while keeping `<header>`, `<nav>`, sidebar, and `<footer>`
            // intact. Counting only elements in `attached`/`purge_seen` (and
            // skipping `purge_seen` for brand-new nodes never in `cached_nodes`)
            // lets incremental Pass 1 handle up to ~75% element churn cleanly
            // without falling back to `WITHIN-REBUILD(pass1-gate)`.
            let pass1_elem_budget = cached.subtree_count.max(64).saturating_mul(3) / 4;
            let desc_cap = cached.subtree_count.max(64).saturating_mul(2);
            let mut sub_nodes = Vec::new();
            for &nid in dirty.roots.iter().chain(dirty.purge_roots.iter()) {
                if probe_seen.contains(&nid) {
                    continue;
                }
                let live = is_live_inner(&inner, nid);
                let was_cached = cached.cached_nodes.contains(&nid);
                if !live && !was_cached {
                    continue;
                }
                let is_attached =
                    live && match_probe_attached_within_scoped(&inner, nid, root, cross_shadows);

                if !was_cached && !is_attached {
                    if !root_is_detached
                        && live
                        && match_probe_attached_within_scoped(&inner, root, nid, cross_shadows)
                    {
                        need_rebuild = true;
                        break;
                    }
                    continue;
                }

                let is_elem = !live
                    || inner
                        .nodes
                        .get(nid.index())
                        .and_then(Option::as_ref)
                        .is_none_or(|n| n.is_element());

                if is_attached {
                    let newly_cached = cached.cached_nodes.insert(nid);
                    if !newly_cached && is_elem {
                        purge_seen.insert(nid.index());
                    }
                } else {
                    cached.cached_nodes.remove(&nid);
                    if is_elem {
                        purge_seen.insert(nid.index());
                    }
                }

                if !live {
                    if purge_seen.len() > pass1_elem_budget {
                        need_rebuild = true;
                        break;
                    }
                    continue;
                }

                if probe_seen.insert(nid) {
                    if is_attached && is_elem {
                        attached.push(nid);
                    }
                    if purge_seen.len() > pass1_elem_budget || attached.len() > pass1_elem_budget {
                        need_rebuild = true;
                        break;
                    }
                    sub_nodes.clear();
                    collect_descendants_inclusive_scoped_inner(
                        &inner,
                        nid,
                        cross_shadows,
                        desc_cap,
                        &mut sub_nodes,
                    );
                    if sub_nodes.len() > desc_cap {
                        need_rebuild = true;
                        break;
                    }
                    for &d in &sub_nodes {
                        let d_elem = inner
                            .nodes
                            .get(d.index())
                            .and_then(Option::as_ref)
                            .is_none_or(|n| n.is_element());
                        if is_attached {
                            let newly_cached = cached.cached_nodes.insert(d);
                            if !newly_cached && d_elem {
                                purge_seen.insert(d.index());
                            }
                            if probe_seen.insert(d) && d_elem {
                                attached.push(d);
                            }
                        } else {
                            let was_in = cached.cached_nodes.remove(&d);
                            probe_seen.insert(d);
                            if was_in && d_elem {
                                purge_seen.insert(d.index());
                            }
                        }
                        if purge_seen.len() > pass1_elem_budget
                            || attached.len() > pass1_elem_budget
                        {
                            need_rebuild = true;
                            break;
                        }
                    }
                    if need_rebuild {
                        break;
                    }
                }
            }
        }
        if need_rebuild {
            if trace {
                eprintln!(
                    "[match-trace] WITHIN-REBUILD(pass1-gate) root={} sig={sheet_sig:#x}",
                    root.index()
                );
            }
            return rebuild(self, cached);
        }

        cached.cache.index.maintain_within_wide_caches(
            &mut cached.wide_caches,
            self,
            &dirty,
            root,
            root_is_detached,
            budget,
            &purge_seen,
            &attached,
            |inner, nid| {
                is_live_inner(inner, nid)
                    && match_probe_attached_within_scoped(inner, nid, root, cross_shadows)
            },
        );

        // Pass 2 — rule-scoped: compute affected rules and their within-root
        // re-match zones before mutating `sets`, so large demotions bail cleanly
        // to `rebuild` without cloning the hit map.
        let (mut affected, fired_subj, fired_desc, fired_sib) =
            collect_affected_rules(&cached.cache.index, &dirty);

        // Drop rules whose required interaction state (`:hover`/`:active`/`:focus`)
        // is completely inactive tree-wide AND which have zero existing hits to
        // purge — avoids routing/bucketing ~40 dead `:hover ~ ...` structural
        // rules on every DOM insert/remove in Complex-DOM.
        if !affected.is_empty() {
            let active_state = active_tree_state(self);
            let idx = &cached.cache.index;
            let cur_sets = &cached.cache.sets;
            affected.retain(|&r| {
                let leader = idx.leader_of(r);
                let req = idx
                    .rule_hashes
                    .get(leader)
                    .map_or(0, |rh| rh.rule_req_state);
                (req & !active_state) == 0
                    || cur_sets.hits.contains_key(&r)
                    || cur_sets.pseudo_hits.contains_key(&r)
            });
        }

        let scoped_state = !dirty.state && !dirty.state_nodes.is_empty();
        let routed = route_affected_rules(
            &cached.cache.index.rules,
            &cached.cache.index.deps,
            &dirty,
            &affected,
            &fired_subj,
            &fired_desc,
            &fired_sib,
            attr_keys_present,
        );
        let mut wide = routed.wide;
        let mut elem = routed.elem;
        let mut subtree = routed.subtree;
        let mut parent = routed.parent;
        let mut parent_sub = routed.parent_sub;
        // Pass 1 probes every element in `attached` against ALL rules in
        // `RuleIndex` against the post-mutation DOM; excluding them from
        // Pass 2's scoped zones avoids re-probing newly inserted subtrees
        // multiple times and prevents false budget demotions to `wide`.
        let attached_skip: Option<FxHashSet<NodeId>> = (!attached.is_empty()
            && !affected.is_empty())
        .then(|| attached.iter().copied().collect());
        let mut state_zones = if scoped_state {
            resolve_state_buckets(
                self,
                &dirty.state_nodes,
                Some(root),
                root_is_detached,
                budget,
                routed.state_buckets,
                &mut wide,
            )
        } else {
            Vec::new()
        };
        if let Some(ref skip) = attached_skip {
            for (_, seen, ids) in &mut state_zones {
                ids.retain(|id| {
                    if skip.contains(id) {
                        seen.remove(&id.index());
                        false
                    } else {
                        true
                    }
                });
            }
            state_zones.retain(|(_, _, ids)| !ids.is_empty());
        }

        let elem_forced_wide = dirty.elem_zone_full;
        let parent_forced_wide = dirty.parent_zone_full;
        let demote = |want_wide: bool,
                      anchors: &FxHashSet<NodeId>,
                      rules: &[usize],
                      reach: ZoneReach|
         -> (bool, FxHashSet<usize>, Vec<NodeId>) {
            if rules.is_empty() {
                return (false, FxHashSet::default(), Vec::new());
            }
            if want_wide || anchors.is_empty() {
                return (true, FxHashSet::default(), Vec::new());
            }
            let inv_owned = (reach == ZoneReach::Subtree)
                .then(|| cached.cache.index.invalidation.union_for_rules(rules));
            let inv_ref = inv_owned.as_ref().filter(|set| !set.is_unrestricted());
            match build_zone_within(
                self,
                anchors,
                &dirty.elem_zones,
                attached_skip.as_ref(),
                inv_ref,
                root,
                root_is_detached,
                budget,
                reach,
            ) {
                Some((seen, ids)) => (false, seen, ids),
                None => (true, FxHashSet::default(), Vec::new()),
            }
        };

        let (elem_wide, elem_seen, elem_ids) = demote(
            elem_forced_wide,
            &dirty.elem_zones,
            &elem,
            ZoneReach::Anchors,
        );
        let (subtree_wide, subtree_seen, subtree_ids) = demote(
            elem_forced_wide,
            &dirty.elem_zones,
            &subtree,
            ZoneReach::Subtree,
        );
        let (parent_wide, parent_seen, parent_ids) = demote(
            parent_forced_wide,
            &dirty.parent_zones,
            &parent,
            ZoneReach::Children,
        );
        let (parent_sub_wide, parent_sub_seen, parent_sub_ids) = demote(
            parent_forced_wide,
            &dirty.parent_zones,
            &parent_sub,
            ZoneReach::Subtree,
        );

        if elem_wide {
            wide.append(&mut elem);
        }
        if subtree_wide {
            wide.append(&mut subtree);
        }
        if parent_wide {
            wide.append(&mut parent);
        }
        if parent_sub_wide {
            wide.append(&mut parent_sub);
        }
        if !wide.is_empty() {
            wide.sort_unstable();
            wide.dedup();
        }

        let rule_count = cached.cache.index.rules.len();
        if wide.len() * 2 > rule_count && rule_count >= 8 {
            if trace {
                eprintln!(
                    "[match-trace] WITHIN-REBUILD(wide-gate) root={} sig={sheet_sig:#x} wide={} rules={rule_count}",
                    root.index(),
                    wide.len()
                );
            }
            return rebuild(self, cached);
        }

        let no_pass2_work = wide.is_empty()
            && state_zones.is_empty()
            && elem_ids.is_empty()
            && subtree_ids.is_empty()
            && parent_ids.is_empty()
            && parent_sub_ids.is_empty();
        if purge_seen.is_empty() && attached.is_empty() && no_pass2_work {
            cached.subtree_count = cached.cached_nodes.len();
            let out = Arc::clone(&cached.cache.sets);
            self.set_within_match_cache(cached);
            #[cfg(test)]
            LAST_WITHIN_PATH.with(|c| c.set(Some(WithinSyncPath::Incremental(0))));
            return (out, prev_rev, prev_rev, 0);
        }

        let mut sets = Arc::unwrap_or_clone(cached.cache.sets);
        let cache_index: &RuleIndex = &cached.cache.index;
        let emit_scoped = true;

        if !purge_seen.is_empty() {
            if emit_scoped {
                let purged_slots: Vec<usize> = purge_seen.iter().copied().collect();
                on_patch(0, &purged_slots, &[], &[]);
            }
            if purge_seen.len() <= 16 {
                let mut purge_sorted: Vec<usize> = purge_seen.iter().copied().collect();
                purge_sorted.sort_unstable();
                for rule_hits in sets
                    .hits
                    .values_mut()
                    .chain(sets.pseudo_hits.values_mut().flat_map(|s| s.iter_mut()))
                {
                    purge_sorted_small(rule_hits, &purge_sorted, None);
                }
            } else {
                let (min_p, max_p) = purge_seen
                    .iter()
                    .fold((usize::MAX, 0usize), |(mn, mx), &s| (mn.min(s), mx.max(s)));
                for rule_hits in sets
                    .hits
                    .values_mut()
                    .chain(sets.pseudo_hits.values_mut().flat_map(|s| s.iter_mut()))
                {
                    if rule_hits.is_empty()
                        || rule_hits[rule_hits.len() - 1].0 < min_p
                        || rule_hits[0].0 > max_p
                    {
                        continue;
                    }
                    rule_hits.retain(|&(i, _)| !purge_seen.contains(&i));
                }
            }
        }
        if !attached.is_empty() {
            let mut new_hits = HashMap::new();
            let mut new_pseudo = HashMap::new();
            self.probe_elements_into_scoped(
                cache_index,
                attached,
                isolate_outer_shadow,
                &mut new_hits,
                &mut new_pseudo,
            );
            if emit_scoped {
                emit_scoped_hit_adds(&new_hits, &new_pseudo, &mut on_patch);
            }
            for (ri, v) in new_hits {
                let dst = sets.hits.entry(ri).or_default();
                let need_sort = !dst.is_empty();
                dst.extend(v);
                if need_sort {
                    dst.sort_unstable_by_key(|&(i, _)| i);
                }
            }
            for (ri, [a, b]) in new_pseudo {
                let dst = sets.pseudo_hits.entry(ri).or_default();
                for (slot, v) in [a, b].into_iter().enumerate() {
                    if !v.is_empty() {
                        let need_sort = !dst[slot].is_empty();
                        dst[slot].extend(v);
                        if need_sort {
                            dst[slot].sort_unstable_by_key(|&(i, _)| i);
                        }
                    }
                }
            }
        }

        let live_subtree_count = cached.cached_nodes.len();
        if !no_pass2_work {
            let sub_cache = &mut cached.cache.sub_buckets_cache;
            reprobe_wide_rules_within(
                self,
                cache_index,
                sub_cache,
                &mut cached.wide_caches,
                &mut sets,
                root,
                root_is_detached,
                live_subtree_count,
                budget,
                &wide,
                isolate_outer_shadow,
                emit_scoped,
                &mut on_patch,
            );
            for (rules, seen, ids) in &state_zones {
                reprobe_rules_within(
                    self,
                    cache_index,
                    sub_cache,
                    &mut sets,
                    rules,
                    seen,
                    ids,
                    isolate_outer_shadow,
                    emit_scoped,
                    &mut on_patch,
                );
            }
            reprobe_rules_within(
                self,
                cache_index,
                sub_cache,
                &mut sets,
                &elem,
                &elem_seen,
                &elem_ids,
                isolate_outer_shadow,
                emit_scoped,
                &mut on_patch,
            );
            reprobe_rules_within(
                self,
                cache_index,
                sub_cache,
                &mut sets,
                &subtree,
                &subtree_seen,
                &subtree_ids,
                isolate_outer_shadow,
                emit_scoped,
                &mut on_patch,
            );
            reprobe_rules_within(
                self,
                cache_index,
                sub_cache,
                &mut sets,
                &parent,
                &parent_seen,
                &parent_ids,
                isolate_outer_shadow,
                emit_scoped,
                &mut on_patch,
            );
            reprobe_rules_within(
                self,
                cache_index,
                sub_cache,
                &mut sets,
                &parent_sub,
                &parent_sub_seen,
                &parent_sub_ids,
                isolate_outer_shadow,
                emit_scoped,
                &mut on_patch,
            );
        }

        if !purge_seen.is_empty() {
            sets.hits.retain(|_, v| !v.is_empty());
            sets.pseudo_hits
                .retain(|_, s| s.iter().any(|v| !v.is_empty()));
        } else {
            for &r in &affected {
                if sets.hits.get(&r).is_some_and(Vec::is_empty) {
                    sets.hits.remove(&r);
                }
                if sets
                    .pseudo_hits
                    .get(&r)
                    .is_some_and(|s| s.iter().all(Vec::is_empty))
                {
                    sets.pseudo_hits.remove(&r);
                }
            }
        }

        cached.subtree_count = cached.cached_nodes.len();
        let new_rev = super::next_match_set_rev();
        cached.cache.rev = new_rev;
        let out = Arc::new(sets);
        cached.cache.sets = Arc::clone(&out);
        self.set_within_match_cache(cached);
        #[cfg(test)]
        LAST_WITHIN_PATH.with(|c| c.set(Some(WithinSyncPath::Incremental(affected.len()))));
        if trace {
            eprintln!(
                "[match-trace] WITHIN-INC root={} sig={sheet_sig:#x} purged={} affected={}",
                root.index(),
                purge_seen.len(),
                affected.len()
            );
        }
        (out, prev_rev, new_rev, if emit_scoped { 1 } else { 2 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::{Attribute, NodeData, ShadowRootMode};
    use crate::tree_sink::parse_html;
    use diting_html5ever::{LocalName, Namespace, QualName, ns};

    fn mk_el(tag: &str, attrs: &[(&str, &str)]) -> NodeData {
        NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from(tag)),
            attrs: attrs
                .iter()
                .map(|(k, v)| Attribute {
                    name: QualName::new(None, Namespace::default(), LocalName::from(*k)),
                    value: (*v).to_string(),
                })
                .collect(),
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        }
    }

    fn mk_text(s: &str) -> NodeData {
        NodeData::Text {
            contents: s.to_string(),
        }
    }

    fn build_host_and_iframe() -> (DomTree, NodeId, NodeId) {
        let mut pad = String::new();
        for i in 0..40 {
            pad.push_str(&format!("<p class=\"main-pad\">m{i}</p>"));
        }
        let tree = parse_html(&format!(
            r#"<!DOCTYPE html><html><body>
                <div id="main-box" class="card"><span class="m">host</span></div>
                {pad}
            </body></html>"#
        ));
        let iframe_root = tree.new_node(mk_el("html", &[("data-frame", "1")]));
        tree.set_subdoc_root(iframe_root, true);
        let iframe_body = tree.new_node(mk_el("body", &[]));
        tree.append_child(iframe_root, iframe_body);
        (tree, iframe_root, iframe_body)
    }

    #[test]
    fn subdoc_root_matches_css_root_rule_in_uncached_and_incremental() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        let child = tree.new_node(mk_el("div", &[("class", "box")]));
        tree.append_child(iframe_body, child);

        let sels = [":root", ":root[data-frame='1']", ":root .box", ".box"];

        // Uncached path (`probe.rs` fix): `:root` must match `iframe_root`.
        let fresh = tree.rule_match_sets_within(&sels, &[iframe_root]);
        assert_eq!(
            fresh
                .hits
                .get(&0)
                .map(|v| v.iter().map(|&(i, _)| i).collect::<Vec<_>>()),
            Some(vec![iframe_root.index()]),
            ":root must match subdoc_root"
        );
        assert_eq!(
            fresh
                .hits
                .get(&1)
                .map(|v| v.iter().map(|&(i, _)| i).collect::<Vec<_>>()),
            Some(vec![iframe_root.index()]),
            ":root[data-frame='1'] must match subdoc_root"
        );
        assert_eq!(
            fresh
                .hits
                .get(&2)
                .map(|v| v.iter().map(|&(i, _)| i).collect::<Vec<_>>()),
            Some(vec![child.index()]),
            ":root .box must match child inside subdoc_root"
        );

        // Incremental path must match bit-for-bit.
        let inc0 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ColdBuild)
        );
        assert_eq!(*inc0, fresh);

        // Attribute mutation on subdoc_root updates `:root[data-frame='1']` incrementally.
        tree.set_attribute_noted(iframe_root, "data-frame", "2");
        let inc1 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(*inc1, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!inc1.hits.contains_key(&1));
        assert!(inc1.hits.contains_key(&0));

        // Deactivating subdoc_root evicts the cache and stops matching `:root`.
        tree.set_subdoc_root(iframe_root, false);
        assert!(!tree.has_within_match_cache());
        let inc2 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ColdBuild)
        );
        assert_eq!(*inc2, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!inc2.hits.contains_key(&0));
    }

    #[test]
    fn within_incremental_bit_for_bit_parity_across_all_mutations() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        // Pad iframe so small mutations stay well under the 25% incremental budget.
        for i in 0..80 {
            let p = tree.new_node(mk_el("p", &[("class", "pad")]));
            let t = tree.new_node(mk_text(&format!("p{i}")));
            tree.append_child(p, t);
            tree.append_child(iframe_body, p);
        }

        let wrap = tree.new_node(mk_el("section", &[("id", "wrap"), ("class", "alpha")]));
        let item1 = tree.new_node(mk_el("div", &[("class", "item first"), ("data-k", "1")]));
        let item2 = tree.new_node(mk_el("div", &[("class", "item"), ("data-k", "2")]));
        let item3 = tree.new_node(mk_el("div", &[("class", "item")]));
        let empty_box = tree.new_node(mk_el("span", &[("class", "empty-box")]));
        let chk = tree.new_node(mk_el("input", &[("type", "checkbox")]));
        let btn = tree.new_node(mk_el("button", &[("class", "btn")]));

        tree.append_child(iframe_body, wrap);
        tree.append_child(wrap, item1);
        tree.append_child(wrap, item2);
        tree.append_child(wrap, item3);
        tree.append_child(wrap, empty_box);
        tree.append_child(wrap, chk);
        tree.append_child(wrap, btn);

        let sels = [
            ":root",
            "#wrap",
            ".alpha .item",
            ".first + .item",
            ".item:nth-child(2)",
            ".item:last-child",
            "span.empty-box:empty",
            "[data-k='1']",
            "[data-k='9']",
            "section:has(.mark)",
            "button:hover",
            "input:checked",
            ".item::before",
            ".pad",
            ".u0",
            ".u1",
            ".u2",
            ".u3",
            ".u4",
            ".u5",
        ];

        let check = |label: &str, expect_incremental: bool| {
            let got = tree.rule_match_sets_within_incremental(&sels, iframe_root, 42);
            let fresh = tree.rule_match_sets_within(&sels, &[iframe_root]);
            assert_eq!(*got, fresh, "parity mismatch after: {label}");
            if expect_incremental {
                assert!(
                    matches!(
                        LAST_WITHIN_PATH.with(|c| c.get()),
                        Some(WithinSyncPath::Incremental(_))
                    ),
                    "expected incremental path after {label}, got {:?}",
                    LAST_WITHIN_PATH.with(|c| c.get())
                );
            }
            got
        };

        // Cold build.
        let s0 = check("cold build", false);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ColdBuild)
        );

        // Zero-dirty hit: O(1) Arc::ptr_eq.
        let s0_again = tree.rule_match_sets_within_incremental(&sels, iframe_root, 42);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ZeroDirtyHit)
        );
        assert!(Arc::ptr_eq(&s0, &s0_again));

        // 1. Class write (subject + descendant + sibling combinator).
        tree.set_attribute_noted(wrap, "class", "beta");
        check("wrap class alpha->beta", true);
        tree.set_attribute_noted(wrap, "class", "alpha");
        check("wrap class beta->alpha", true);

        // 2. ID write.
        tree.set_attribute_noted(wrap, "id", "wrap2");
        check("id wrap->wrap2", true);
        tree.set_attribute_noted(wrap, "id", "wrap");
        check("id wrap2->wrap", true);

        // 3. Attribute write (`[data-k]`).
        tree.set_attribute_noted(item1, "data-k", "9");
        check("attr data-k 1->9", true);

        // 4. `:has(.mark)` flip via class write on descendant.
        tree.set_attribute_noted(item3, "class", "item mark");
        let s_has = check("add .mark for :has", true);
        assert!(s_has.hits.contains_key(&9), "section:has(.mark) must match");
        tree.set_attribute_noted(item3, "class", "item");
        let s_no_has = check("remove .mark for :has", true);
        assert!(
            !s_no_has.hits.contains_key(&9),
            "section:has(.mark) must clear"
        );

        // 5. Text mutation (`:empty`).
        let txt = tree.new_node(mk_text(""));
        tree.append_child(empty_box, txt);
        check("append empty text", true);
        tree.append_text(empty_box, "hello");
        let s_nonempty = check("append_text non-empty", true);
        assert!(!s_nonempty.hits.contains_key(&6), ":empty must clear");
        tree.with_node_mut(txt, |n| {
            if let NodeData::Text { contents } = &mut n.data {
                contents.clear();
            }
        });
        tree.note_text_change(txt);
        let s_empty = check("note_text_change back to empty", true);
        assert!(s_empty.hits.contains_key(&6), ":empty must restore");

        // 6. Sibling insertion (`insert_before`) and removal (`remove`) affecting `:nth-child` / `+`.
        let inserted = tree.new_node(mk_el("div", &[("class", "item first")]));
        tree.insert_before(item1, inserted);
        check("insert_before item1", true);
        tree.remove(inserted);
        check("remove inserted", true);

        // 7. State bits (`:hover`) and live control state (`:checked`).
        tree.set_hovered_node(Some(btn));
        let s_hov = check("set_hovered_node btn", true);
        assert!(s_hov.hits.contains_key(&10), "button:hover must match");
        tree.set_hovered_node(None);
        let s_no_hov = check("clear hovered", true);
        assert!(!s_no_hov.hits.contains_key(&10));

        tree.with_node_mut(chk, |n| {
            if let NodeData::Element { live_checked, .. } = &mut n.data {
                *live_checked = Some(true);
            }
        });
        tree.note_live_change();
        let s_chk = check("live_checked = true", true);
        assert!(s_chk.hits.contains_key(&11), "input:checked must match");

        // 8. Forced full rebuild (`note_restyle`) reuses compiled RuleIndex without recompilation.
        tree.note_restyle(wrap);
        let s_rebuilt = tree.rule_match_sets_within_incremental(&sels, iframe_root, 42);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::RebuildReuseIndex)
        );
        assert_eq!(
            *s_rebuilt,
            tree.rule_match_sets_within(&sels, &[iframe_root])
        );
    }

    #[test]
    fn main_doc_and_iframe_dirty_stamps_are_completely_isolated() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        let iframe_el = tree.new_node(mk_el("div", &[("class", "card")]));
        tree.append_child(iframe_body, iframe_el);

        let main_sels = [".card", ".hot", ".m"];
        let iframe_sels = [".card", ".hot", ":root", "div:has(.hot)"];

        // Prime both main-doc and iframe caches.
        let m0 = tree.rule_match_sets_incremental(&main_sels, 1);
        let f0 = tree.rule_match_sets_within_incremental(&iframe_sels, iframe_root, 2);
        assert!(!tree.match_dirty_any());
        assert!(!tree.within_match_dirty_any());

        // Mutate iframe ONLY: strict epoch/match_dirty isolation ensures main-doc
        // `match_dirty` is NOT dirtied at all, and main-doc sync leaves iframe's
        // `within_match_dirty` intact!
        tree.set_attribute_noted(iframe_el, "class", "card hot");
        assert!(
            !tree.match_dirty_any(),
            "detached iframe edit must NOT dirty main-doc match_dirty"
        );
        assert!(tree.within_match_dirty_any());

        let m1 = tree.rule_match_sets_incremental(&main_sels, 1);
        assert!(Arc::ptr_eq(&m0, &m1), "iframe edit must reuse main-doc Arc");
        assert_eq!(*m1, tree.rule_match_sets(&main_sels));
        assert!(
            tree.within_match_dirty_any(),
            "main sync MUST NOT steal within_match_dirty!"
        );

        let f1 = tree.rule_match_sets_within_incremental(&iframe_sels, iframe_root, 2);
        assert_eq!(
            *f1,
            tree.rule_match_sets_within(&iframe_sels, &[iframe_root])
        );
        assert!(f1.hits.contains_key(&1), "iframe .hot must match");
        assert!(!tree.within_match_dirty_any());

        // Mutate main-doc ONLY: detached iframe `within_match_dirty` stays clean
        // (ZeroDirtyHit, Arc::ptr_eq!) AND iframe sync must NOT steal main-doc dirty!
        let main_box = tree.get_element_by_id("main-box").unwrap();
        tree.set_attribute_noted(main_box, "class", "card hot");
        assert!(tree.match_dirty_any());
        assert!(
            !tree.within_match_dirty_any(),
            "main-doc edit must NOT dirty detached iframe within_match_dirty"
        );

        let f2 = tree.rule_match_sets_within_incremental(&iframe_sels, iframe_root, 2);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ZeroDirtyHit)
        );
        assert!(
            Arc::ptr_eq(&f1, &f2),
            "main-doc-only edit must reuse iframe Arc"
        );
        assert!(
            tree.match_dirty_any(),
            "iframe sync MUST NOT steal main-doc match_dirty!"
        );

        // Mutate an UNRELATED detached subtree: `within_match_dirty` receives the
        // detached stamp, and iframe sync skips it via OutsideSkipHit (Arc::ptr_eq!).
        let other_detached = tree.new_node(mk_el("div", &[("class", "card")]));
        tree.set_attribute_noted(other_detached, "class", "card hot");
        assert!(tree.within_match_dirty_any());
        let f3 = tree.rule_match_sets_within_incremental(&iframe_sels, iframe_root, 2);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::OutsideSkipHit)
        );
        assert!(Arc::ptr_eq(&f1, &f3));

        let m2 = tree.rule_match_sets_incremental(&main_sels, 1);
        assert_eq!(*m2, tree.rule_match_sets(&main_sels));
        assert!(m2.hits.contains_key(&1), "main-doc .hot must still be seen");
        assert_ne!(*m0, *m2);
        assert_ne!(*f0, *f1);
    }

    #[test]
    fn nested_shadow_dom_inside_subdoc_root_matches_and_updates_incrementally() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        for _ in 0..50 {
            let p = tree.new_node(mk_el("p", &[("class", "pad")]));
            tree.append_child(iframe_body, p);
        }

        let host1 = tree.new_node(mk_el("x-outer", &[("class", "h1")]));
        tree.append_child(iframe_body, host1);
        let sr1 = tree
            .attach_shadow_root(host1, ShadowRootMode::Open)
            .unwrap();
        let host2 = tree.new_node(mk_el("x-inner", &[("class", "h2")]));
        tree.append_child(sr1, host2);
        let sr2 = tree
            .attach_shadow_root(host2, ShadowRootMode::Open)
            .unwrap();
        let leaf = tree.new_node(mk_el("span", &[("class", "deep")]));
        tree.append_child(sr2, leaf);

        let sels = [
            ":root", ".h1", ".h2", ".deep", ".deep2", ".pad", ".u0", ".u1", ".u2", ".u3",
        ];

        // Cold build must reach both level-1 and level-2 nested shadow descendants.
        let s0 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 7);
        let fresh0 = tree.rule_match_sets_within(&sels, &[iframe_root]);
        assert_eq!(*s0, fresh0);
        assert_eq!(
            s0.hits
                .get(&3)
                .map(|v| v.iter().map(|&(i, _)| i).collect::<Vec<_>>()),
            Some(vec![leaf.index()]),
            "nested shadow descendant .deep must match"
        );

        // Class mutation inside nested shadow root updates incrementally.
        tree.set_attribute_noted(leaf, "class", "deep2");
        let s1 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 7);
        assert!(matches!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::Incremental(_))
        ));
        assert_eq!(*s1, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!s1.hits.contains_key(&3));
        assert!(s1.hits.contains_key(&4));

        // Appending a new sibling inside nested shadow root updates incrementally.
        let leaf2 = tree.new_node(mk_el("span", &[("class", "deep")]));
        tree.append_child(sr2, leaf2);
        let s2 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 7);
        assert!(matches!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::Incremental(_))
        ));
        assert_eq!(*s2, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(s2.hits.contains_key(&3));

        // Detaching outer host purges all nested shadow descendants cleanly.
        tree.detach(host1);
        let s3 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 7);
        assert_eq!(*s3, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!s3.hits.contains_key(&1));
        assert!(!s3.hits.contains_key(&2));
        assert!(!s3.hits.contains_key(&3));
        assert!(!s3.hits.contains_key(&4));

        // Re-attaching outer host restores all nested shadow descendants cleanly.
        tree.append_child(iframe_body, host1);
        let s4 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 7);
        assert_eq!(*s4, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(s4.hits.contains_key(&3));
        assert!(s4.hits.contains_key(&4));
    }

    #[test]
    fn within_cache_eviction_on_root_swap_remove_and_idle_clear() {
        let (tree, root1, body1) = build_host_and_iframe();
        let el1 = tree.new_node(mk_el("div", &[("class", "a")]));
        tree.append_child(body1, el1);

        let root2 = tree.new_node(mk_el("html", &[]));
        tree.set_subdoc_root(root2, true);
        let el2 = tree.new_node(mk_el("div", &[("class", "b")]));
        tree.append_child(root2, el2);

        let sels = [":root", ".a", ".b"];

        let r1 = tree.rule_match_sets_within_incremental(&sels, root1, 1);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ColdBuild)
        );
        assert!(tree.has_within_match_cache());
        assert_eq!(*r1, tree.rule_match_sets_within(&sels, &[root1]));

        // Swapping to root2 misses cache and builds for root2.
        let r2 = tree.rule_match_sets_within_incremental(&sels, root2, 1);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ColdBuild)
        );
        assert_eq!(*r2, tree.rule_match_sets_within(&sels, &[root2]));
        assert!(!r2.hits.contains_key(&1));
        assert!(r2.hits.contains_key(&2));

        // Removing active root2 evicts cache and clears within_match_dirty.
        tree.remove(root2);
        assert!(!tree.has_within_match_cache());
        assert!(!tree.within_match_dirty_any());

        // Rebuild on root1, then verify clear_idle_caches evicts it.
        let r1_again = tree.rule_match_sets_within_incremental(&sels, root1, 1);
        assert_eq!(*r1_again, *r1);
        assert!(tree.has_within_match_cache());
        tree.clear_idle_caches();
        assert!(!tree.has_within_match_cache());
        assert!(!tree.within_match_dirty_any());

        // Removing an ancestor container holding cached root also evicts it.
        let outer = tree.new_node(mk_el("div", &[]));
        let sub = tree.new_node(mk_el("section", &[("class", "a")]));
        tree.append_child(outer, sub);
        let _ = tree.rule_match_sets_within_incremental(&sels, sub, 9);
        assert!(tree.has_within_match_cache());
        tree.remove(outer);
        assert!(!tree.has_within_match_cache());
    }

    #[test]
    fn same_window_slot_recycle_mixed_mutations_fast_paths_and_quirks() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        for _ in 0..60 {
            let p = tree.new_node(mk_el("p", &[("class", "pad")]));
            tree.append_child(iframe_body, p);
        }
        let victim = tree.new_node(mk_el("div", &[("class", "old")]));
        let box_el = tree.new_node(mk_el("div", &[("class", "box")]));
        let text_host = tree.new_node(mk_el("span", &[("class", "t")]));
        tree.append_child(iframe_body, victim);
        tree.append_child(iframe_body, box_el);
        tree.append_child(iframe_body, text_host);

        let sels = [
            ".old",
            ".fresh",
            ".MixedCase",
            ".box > .child",
            "span.t:empty",
            ".pad",
            ".u0",
            ".u1",
            ".u2",
            ".u3",
        ];

        let s0 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // 1. Same-window remove + slot recycle inside iframe + main-doc noise.
        let victim_slot = victim.index();
        tree.remove(victim);
        let recycled = tree.new_node(mk_el("div", &[("class", "fresh")]));
        assert_eq!(recycled.index(), victim_slot);
        tree.append_child(iframe_body, recycled);
        let main_box = tree.get_element_by_id("main-box").unwrap();
        let main_extra = tree.new_node(mk_el("div", &[("class", "old")]));
        tree.append_child(main_box, main_extra);
        let s1 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert!(matches!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::Incremental(_))
        ));
        assert_eq!(*s1, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!s1.hits.contains_key(&0), "freed .old must purge");
        assert!(s1.hits.contains_key(&1), "recycled .fresh must match");

        // 2. Fast mutation paths inside iframe: set_attribute_fast,
        //    append_child_detached_fast, splice_fragment_children,
        //    set_element_text_single_borrow.
        let _ = tree.set_attribute_fast(recycled, "class", "mixedcase", false, false);
        let s2 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(*s2, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(
            !s2.hits.contains_key(&2),
            "no-quirks .MixedCase must not match mixedcase"
        );

        let fast_child = tree.new_node(mk_el("div", &[("class", "child")]));
        assert!(tree.append_child_detached_fast(box_el, fast_child, true));
        let s3 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(*s3, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(s3.hits.contains_key(&3));

        let frag = tree.new_node(NodeData::DocumentFragment);
        let spliced = tree.new_node(mk_el("div", &[("class", "child")]));
        tree.append_child(frag, spliced);
        assert!(tree.splice_fragment_children(box_el, frag));
        let s4 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(*s4, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert_eq!(s4.hits.get(&3).map(Vec::len), Some(2));

        let mut detached_text = Vec::new();
        assert_eq!(
            tree.set_element_text_single_borrow(
                text_host,
                "hi",
                &|_| false,
                true,
                &mut detached_text
            ),
            Some(false)
        );
        let s5 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(*s5, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(
            !s5.hits.contains_key(&4),
            ":empty must clear after fast text write"
        );

        // 3. Quirks mode flip invalidates compiled buckets and matches case-insensitively.
        tree.set_quirks(true);
        let s6 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ColdBuild)
        );
        assert_eq!(*s6, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(
            s6.hits.contains_key(&2),
            "quirks .MixedCase must match mixedcase"
        );
    }

    #[test]
    fn non_detached_root_tracks_ancestor_attribute_changes() {
        let tree = parse_html(
            r#"<!DOCTYPE html><html><body>
                <div id="outer" class="light">
                    <section id="sub"><span class="lbl">hi</span></section>
                </div>
            </body></html>"#,
        );
        let outer = tree.get_element_by_id("outer").unwrap();
        let sub = tree.get_element_by_id("sub").unwrap();
        let sels = [".dark .lbl", ".lbl"];

        let s0 = tree.rule_match_sets_within_incremental(&sels, sub, 1);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[sub]));
        assert!(!s0.hits.contains_key(&0));

        tree.set_attribute_noted(outer, "class", "dark");
        let s1 = tree.rule_match_sets_within_incremental(&sels, sub, 1);
        assert_eq!(*s1, tree.rule_match_sets_within(&sels, &[sub]));
        assert!(
            s1.hits.contains_key(&0),
            "ancestor .dark flip must update connected subroot"
        );
    }

    #[test]
    fn within_incremental_patched_emits_exact_ops_and_small_purge_parity() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        let mut nodes = Vec::new();
        // 10 groups of 8 rows so each parent group stays well under the 25%
        // incremental zone budget and sibling combinators stay scoped (mode 1).
        for g in 0..10 {
            let group = tree.new_node(mk_el("section", &[("class", "grp")]));
            tree.append_child(iframe_body, group);
            for i in 0..8 {
                let cls = if (g * 8 + i) % 2 == 0 {
                    "row even"
                } else {
                    "row odd"
                };
                let n = tree.new_node(mk_el("div", &[("class", cls)]));
                tree.append_child(group, n);
                nodes.push(n);
            }
        }
        let sels = [
            ".row",
            ".even",
            ".odd",
            ".hot",
            ".hot::before",
            ".row + .hot",
        ];

        let (s0, prev0, rev0, mode0) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            42,
            |_, _, _, _| {},
        );
        assert_eq!(mode0, 2, "cold build must report mode 2");
        assert_eq!(prev0, 0);
        assert_ne!(rev0, 0);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // Zero-dirty call reports mode 0 and unchanged rev.
        let (s_idle, p_idle, r_idle, m_idle) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            42,
            |_, _, _, _| {
                panic!("zero-dirty sync must not emit patch ops");
            },
        );
        assert_eq!(m_idle, 0);
        assert_eq!(p_idle, rev0);
        assert_eq!(r_idle, rev0);
        assert_eq!(*s_idle, *s0);

        // Single-node class mutation + pseudo appearance must emit scoped patch ops (mode 1)
        // and match cold `rule_match_sets_within` bit-for-bit.
        tree.set_attribute_noted(nodes[10], "class", "row even hot");
        let mut ops = Vec::new();
        let (s1, p1, r1, m1) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            42,
            |op, a1, a2, triples| ops.push((op, a1.len(), a2.len(), triples.len())),
        );
        assert_eq!(m1, 1, "scoped class edit must emit mode 1");
        assert_eq!(p1, rev0);
        assert_ne!(r1, rev0);
        assert!(!ops.is_empty());
        assert_eq!(*s1, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // Single-node detach exercises the small-purge binary-search path.
        tree.detach(nodes[10]);
        let mut detach_ops = Vec::new();
        let (s2, p2, r2, m2) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            42,
            |op, _, _, _| detach_ops.push(op),
        );
        assert_eq!(m2, 1);
        assert_eq!(p2, r1);
        assert_ne!(r2, r1);
        assert!(
            detach_ops.contains(&0),
            "detach must emit PurgeAll opcode 0"
        );
        assert_eq!(*s2, tree.rule_match_sets_within(&sels, &[iframe_root]));
    }

    #[test]
    fn within_ephemeral_innerhtml_churn_and_live_change_stay_incremental() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        // 500 decoy pairs = 1,000+ nodes (budget ~250), so 45 surviving items
        // (~180 nodes) stay under the 25% incremental budget while >4,000
        // ephemeral nodes are created and freed in the same frame.
        for _ in 0..500 {
            let svg = tree.new_node(mk_el("svg", &[("class", "spectrum-Icon")]));
            let path = tree.new_node(mk_el("path", &[("class", "svg-fill")]));
            tree.append_child(svg, path);
            tree.append_child(iframe_body, svg);
        }
        let list = tree.new_node(mk_el("ul", &[("class", "todo-list")]));
        let input_new = tree.new_node(mk_el("input", &[("class", "new-todo"), ("type", "text")]));
        tree.append_child(iframe_body, input_new);
        tree.append_child(iframe_body, list);

        let mut sels: Vec<&str> = vec![
            ".todo-list li",
            ".todo-list li.completed",
            ".todo-list li:last-child",
            ".todo-list li:empty",
            "input:checked",
            ".spectrum-Icon:hover",
            ".spectrum-Icon",
            ".u0",
            ".u1",
            ".u2",
            ".u3",
            ".u4",
        ];
        sels.extend(std::iter::repeat_n(".svg-fill", 20));

        let s0 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 99);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // Simulate repeated innerHTML churn (1..=45 items) + live control state change.
        for count in 1..=45usize {
            while let Some(c) = tree.with_node(list, |n| n.first_child).flatten() {
                tree.remove(c);
            }
            for i in 0..count {
                let id_str = format!("{i}");
                let li = tree.new_node(mk_el("li", &[("data-id", &id_str)]));
                let chk =
                    tree.new_node(mk_el("input", &[("class", "toggle"), ("type", "checkbox")]));
                let lbl = tree.new_node(mk_el("label", &[]));
                let txt = tree.new_node(mk_text(&format!("todo {i}")));
                tree.append_child(lbl, txt);
                tree.append_child(li, chk);
                tree.append_child(li, lbl);
                tree.append_child(list, li);
            }
            tree.note_live_change_for(input_new);
        }

        let (s1, _, _, mode1) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            99,
            |_, _, _, _| {},
        );
        assert_eq!(
            mode1, 1,
            "ephemeral innerHTML churn must stay scoped incremental (mode 1)"
        );
        assert!(
            matches!(
                LAST_WITHIN_PATH.with(|c| c.get()),
                Some(WithinSyncPath::Incremental(_))
            ),
            "expected Incremental after ephemeral churn, got {:?}",
            LAST_WITHIN_PATH.with(|c| c.get())
        );
        assert_eq!(
            *s1,
            tree.rule_match_sets_within(&sels, &[iframe_root]),
            "parity mismatch after ephemeral innerHTML churn"
        );

        let mut cur = tree.with_node(list, |n| n.first_child).flatten();
        while let Some(li) = cur {
            let next = tree.with_node(li, |n| n.next_sibling).flatten();
            tree.set_attribute_noted(li, "class", "completed");
            if let Some(chk) = tree.with_node(li, |n| n.first_child).flatten() {
                tree.with_node_mut(chk, |n| {
                    if let NodeData::Element { live_checked, .. } = &mut n.data {
                        *live_checked = Some(true);
                    }
                });
                tree.note_live_change_for(chk);
            }
            cur = next;
        }
        let (s2, _, _, mode2) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            99,
            |_, _, _, _| {},
        );
        assert_eq!(
            mode2, 1,
            "completing all items must stay scoped incremental"
        );
        assert_eq!(
            *s2,
            tree.rule_match_sets_within(&sels, &[iframe_root]),
            "parity mismatch after completing all items"
        );
    }

    #[test]
    #[ignore = "profiling harness for Speedometer Complex-DOM and NewsSite-Nuxt"]
    fn profile_complex_dom_and_newssite_match() {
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

        let doc = parse_html(&html);
        // Reparent into a detached iframe root to mirror Speedometer iframe layout.
        let host = parse_html("<!DOCTYPE html><html><body></body></html>");
        let root = host.new_node(mk_el("html", &[]));
        host.set_subdoc_root(root, true);
        // Just profile directly on `doc` using its `<html>` element as `within_root` (detached or subdoc).
        let html_el = doc.query_selector("html").unwrap().unwrap();
        doc.detach(html_el);
        doc.set_subdoc_root(html_el, true);

        // Extract selectors roughly like a parsed stylesheet (including the 420 inline <style> tags).
        let mut raw_sels: Vec<String> = Vec::new();
        let extract_sels = |css: &str, out: &mut Vec<String>| {
            let mut rest = css;
            let mut cleaned = String::with_capacity(css.len());
            while let Some(s) = rest.find("/*") {
                cleaned.push_str(&rest[..s]);
                if let Some(e) = rest[s + 2..].find("*/") {
                    rest = &rest[s + 2 + e + 2..];
                } else {
                    rest = "";
                    break;
                }
            }
            cleaned.push_str(rest);
            let mut cur = String::new();
            let mut depth = 0i32;
            let mut in_at_block = false;
            for ch in cleaned.chars() {
                match ch {
                    '{' => {
                        let s = cur.trim();
                        if depth == 0 && s.starts_with('@') {
                            in_at_block = s.starts_with("@media") || s.starts_with("@supports");
                        } else if (depth == 0 || (depth == 1 && in_at_block))
                            && !s.is_empty()
                            && !s.starts_with('@')
                        {
                            out.push(s.to_string());
                        }
                        cur.clear();
                        depth += 1;
                    }
                    '}' => {
                        depth -= 1;
                        if depth <= 0 {
                            depth = 0;
                            in_at_block = false;
                        }
                        cur.clear();
                    }
                    ';' if depth == 0 || (depth == 1 && in_at_block) => {
                        cur.clear();
                    }
                    _ => cur.push(ch),
                }
            }
        };
        extract_sels(&css_app, &mut raw_sels);
        extract_sels(&css_big, &mut raw_sels);
        // Append the 420 inline <style> tags.
        let mut hrest = html.as_str();
        while let Some(s) = hrest.find("<style>") {
            let after = &hrest[s + 7..];
            if let Some(e) = after.find("</style>") {
                extract_sels(&after[..e], &mut raw_sels);
                hrest = &after[e + 8..];
            } else {
                break;
            }
        }
        let sel_refs: Vec<&str> = raw_sels.iter().map(String::as_str).collect();

        let t0 = Instant::now();
        let index = doc.compile_rule_index(&sel_refs);
        let t_compile = t0.elapsed();

        let mut probe_ids = Vec::new();
        let mut cached_nodes = FxHashSet::default();
        let t1 = Instant::now();
        {
            let inner = doc.borrow_inner();
            collect_within_probe_ids_inner(
                &inner,
                html_el,
                &mut probe_ids,
                Some(&mut cached_nodes),
            );
        }
        let t_collect = t1.elapsed();

        let elem_count = {
            let inner = doc.borrow_inner();
            probe_ids
                .iter()
                .filter(|id| {
                    inner
                        .nodes
                        .get(id.index())
                        .and_then(Option::as_ref)
                        .is_some_and(|n| n.is_element())
                })
                .count()
        };

        let mut hits = HashMap::new();
        let mut pseudo_hits = HashMap::new();
        let t2 = Instant::now();
        doc.probe_elements_into(
            &index,
            probe_ids.iter().copied(),
            &mut hits,
            &mut pseudo_hits,
        );
        let t_probe = t2.elapsed();

        let t3 = Instant::now();
        compact_hit_maps(&mut hits, &mut pseudo_hits);
        let t_compact = t3.elapsed();

        let total_hit_entries: usize = hits.values().map(Vec::len).sum();
        let total_pseudo_entries: usize =
            pseudo_hits.values().map(|p| p[0].len() + p[1].len()).sum();
        let dup_followers_total: usize = index.dup_followers.values().map(|v| v.len()).sum();

        // Count plan kinds across leaders
        let (mut n_never, mut n_single, mut n_multi, mut n_chain, mut n_gen, mut n_gen_bloom) =
            (0, 0, 0, 0, 0, 0);
        for (ri, rh) in index.rule_hashes.iter().enumerate() {
            if !index.dup_leader.is_empty() && index.dup_leader[ri] as usize != ri {
                continue;
            }
            match &rh.plain_plan {
                super::super::fast_match::FastListPlan::Never => n_never += 1,
                super::super::fast_match::FastListPlan::SingleSimple(..)
                | super::super::fast_match::FastListPlan::TagSet(..) => n_single += 1,
                super::super::fast_match::FastListPlan::MultiSimple(..) => n_multi += 1,
                super::super::fast_match::FastListPlan::SingleChain(..)
                | super::super::fast_match::FastListPlan::MultiChain(..) => n_chain += 1,
                super::super::fast_match::FastListPlan::General {
                    needs_servo_bloom, ..
                } => {
                    n_gen += 1;
                    if *needs_servo_bloom {
                        n_gen_bloom += 1;
                    }
                }
            }
        }
        eprintln!("=== COMPLEX-DOM MATCH PROFILE ===");
        eprintln!(
            "rules={} dup_followers={} nodes={} elems={} unkeyed={} unkeyed_gated={} by_tag={} by_class={} by_attr={} by_id={}",
            sel_refs.len(),
            dup_followers_total,
            probe_ids.len(),
            elem_count,
            index.buckets.unkeyed.len(),
            index.buckets.unkeyed_gated.len(),
            index.buckets.by_tag.len(),
            index.buckets.by_class.len(),
            index.buckets.by_attr.len(),
            index.buckets.by_id.len(),
        );
        eprintln!(
            "plans: never={} single={} multi={} chain={} general={} (needs_servo_bloom={})",
            n_never, n_single, n_multi, n_chain, n_gen, n_gen_bloom
        );
        eprintln!(
            "hits: matched_rules={} total_hit_entries={} pseudo_entries={}",
            hits.len(),
            total_hit_entries,
            total_pseudo_entries
        );
        eprintln!(
            "timings: compile={:?} collect={:?} probe={:?} compact={:?} TOTAL={:?}",
            t_compile,
            t_collect,
            t_probe,
            t_compact,
            t_compile + t_collect + t_probe + t_compact
        );

        // Top 10 rules by hit count
        let mut by_hits: Vec<(usize, usize)> = hits.iter().map(|(&ri, v)| (v.len(), ri)).collect();
        by_hits.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
        eprintln!(
            "Top 10 rules by hit count (total_hit_entries={}):",
            total_hit_entries
        );
        for &(cnt, ri) in by_hits.iter().take(10) {
            let leader = index.leader_of(ri);
            let fcnt = index.dup_followers_of(leader).len();
            eprintln!(
                "  ri={ri} (leader={leader}, dups={fcnt}) hits={cnt} sel={:?}",
                &sel_refs[ri][..sel_refs[ri].len().min(80)]
            );
        }

        // Top 10 bucket sizes
        let mut cls_sizes: Vec<(usize, &str)> = index
            .buckets
            .by_class
            .iter()
            .map(|(k, v)| (v.len(), k.as_str()))
            .collect();
        cls_sizes.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
        eprintln!(
            "Top 10 by_class bucket sizes: {:?}",
            &cls_sizes[..cls_sizes.len().min(10)]
        );
        let mut tag_sizes: Vec<(usize, &str)> = index
            .buckets
            .by_tag
            .iter()
            .map(|(k, v)| (v.len(), k.as_str()))
            .collect();
        tag_sizes.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
        eprintln!(
            "Top 10 by_tag bucket sizes: {:?}",
            &tag_sizes[..tag_sizes.len().min(10)]
        );
        eprintln!(
            "unkeyed rules: {:?}",
            index
                .buckets
                .unkeyed
                .iter()
                .map(|&r| sel_refs[r as usize])
                .collect::<Vec<_>>()
        );

        // Inspect top General-plan candidate invocations across all 6624 elements
        {
            let inner = doc.borrow_inner();
            let active_state = super::super::fast_match::active_tree_state(&doc);
            let mut gen_cands = 0usize;
            let mut gen_state_rej = 0usize;
            let mut gen_bloom_rej = 0usize;
            let mut gen_servo_calls = 0usize;
            let mut simple_cands = 0usize;
            let mut never_cands = 0usize;
            let mut total_cands = 0usize;
            let mut sort_count = 0usize;
            let mut fast_anc = super::super::invalidation::FastAncestorBloom::new();
            let mut cands = Vec::new();
            let mut rule_servo_counts: HashMap<usize, usize> = HashMap::default();
            for &id in &probe_ids {
                cands.clear();
                let Some(Some(n)) = inner.nodes.get(id.index()) else {
                    continue;
                };
                let crate::tree::NodeData::Element { name, .. } = &n.data else {
                    continue;
                };
                let need_sort = index.buckets.probe_element(
                    n,
                    name.local.as_str(),
                    false,
                    id == html_el,
                    &mut cands,
                );
                if need_sort {
                    sort_count += 1;
                    cands.sort_unstable();
                    cands.dedup();
                }
                total_cands += cands.len();
                let pe = n.parent.filter(|&p| {
                    inner
                        .nodes
                        .get(p.index())
                        .and_then(Option::as_ref)
                        .is_some_and(|pn| pn.is_element())
                });
                let fa = fast_anc.sync_to_parent_blooms(&inner, pe);
                for &ri in &cands {
                    let rh = &index.rule_hashes[ri];
                    match &rh.plain_plan {
                        super::super::fast_match::FastListPlan::Never => never_cands += 1,
                        super::super::fast_match::FastListPlan::SingleSimple(..)
                        | super::super::fast_match::FastListPlan::TagSet(..)
                        | super::super::fast_match::FastListPlan::MultiSimple(..)
                        | super::super::fast_match::FastListPlan::SingleChain(..)
                        | super::super::fast_match::FastListPlan::MultiChain(..) => {
                            simple_cands += 1
                        }
                        &super::super::fast_match::FastListPlan::General {
                            common_state_mask,
                            ..
                        } => {
                            gen_cands += 1;
                            if (common_state_mask & !active_state) != 0 {
                                gen_state_rej += 1;
                            } else if !fa.matches(
                                rh.plain_common_mask,
                                rh.plain_parent_mask,
                                rh.plain_gp_mask,
                            ) {
                                gen_bloom_rej += 1;
                            } else {
                                gen_servo_calls += 1;
                                *rule_servo_counts.entry(ri).or_default() += 1;
                            }
                        }
                    }
                }
            }
            eprintln!(
                "cand breakdown: total={total_cands} sorts={sort_count} never={never_cands} simple={simple_cands} gen={gen_cands} (state_rej={gen_state_rej} bloom_rej={gen_bloom_rej} servo_calls={gen_servo_calls})"
            );
            let mut top_servo: Vec<(usize, usize)> =
                rule_servo_counts.into_iter().map(|(r, c)| (c, r)).collect();
            top_servo.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
            eprintln!("Top 20 rules reaching Servo matches_selector:");
            for &(cnt, ri) in top_servo.iter().take(20) {
                eprintln!("  {cnt}x ri={ri} sel={:?}", sel_refs[ri]);
            }
        }

        // === NewsSite-Nuxt incremental match breakdown ===
        let nuxt_css_path = spd.join("resources/newssite/news-nuxt/dist/_nuxt/entry.4163a698.css");
        if nuxt_css_path.exists() {
            let nuxt_css = std::fs::read_to_string(&nuxt_css_path).unwrap();
            let mut n_raw_sels = Vec::new();
            extract_sels(&nuxt_css, &mut n_raw_sels);
            let n_sel_refs: Vec<&str> = n_raw_sels.iter().map(String::as_str).collect();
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

            let _ = ntree.rule_match_sets_within_incremental_patched(
                &n_sel_refs,
                nroot,
                0x9999,
                |_, _, _, _| {},
            );

            // Benchmark 150x live_checked toggles (exact NewsSite-Nuxt benchmark loop)
            let mut checked = false;
            let t_150 = Instant::now();
            for _ in 0..150 {
                checked = !checked;
                ntree.with_node_mut(toggle, |n| {
                    if let crate::tree::NodeData::Element { live_checked, .. } = &mut n.data {
                        *live_checked = Some(checked);
                    }
                });
                ntree.note_live_change_for(toggle);
                let _ = ntree.rule_match_sets_within_incremental_patched(
                    &n_sel_refs,
                    nroot,
                    0x9999,
                    |_, _, _, _| {},
                );
            }
            let d_150 = t_150.elapsed();
            // Verify 100% bit-for-bit parity after 150 toggles
            let final_sets = ntree.rule_match_sets_within_incremental(&n_sel_refs, nroot, 0x9999);
            assert_eq!(
                *final_sets,
                ntree.rule_match_sets_within(&n_sel_refs, &[nroot])
            );
            eprintln!(
                "=== NEWSSITE-NUXT 150x MATCH: total={:?} ({:?}/step) ===",
                d_150,
                d_150 / 150
            );

            // Inspect affected & wide rules on 1 note_live_change_for(toggle)
            ntree.note_live_change_for(toggle);
            let nidx = ntree.compile_rule_index(&n_sel_refs);
            let fake_dirty = MatchDirty {
                live: true,
                state: true,
                ..Default::default()
            };
            let (aff, _, _, _) = collect_affected_rules(&nidx, &fake_dirty);
            eprintln!(
                "=== NEWSSITE-NUXT LIVE+STATE AFFECTED RULES ({}) ===",
                aff.len()
            );
            for &r in &aff {
                let f = nidx.rules[r].dep_flags;
                let plan_state = match nidx.rule_hashes[r].plain_plan {
                    super::super::fast_match::FastListPlan::General {
                        common_state_mask, ..
                    } => common_state_mask,
                    _ => 0,
                };
                eprintln!(
                    "  ri={r} state={} wild={} zu={} plan_state_mask={} sel={:?}",
                    f.state(),
                    f.wild(),
                    f.zone_unsafe(),
                    plan_state,
                    &n_sel_refs[r][..n_sel_refs[r].len().min(100)]
                );
            }
        }
    }

    #[test]
    fn fast_chain_unkeyed_gated_and_within_wide_cache_parity() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        tree.set_attribute_noted(iframe_root, "dir", "ltr");
        // Nested tree exercising child+descendant backtracking (`div.a > span.b a.c`),
        // direct-parent & grandparent Bloom rejection, `:not(:root)`, `unkeyed_gated`,
        // and `WithinWideCache` across live/state/attr/structure transitions.
        let grp = tree.new_node(mk_el("div", &[("class", "filter-group")]));
        let d1 = tree.new_node(mk_el("div", &[("class", "a")]));
        let d2 = tree.new_node(mk_el("div", &[]));
        let sp_outer = tree.new_node(mk_el("span", &[("class", "b")]));
        let mid = tree.new_node(mk_el("section", &[]));
        let sp_inner = tree.new_node(mk_el("span", &[("class", "b")]));
        let link = tree.new_node(mk_el("a", &[("class", "c icon")]));
        let chk1 = tree.new_node(mk_el(
            "input",
            &[("id", "tog1"), ("type", "checkbox"), ("class", "tog")],
        ));
        let panel1 = tree.new_node(mk_el("div", &[("class", "panel")]));
        let btn1 = tree.new_node(mk_el("button", &[("class", "btn")]));
        let btn2 = tree.new_node(mk_el("button", &[("class", "btn")]));

        tree.append_child(iframe_body, grp);
        tree.append_child(grp, d2);
        tree.append_child(d2, d1);
        tree.append_child(d1, sp_outer);
        tree.append_child(sp_outer, mid);
        tree.append_child(mid, sp_inner);
        tree.append_child(sp_inner, link);
        tree.append_child(d1, chk1);
        tree.append_child(d1, panel1);
        tree.append_child(iframe_body, btn1);
        tree.append_child(iframe_body, btn2);
        for _ in 0..80 {
            let pad = tree.new_node(mk_el("p", &[("class", "pad")]));
            tree.append_child(iframe_body, pad);
        }

        let sels = [
            // FastChainRule (child + descendant + backtracking + MultiChain + :not(:root))
            "[dir=ltr] div.a > span.b a.c",
            "div.a > span.b a.c",
            ".icon:not(:root)",
            "html:not(:root)",
            ".icon, .a .c, .b > .c",
            // Unkeyed gated (`>` chain + `:focus`)
            ".filter-group > div > div > :last-child",
            ".filter-group > div > *",
            ".filter-group :focus",
            // Dead unboxed pseudo rule (must be dropped from buckets)
            "input::placeholder",
            // Wide state/live rules exercising WithinWideCache & active-state pruning
            ".btn:hover",
            ".btn:focus",
            "#tog1:checked ~ .panel",
            ".tog:checked ~ .panel",
            ".pad",
        ];

        // Cold build parity.
        let s0 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 77);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[iframe_root]));
        // `div.a > span.b a.c` must match `link` via higher `d1 > sp_outer` (backtracking past `mid > sp_inner`!).
        assert!(
            s0.hits
                .get(&1)
                .is_some_and(|v| v.iter().any(|&(i, _)| i == link.index())),
            "backtracking chain `div.a > span.b a.c` must match `link`"
        );
        // `html:not(:root)` must NOT match `iframe_root` (`is_root == true`).
        assert!(
            !s0.hits.contains_key(&3),
            "html:not(:root) must not match subdoc_root"
        );
        // `.icon:not(:root)` MUST match `link`.
        assert!(
            s0.hits
                .get(&2)
                .is_some_and(|v| v.iter().any(|&(i, _)| i == link.index()))
        );

        // Repeated live_checked toggles populate & hit WithinWideCache with exact parity.
        for toggle_val in [true, false, true, false] {
            tree.with_node_mut(chk1, |n| {
                if let NodeData::Element { live_checked, .. } = &mut n.data {
                    *live_checked = Some(toggle_val);
                }
            });
            tree.note_live_change_for(chk1);
            let got = tree.rule_match_sets_within_incremental(&sels, iframe_root, 77);
            assert_eq!(
                *got,
                tree.rule_match_sets_within(&sels, &[iframe_root]),
                "live_checked={toggle_val} parity mismatch"
            );
            assert_eq!(got.hits.contains_key(&11), toggle_val);
            assert_eq!(got.hits.contains_key(&12), toggle_val);
        }

        // Focus moves from None -> btn1 -> btn2 -> None (active_state stays FOCUS between btn1 and btn2!).
        for foc in [Some(btn1), Some(btn2), Some(link), None] {
            tree.set_focused_node(foc);
            let got = tree.rule_match_sets_within_incremental(&sels, iframe_root, 77);
            assert_eq!(
                *got,
                tree.rule_match_sets_within(&sels, &[iframe_root]),
                "focus={foc:?} parity mismatch"
            );
        }

        // Hover on btn1 then clear.
        tree.set_hovered_node(Some(btn1));
        let h1 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 77);
        assert_eq!(*h1, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(h1.hits.contains_key(&9));
        tree.set_hovered_node(None);
        let h2 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 77);
        assert_eq!(*h2, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!h2.hits.contains_key(&9));

        // Adding a new `.panel` sibling invalidates WithinWideCache cleanly!
        let panel2 = tree.new_node(mk_el("div", &[("class", "panel")]));
        tree.append_child(d1, panel2);
        tree.with_node_mut(chk1, |n| {
            if let NodeData::Element { live_checked, .. } = &mut n.data {
                *live_checked = Some(true);
            }
        });
        tree.note_live_change_for(chk1);
        let after_add = tree.rule_match_sets_within_incremental(&sels, iframe_root, 77);
        assert_eq!(
            *after_add,
            tree.rule_match_sets_within(&sels, &[iframe_root])
        );
        assert_eq!(after_add.hits.get(&11).map(Vec::len), Some(2));
    }

    #[test]
    fn scoped_state_transitions_preserve_outside_skip_and_full_parity() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        let host_btn = tree.new_node(mk_el("button", &[("id", "host-btn")]));
        tree.append_child(tree.document(), host_btn);

        let form = tree.new_node(mk_el("form", &[("class", "frm")]));
        let grp = tree.new_node(mk_el("div", &[("class", "grp")]));
        let inp1 = tree.new_node(mk_el("input", &[("type", "checkbox"), ("class", "toggle")]));
        let lbl1 = tree.new_node(mk_el("label", &[("class", "lbl")]));
        let sub1 = tree.new_node(mk_el("span", &[("class", "sub")]));
        let dlg = tree.new_node(mk_el("dialog", &[("class", "dlg")]));
        let dlg_btn = tree.new_node(mk_el("button", &[("class", "dbtn")]));
        tree.append_child(iframe_body, form);
        tree.append_child(form, grp);
        tree.append_child(grp, inp1);
        tree.append_child(grp, lbl1);
        tree.append_child(lbl1, sub1);
        tree.append_child(form, dlg);
        tree.append_child(dlg, dlg_btn);

        // Add unrelated noise elements so wide-gate/budget thresholds behave realistically.
        for i in 0..80 {
            let d = tree.new_node(mk_el(
                "div",
                &[("class", "item"), ("data-i", &i.to_string())],
            ));
            tree.append_child(iframe_body, d);
        }

        let sels = [
            "input:focus",
            "input:focus-visible",
            ".frm:focus-within",
            ".toggle:focus + .lbl",
            ".toggle:focus + .lbl .sub",
            ".grp:focus-within + .dlg",
            ".grp:hover .sub",
            ".dbtn:active",
            "button:not(:focus)",
            ".toggle:checked + .lbl",
            "button:disabled",
            ".frm .lbl, .dbtn:focus",
        ];

        // Cold build.
        let s0 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 123);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // Focusing a main-doc button strictly outside detached iframe hits ZeroDirtyHit!
        tree.set_focus_visible(Some(host_btn), true, Some(true));
        let s_out = tree.rule_match_sets_within_incremental(&sels, iframe_root, 123);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ZeroDirtyHit)
        );
        assert_eq!(*s_out, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // Focusing a button inside a SECOND detached iframe stamps within_match_dirty
        // with scoped `state_nodes` outside `iframe_root` -> hits OutsideSkipHit!
        let other_iframe = tree.new_node(mk_el("html", &[]));
        let other_btn = tree.new_node(mk_el("button", &[("id", "other-btn")]));
        tree.append_child(other_iframe, other_btn);
        tree.set_focus_visible(Some(other_btn), true, Some(true));
        let s_other = tree.rule_match_sets_within_incremental(&sels, iframe_root, 123);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::OutsideSkipHit)
        );
        assert_eq!(*s_other, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // Focusing `inp1` inside iframe updates :focus, :focus-visible, :focus-within,
        // sibling `+ .lbl`, sibling-descendant `+ .lbl .sub` with zero rebuild.
        tree.set_focus_visible(Some(inp1), true, Some(true));
        let s1 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 123);
        assert!(matches!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::Incremental(_))
        ));
        assert_eq!(*s1, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(s1.hits.contains_key(&0));
        assert!(s1.hits.contains_key(&1));
        assert!(s1.hits.contains_key(&2));
        assert!(s1.hits.contains_key(&3));
        assert!(s1.hits.contains_key(&4));
        assert!(s1.hits.contains_key(&5));

        // Mixed live_checked + focus in same window (triggers unscoped dirty.state + dirty.live
        // -> anchored wide state path + live-control filter).
        tree.with_node_mut(inp1, |n| {
            if let NodeData::Element { live_checked, .. } = &mut n.data {
                *live_checked = Some(true);
            }
        });
        tree.note_live_change_for(inp1);
        tree.set_focus_visible(Some(dlg_btn), false, Some(false));
        let s2 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 123);
        assert_eq!(*s2, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(s2.hits.contains_key(&9));
        assert!(s2.hits.contains_key(&11));

        // Top-layer popover isolation of :focus-within on ancestor `.frm`.
        tree.set_popover_open(dlg, true);
        let s3 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 123);
        assert_eq!(*s3, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!s3.hits.contains_key(&2));
        tree.set_popover_open(dlg, false);
        let s4 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 123);
        assert_eq!(*s4, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(s4.hits.contains_key(&2));

        // Connected main-doc modal <dialog> isolation of :focus-within.
        let m_form = tree.new_node(mk_el("form", &[("class", "frm")]));
        let m_dlg = tree.new_node(mk_el("dialog", &[("class", "dlg")]));
        let m_btn = tree.new_node(mk_el("button", &[("class", "dbtn")]));
        tree.append_child(tree.document(), m_form);
        tree.append_child(m_form, m_dlg);
        tree.append_child(m_dlg, m_btn);
        tree.set_focus_visible(Some(m_btn), true, Some(true));
        let m0 = tree.rule_match_sets_incremental(&sels, 999);
        assert_eq!(*m0, tree.rule_match_sets(&sels));
        assert!(m0.hits.contains_key(&2));
        tree.set_modal_dialog(m_dlg, true);
        let m1 = tree.rule_match_sets_incremental(&sels, 999);
        assert_eq!(*m1, tree.rule_match_sets(&sels));
        assert!(!m1.hits.contains_key(&2));
        tree.set_modal_dialog(m_dlg, false);
        let m2 = tree.rule_match_sets_incremental(&sels, 999);
        assert_eq!(*m2, tree.rule_match_sets(&sels));
        assert!(m2.hits.contains_key(&2));

        // Hover + active_self_only transitions inside iframe.
        tree.set_focus_visible(Some(dlg_btn), false, Some(false));
        tree.set_hovered_node(Some(sub1));
        tree.set_active_node_mode(Some(dlg_btn), true);
        let s5 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 123);
        assert_eq!(*s5, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(s5.hits.contains_key(&6));
        assert!(s5.hits.contains_key(&7));
    }

    #[test]
    fn within_wide_cache_survives_text_attr_insert_remove_and_subset_queries() {
        let (tree, _main, iframe_root) = build_host_and_iframe();
        let ul = tree.new_node(mk_el("ul", &[("class", "list")]));
        tree.append_child(iframe_root, ul);
        let mut inputs = Vec::new();
        let mut items = Vec::new();
        for i in 0..8 {
            let li = tree.new_node(mk_el("li", &[("class", "row")]));
            let cb = tree.new_node(mk_el("input", &[("type", "checkbox"), ("class", "toggle")]));
            let lbl = tree.new_node(mk_el("label", &[("class", "lbl")]));
            let txt = tree.new_node(mk_text(&format!("todo {i}")));
            tree.append_child(lbl, txt);
            tree.append_child(li, cb);
            tree.append_child(li, lbl);
            tree.append_child(ul, li);
            inputs.push(cb);
            items.push((li, lbl, txt));
        }
        let sels = [
            "li.row",
            "li.completed .lbl",
            "input.toggle:checked + label",
            "ul.list:has(li.completed)",
            "li.row:has(input.toggle:checked)",
        ];

        // Cold build.
        let s0 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 777);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // Trigger both :checked (live) and :has (zone_unsafe) -> populates within_wide_cache.
        tree.with_node_mut(inputs[0], |n| {
            if let NodeData::Element { live_checked, .. } = &mut n.data {
                *live_checked = Some(true);
            }
        });
        tree.note_live_change_for(inputs[0]);
        let s1 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 777);
        assert_eq!(*s1, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(s1.hits.contains_key(&2));
        assert!(s1.hits.contains_key(&4));

        // Text edit + unrelated class toggle keeps within_wide_cache coherent and exact.
        tree.with_node_mut(items[1].2, |n| {
            if let NodeData::Text { contents } = &mut n.data {
                *contents = "updated text".to_string();
            }
        });
        tree.note_text_change(items[1].2);
        tree.set_attribute_noted(items[1].0, "class", "row completed");
        let s2 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 777);
        assert_eq!(*s2, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(s2.hits.contains_key(&3));

        // Insert a new checked row and remove an old row -> incremental wide-cache patch!
        let new_li = tree.new_node(mk_el("li", &[("class", "row")]));
        let new_cb = tree.new_node(mk_el("input", &[("type", "checkbox"), ("class", "toggle")]));
        let new_lbl = tree.new_node(mk_el("label", &[("class", "lbl")]));
        tree.with_node_mut(new_cb, |n| {
            if let NodeData::Element { live_checked, .. } = &mut n.data {
                *live_checked = Some(true);
            }
        });
        tree.append_child(new_li, new_cb);
        tree.append_child(new_li, new_lbl);
        tree.append_child(ul, new_li);
        tree.remove(items[0].0);
        tree.note_live_change_for(new_cb);
        let s3 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 777);
        assert_eq!(*s3, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert_eq!(s3.hits.get(&2).map(Vec::len), Some(1));
        assert_eq!(s3.hits.get(&4).map(Vec::len), Some(1));

        // Subject-touched attr change on a new element gaining `class="toggle"`.
        let late_cb = tree.new_node(mk_el("input", &[("type", "checkbox")]));
        let late_lbl = tree.new_node(mk_el("label", &[("class", "lbl")]));
        tree.with_node_mut(late_cb, |n| {
            if let NodeData::Element { live_checked, .. } = &mut n.data {
                *live_checked = Some(true);
            }
        });
        tree.append_child(items[2].0, late_cb);
        tree.append_child(items[2].0, late_lbl);
        let s4 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 777);
        assert_eq!(*s4, tree.rule_match_sets_within(&sels, &[iframe_root]));
        tree.set_attribute_noted(late_cb, "class", "toggle");
        tree.note_live_change_for(late_cb);
        let s5 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 777);
        assert_eq!(*s5, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert_eq!(s5.hits.get(&2).map(Vec::len), Some(2));
    }

    /// NewsSite-style `<main>` navigation swaps ~60% of the iframe DOM while
    /// keeping `<header>`, `<nav>`, sidebar, and `<footer>` intact. Pass 1 must
    /// stay on `WithinSyncPath::Incremental` and match cold sets identically.
    #[test]
    fn newssite_sixty_percent_main_swap_stays_incremental_and_exact() {
        let tree = DomTree::new();
        let iframe_root = tree.new_node(mk_el("html", &[]));
        let body = tree.new_node(mk_el("body", &[]));
        let header = tree.new_node(mk_el("header", &[("class", "hdr")]));
        let main = tree.new_node(mk_el("main", &[("class", "content")]));
        let footer = tree.new_node(mk_el("footer", &[("class", "ftr")]));
        tree.append_child(iframe_root, body);
        tree.append_child(body, header);
        tree.append_child(body, main);
        tree.append_child(body, footer);

        // ~40% chrome (header + footer): 80 items * 2 elements + 2 text = 320 nodes.
        for i in 0..40 {
            for host in [header, footer] {
                let nav = tree.new_node(mk_el("div", &[("class", "chrome-item")]));
                let a = tree.new_node(mk_el("a", &[("class", "nav-link")]));
                let t = tree.new_node(NodeData::Text {
                    contents: format!("nav {i}"),
                });
                tree.append_child(a, t);
                tree.append_child(nav, a);
                tree.append_child(host, nav);
            }
        }
        // ~60% `<main>`: 120 articles * 2 elements + 1 text = 360 nodes.
        let mut old_articles = Vec::new();
        for i in 0..120 {
            let art = tree.new_node(mk_el("article", &[("class", "card")]));
            let h = tree.new_node(mk_el("h2", &[("class", "headline")]));
            let t = tree.new_node(NodeData::Text {
                contents: format!("old {i}"),
            });
            tree.append_child(h, t);
            tree.append_child(art, h);
            tree.append_child(main, art);
            old_articles.push(art);
        }

        let sels = [
            ".hdr .nav-link",
            ".ftr .nav-link",
            ".chrome-item",
            "main.content .card",
            ".headline",
            ".fresh-card .headline",
        ];

        let s0 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 909);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // Swap out all 120 old articles and mount 120 fresh ones.
        for art in old_articles {
            tree.remove(art);
        }
        for i in 0..120 {
            let art = tree.new_node(mk_el("article", &[("class", "card fresh-card")]));
            let h = tree.new_node(mk_el("h2", &[("class", "headline")]));
            let t = tree.new_node(NodeData::Text {
                contents: format!("new {i}"),
            });
            tree.append_child(h, t);
            tree.append_child(art, h);
            tree.append_child(main, art);
        }

        let s1 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 909);
        assert!(
            matches!(
                LAST_WITHIN_PATH.with(|c| c.get()),
                Some(WithinSyncPath::Incremental(_))
            ),
            "60% <main> swap should stay incremental, got {:?}",
            LAST_WITHIN_PATH.with(|c| c.get())
        );
        assert_eq!(*s1, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert_eq!(s1.hits.get(&5).map(Vec::len), Some(120));
    }

    #[test]
    fn within_wide_cache_multi_slot_shadow_and_desc_touched_parity() {
        let tree = DomTree::new();
        let iframe_root = tree.new_node(mk_el("html", &[]));
        let body = tree.new_node(mk_el("body", &[]));
        let host = tree.new_node(mk_el("div", &[("class", "host")]));
        let list = tree.new_node(mk_el("ul", &[("class", "list")]));
        tree.append_child(iframe_root, body);
        tree.append_child(body, host);
        tree.append_child(body, list);

        let sr = tree
            .attach_shadow_root(host, crate::tree::ShadowRootMode::Open)
            .unwrap();
        let sdiv = tree.new_node(mk_el("div", &[("part", "badge"), ("class", "inner")]));
        tree.append_child(sr, sdiv);

        let mut items = Vec::new();
        for _ in 0..40 {
            let li = tree.new_node(mk_el("li", &[("class", "row")]));
            let cb = tree.new_node(mk_el("input", &[("type", "checkbox")]));
            let sp = tree.new_node(mk_el("span", &[("class", "lbl")]));
            tree.append_child(li, cb);
            tree.append_child(li, sp);
            tree.append_child(list, li);
            items.push((li, cb, sp));
        }

        let sels = [
            "input:checked",
            ".done .row:has(.lbl)",
            ".list:has(li.marked) .lbl",
            ".row:has(input:checked)",
            ".host::part(badge)",
        ];

        let s0 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 777);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // 1. Trigger wide `:has(input:checked)` + `desc_touched` on `.done` ancestor.
        tree.set_attribute_noted(list, "class", "list done");
        tree.with_node_mut(items[0].1, |n| {
            if let NodeData::Element { live_checked, .. } = &mut n.data {
                *live_checked = Some(true);
            }
        });
        tree.note_live_change_for(items[0].1);
        let s1 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 777);
        assert_eq!(*s1, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // 2. Toggle `.marked` on a single row (different active wide subset -> populates 2nd slot).
        tree.set_attribute_noted(items[5].0, "class", "row marked");
        let s2 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 777);
        assert_eq!(*s2, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // 3. Remove `.done` (desc_touched again, subtree-scoped maintenance must drop stale cands).
        tree.set_attribute_noted(list, "class", "list");
        let s3 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 777);
        assert_eq!(*s3, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // 4. Mutate shadow DOM `part` attribute -> shadow-crossing rule must stay exact.
        tree.set_attribute_noted(sdiv, "part", "other");
        let s4 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 777);
        assert_eq!(*s4, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!s4.hits.contains_key(&4));
    }

    #[test]
    fn state_nodes_cap_100_checkboxes_stays_scoped() {
        let tree = DomTree::new();
        let iframe_root = tree.new_node(mk_el("html", &[]));
        let body = tree.new_node(mk_el("body", &[]));
        tree.append_child(iframe_root, body);
        let mut cbs = Vec::new();
        for _ in 0..100 {
            let cb = tree.new_node(mk_el("input", &[("type", "checkbox")]));
            tree.append_child(body, cb);
            cbs.push(cb);
        }
        let sels = [
            "input:checked",
            "input:hover",
            "input:focus",
            "input:active",
        ];
        let s0 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 888);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[iframe_root]));

        for &cb in &cbs {
            tree.with_node_mut(cb, |n| {
                if let NodeData::Element { live_checked, .. } = &mut n.data {
                    *live_checked = Some(true);
                }
            });
            tree.note_live_change_for(cb);
        }
        let s1 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 888);
        assert_eq!(*s1, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert_eq!(s1.hits.get(&0).map(Vec::len), Some(100));
    }

    #[test]
    fn wave25_s2b_complex_dom_incremental_routing_lang_focus_and_unrelated_subdoc_gc() {
        let tree = DomTree::new();
        // Prior iteration's detached iframe `subdoc_root` (exists before the
        // current iteration's `within_match_cache` is built, later freed by GC).
        let old_iframe = tree.new_node(mk_el("html", &[]));
        tree.set_subdoc_root(old_iframe, true);
        let old_body = tree.new_node(mk_el("body", &[]));
        tree.append_child(old_iframe, old_body);

        // Build an active detached iframe subdocument resembling Complex-DOM:
        // outer Spectrum shell + `.todo-area` with focused `.new-todo`.
        let iframe_root = tree.new_node(mk_el("html", &[("lang", "en"), ("dir", "ltr")]));
        tree.set_subdoc_root(iframe_root, true);
        let body = tree.new_node(mk_el("body", &[]));
        tree.append_child(iframe_root, body);

        let shell = tree.new_node(mk_el("div", &[("class", "notifications-group spectrum")]));
        tree.append_child(body, shell);
        for i in 0..80 {
            let h = tree.new_node(mk_el(
                "h3",
                &[("class", "spectrum-Heading"), ("data-idx", &i.to_string())],
            ));
            tree.append_child(shell, h);
        }

        let todo_area = tree.new_node(mk_el("section", &[("class", "todo-area")]));
        let new_todo = tree.new_node(mk_el(
            "input",
            &[
                ("class", "new-todo spectrum-Textfield-input"),
                ("type", "text"),
            ],
        ));
        let show_prio = tree.new_node(mk_el("div", &[("class", "show-priority")]));
        let todo_list = tree.new_node(mk_el("ul", &[("class", "todo-list")]));
        tree.append_child(body, todo_area);
        tree.append_child(todo_area, new_todo);
        tree.append_child(todo_area, show_prio);
        tree.append_child(show_prio, todo_list);
        tree.set_focused_node(Some(new_todo));

        let sels = [
            // Dead unboxed pseudo-elements MUST NOT poison `wild_rules` or `zone_unsafe_rules`!
            ".new-todo::placeholder",
            "button::-moz-focus-inner",
            "input::-webkit-search-cancel-button",
            // Spectrum `:lang(...)` multi-branch + `:read-only` + `:disabled`
            ".spectrum-Heading:lang(ja), .spectrum-Heading:lang(ko), .spectrum-Heading:lang(zh)",
            ".spectrum:lang(ar), .spectrum:lang(he)",
            ".spectrum-Textfield-input:read-only",
            ".spectrum-Textfield-input:read-write",
            "button:disabled",
            // Focus / hover / active rules (all promoted into FastListPlan)
            ".todo-area :focus, .todo-area .toggle:focus + label",
            ".todo-area .show-priority li.completed > div > :focus, .todo-area .show-priority li.completed > div > .toggle:focus + label",
            ".notifications-group h3:hover",
            ".notifications-group h3:active",
            ".notifications-group h3:last-child",
            // Todo item rules
            ".todo-area .todo-list li",
            ".todo-area .todo-list li.completed label",
            ".todo-area .show-priority li[data-priority=\"3\"]:not(.completed)",
            ".todo-area .todo-list li .toggle:checked + label",
            ".todo-area .todo-list li:last-child",
        ];

        // Verify 0 rules drop into FastListPlan::General and dead `::placeholder`
        // rules leave `has_zone_unsafe_wild == false` and `wild_rules` empty.
        let compiled = tree.compile_rule_index(&sels);
        assert!(compiled.deps.wild_rules.is_empty());
        assert!(!compiled.deps.has_zone_unsafe_wild);
        for (ri, rh) in compiled.rule_hashes.iter().enumerate() {
            assert!(
                !matches!(
                    rh.plain_plan,
                    crate::selector::match_index::fast_match::FastListPlan::General { .. }
                ),
                "rule {ri} ({}) fell back to General",
                sels[ri]
            );
        }

        // Cold build.
        let (s0, _, rev0, mode0) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            2501,
            |_, _, _, _| {},
        );
        assert_eq!(mode0, 2);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert_eq!(tree.within_match_cache_rev(iframe_root), Some(rev0));

        // Freeing an UNRELATED detached `subdoc_root` (previous Speedometer
        // iteration's GC'd iframe) MUST NOT set `within_match_dirty.full`!
        assert!(tree.free_detached_subtrees_bulk(&[old_iframe]));
        let (s_gc, _, rev_gc, mode_gc) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            2501,
            |_, _, _, _| {},
        );
        assert_eq!(
            mode_gc, 0,
            "freeing unrelated subdoc_root must not invalidate active within_match_cache"
        );
        assert_eq!(rev_gc, rev0);
        assert_eq!(*s_gc, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // Adding 15 todo items incrementally (60 elems < pass1 budget on ~90-node shell):
        // must stay mode == 1 & exact parity.
        let mut items = Vec::new();
        for i in 0..15 {
            let li = tree.new_node(mk_el(
                "li",
                &[("data-priority", if i % 2 == 0 { "3" } else { "4" })],
            ));
            let div = tree.new_node(mk_el("div", &[("class", "view")]));
            let cb = tree.new_node(mk_el("input", &[("class", "toggle"), ("type", "checkbox")]));
            let lbl = tree.new_node(mk_el("label", &[]));
            tree.append_child(div, cb);
            tree.append_child(div, lbl);
            tree.append_child(li, div);
            tree.append_child(todo_list, li);
            items.push((li, cb, lbl));
        }
        let (s_add, prev_add, rev_add, mode_add) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            2501,
            |_, _, _, _| {},
        );
        assert_eq!(mode_add, 1);
        assert_eq!(prev_add, rev0);
        assert_ne!(rev_add, rev0);
        assert_eq!(*s_add, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // Completing all 30 items (`class="completed"` + `live_checked=true`):
        // must stay mode == 1, fire ONLY rules depending on `.completed` / `:checked`
        // (NOT `:lang`, `:disabled`, `:read-only`, or dead `::placeholder`!), and match cold!
        for &(li, cb, _) in &items {
            tree.set_attribute_noted(li, "class", "completed");
            tree.with_node_mut(cb, |n| n.set_live_checked(true));
            tree.note_live_change_for(cb);
        }
        let (s_comp, prev_comp, _, mode_comp) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            2501,
            |_, _, _, _| {},
        );
        assert_eq!(mode_comp, 1);
        assert_eq!(prev_comp, rev_add);
        assert_eq!(*s_comp, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert_eq!(s_comp.hits.get(&14).map(Vec::len), Some(15));
        assert_eq!(s_comp.hits.get(&16).map(Vec::len), Some(15));

        // Flip `lang="ja"` on `iframe_root` -> `:lang(ja)` rule must flip incrementally!
        tree.set_attribute_noted(iframe_root, "lang", "ja");
        let (s_lang, _, _, mode_lang) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            2501,
            |_, _, _, _| {},
        );
        assert_eq!(mode_lang, 1);
        assert_eq!(s_lang.hits.get(&3).map(Vec::len), Some(80));
        assert_eq!(*s_lang, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // Deleting all 30 items incrementally: must stay mode == 1 and match cold!
        for &(li, _, _) in &items {
            tree.remove(li);
        }
        let (s_del, _, _, mode_del) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            2501,
            |_, _, _, _| {},
        );
        assert_eq!(mode_del, 1);
        assert_eq!(*s_del, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!s_del.hits.contains_key(&13));
    }
}
