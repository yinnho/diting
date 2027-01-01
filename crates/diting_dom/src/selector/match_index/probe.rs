//! Rule-bucket compilation and element probing for [`super::RuleMatchSets`].
//!
//! Split out of `match_index.rs` to stay well under the layering audit's
//! 1,500-line god-file cap (ARCHITECTURE.md §6 P2) while keeping index
//! assembly, temporary sub-bucket overlays, and element probing together.

use std::collections::HashMap;

use rustc_hash::{FxHashMap, FxHashSet};

use diting_html5ever::ns;
use diting_selectors::context::QuirksMode;
use diting_selectors::parser::SelectorList;

use super::super::DitingSelector;
use super::super::dirty::MatchDirty;
use super::super::rule_compile::{CompiledRule, compile_rule, selector_has_part};
use super::super::rule_deps::{RuleDepTables, RuleDepTablesBuilder};
pub(in crate::selector) use super::fast_match::RuleBuckets;
use super::fast_match::{
    FastEvalOutcome, FastListPlan, PrecomputedBucketKey, STATE_SUBJ_FOCUS, WithinWideCache,
    active_tree_state_inner, bucket_compiled_rule_recording, insert_precomputed_rule_keys,
    rule_gate_masks,
};
use super::invalidation::{AncBlooms, Bloom128, InvalidationTable, PseudoListPlans};
pub(in crate::selector) use super::invalidation::{RuleAncestorHashes, SelectorBloomFilter};
use crate::tree::{DomTree, DomTreeInner, NodeData, NodeId};

#[path = "probe_scratch.rs"]
mod probe_scratch;
#[path = "probe/shadow_batch.rs"]
mod shadow_batch;
#[path = "sibling_share.rs"]
mod sibling_share;

pub(in crate::selector) use probe_scratch::matched_selector_specificity;
use probe_scratch::{
    ScratchGuard, eval_fallback_general, insert_hit_vec, insert_pseudo_vec,
    parent_in_shadow_tree_cached, record_dense_hit, record_dense_pseudo_hit, rule_bloom_rejected,
    wide_cache_attr_touched,
};
pub(super) use probe_scratch::{compact_hit_maps, remap_carried_sets};
use sibling_share::{
    HAZ_DYNAMIC_NODE, HAZ_POS_SIBLING, LivePointers, PendingShare, PreMatchShareOutcome,
    analyze_rule_hazards,
};

fn rule_has_part(r: &CompiledRule) -> bool {
    r.plain
        .as_ref()
        .is_some_and(|l| l.slice().iter().any(selector_has_part))
        || r.routing.as_ref().is_some_and(|rt| {
            rt.before
                .as_ref()
                .is_some_and(|l| l.slice().iter().any(selector_has_part))
                || rt
                    .after
                    .as_ref()
                    .is_some_and(|l| l.slice().iter().any(selector_has_part))
        })
}

/// How a probed leader rule index expands to duplicate rule indices that share
/// the exact same selector string.
#[derive(Clone, Copy)]
enum DupExpansion<'a> {
    None,
    /// Full `RuleIndex`: leader `ri` emits itself PLUS `map[ri]` (if present).
    LeadersPlusFollowers(&'a FxHashMap<usize, Box<[usize]>>),
    /// `SubBuckets`: representative `rep` emits ONLY `map[rep]` if present, else `rep`.
    SubTargets(&'a FxHashMap<usize, Box<[usize]>>),
}

/// Borrowed view over a full [`RuleIndex`] or a temporary [`SubBuckets`]
/// overlay referencing the parent index's compiled rules and ancestor hashes
/// (zero `CompiledRule` clones and zero `AncestorHashes` recomputation).
pub(super) struct ProbeIndex<'a> {
    rules: &'a [CompiledRule],
    rule_hashes: &'a [RuleAncestorHashes],
    rule_hazards: &'a [u8],
    any_rule_reads_style_attr: bool,
    buckets: &'a RuleBuckets,
    quirks: bool,
    has_part_rules: bool,
    dup_expansion: DupExpansion<'a>,
}

impl RuleIndex {
    #[inline]
    pub(in crate::selector) fn leader_of(&self, ri: usize) -> usize {
        self.dup_leader.get(ri).map_or(ri, |&l| l as usize)
    }

    #[inline]
    pub(in crate::selector) fn dup_followers_of(&self, ri: usize) -> &[usize] {
        self.dup_followers.get(&ri).map_or(&[][..], |b| b.as_ref())
    }

    pub(super) fn as_probe(&self) -> ProbeIndex<'_> {
        let dup_expansion = if self.dup_followers.is_empty() {
            DupExpansion::None
        } else {
            DupExpansion::LeadersPlusFollowers(&self.dup_followers)
        };
        ProbeIndex {
            rules: &self.rules,
            rule_hashes: &self.rule_hashes,
            rule_hazards: &self.rule_hazards,
            any_rule_reads_style_attr: self.any_rule_reads_style_attr,
            buckets: &self.buckets,
            quirks: self.quirks,
            has_part_rules: self.has_part_rules,
            dup_expansion,
        }
    }

    /// True iff every element of strictly-ascending `needle` appears in
    /// strictly-ascending `haystack`.
    #[inline]
    pub(super) fn is_sorted_subset(needle: &[usize], haystack: &[usize]) -> bool {
        if needle.len() > haystack.len() {
            return false;
        }
        let mut hi = 0usize;
        for &r in needle {
            while hi < haystack.len() && haystack[hi] < r {
                hi += 1;
            }
            if hi >= haystack.len() || haystack[hi] != r {
                return false;
            }
            hi += 1;
        }
        true
    }

    /// Keep cached `wide_caches` coherent across incremental mutations in
    /// O(dirty) instead of wiping and re-scanning the entire iframe on every
    /// text edit, unrelated attribute write, descendant-scoped attribute write,
    /// or bounded DOM insertion/removal.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn maintain_within_wide_caches(
        &self,
        wide_caches: &mut Vec<WithinWideCache>,
        tree: &DomTree,
        dirty: &MatchDirty,
        root: NodeId,
        root_is_detached: bool,
        budget: usize,
        purge_seen: &FxHashSet<usize>,
        attached: &[NodeId],
        is_attached_in_root: impl Fn(&DomTreeInner, NodeId) -> bool,
    ) {
        if wide_caches.is_empty() {
            return;
        }
        let attr_keys_present =
            !dirty.classes.is_empty() || !dirty.ids.is_empty() || !dirty.attrs.is_empty();
        if !root_is_detached
            || dirty.elem_zone_full
            || dirty.parent_zone_full
            || (attr_keys_present && dirty.elem_zones.is_empty())
        {
            wide_caches.clear();
            return;
        }
        let has_shadows = tree.subtree_has_shadow_roots(root);
        let max_reprobe = budget.saturating_mul(3);
        let attached_set: Option<FxHashSet<NodeId>> =
            (attached.len() > 8).then(|| attached.iter().copied().collect());
        // Lazily computed subtree of `dirty.elem_zones` (shared across entries needing `desc_touched`).
        let mut desc_zone_cache: Option<Option<(FxHashSet<NodeId>, Vec<NodeId>)>> = None;

        let mut i = 0usize;
        while i < wide_caches.len() {
            let drop_entry = {
                let wc_ref = &wide_caches[i];
                wc_ref.root != root || (has_shadows && wc_ref.has_shadow_crossing)
            };
            if drop_entry {
                wide_caches.remove(i);
                continue;
            }
            let (subj_touched, desc_touched) = if attr_keys_present {
                wide_cache_attr_touched(&self.deps, &wide_caches[i].rules, dirty)
            } else {
                (false, false)
            };
            if purge_seen.is_empty() && attached.is_empty() && !subj_touched && !desc_touched {
                i += 1;
                continue;
            }
            let mut to_reprobe: Vec<NodeId> = Vec::new();
            let mut desc_drop_set: Option<&FxHashSet<NodeId>> = None;
            if desc_touched {
                let cached_desc = desc_zone_cache.get_or_insert_with(|| {
                    let inner = tree.borrow_inner();
                    let mut seen: FxHashSet<NodeId> = FxHashSet::default();
                    let mut elems: Vec<NodeId> = Vec::new();
                    for &nid in &dirty.elem_zones {
                        if !is_attached_in_root(&inner, nid) {
                            continue;
                        }
                        if !super::within::collect_element_subtree_inclusive_inner(
                            &inner,
                            nid,
                            max_reprobe,
                            &mut seen,
                            &mut elems,
                        ) {
                            return None;
                        }
                    }
                    Some((seen, elems))
                });
                let Some((seen, elems)) = cached_desc.as_ref() else {
                    wide_caches.remove(i);
                    continue;
                };
                desc_drop_set = Some(seen);
                to_reprobe.reserve(attached.len() + elems.len());
                to_reprobe.extend_from_slice(attached);
                for &nid in elems {
                    let already = match &attached_set {
                        Some(set) => set.contains(&nid),
                        None => attached.contains(&nid),
                    };
                    if !already {
                        to_reprobe.push(nid);
                    }
                }
            } else {
                to_reprobe.reserve(attached.len() + dirty.elem_zones.len());
                to_reprobe.extend_from_slice(attached);
                if subj_touched {
                    let inner = tree.borrow_inner();
                    for &nid in &dirty.elem_zones {
                        if is_attached_in_root(&inner, nid)
                            && match &attached_set {
                                Some(set) => !set.contains(&nid),
                                None => !to_reprobe.contains(&nid),
                            }
                        {
                            to_reprobe.push(nid);
                        }
                    }
                }
            }
            if to_reprobe.len() > max_reprobe {
                wide_caches.remove(i);
                continue;
            }
            let wc = &mut wide_caches[i];
            let mut cands: Vec<NodeId> = wc
                .candidate_elems
                .iter()
                .copied()
                .filter(|nid| {
                    !purge_seen.contains(&nid.index())
                        && !desc_drop_set.is_some_and(|s| s.contains(nid))
                        && !(subj_touched && dirty.elem_zones.contains(nid))
                })
                .collect();
            if !to_reprobe.is_empty() {
                let mut dummy_hits = HashMap::new();
                let mut dummy_pseudo = HashMap::new();
                tree.probe_elements_into_view_recording(
                    &wc.sub.as_probe(self),
                    to_reprobe,
                    false,
                    None,
                    &mut dummy_hits,
                    &mut dummy_pseudo,
                    Some(&mut cands),
                );
            }
            cands.sort_unstable_by_key(|n| n.index());
            cands.dedup();
            wc.candidate_elems = cands.into_boxed_slice();
            i += 1;
        }
    }
}

pub(super) struct SubBuckets {
    buckets: RuleBuckets,
    pub(super) has_part_rules: bool,
    sub_targets: FxHashMap<usize, Box<[usize]>>,
}

impl SubBuckets {
    /// Build temporary rightmost-compound buckets over a strictly ascending,
    /// deduplicated slice of rule indices into `parent.rules`. Coalesces rules
    /// that share a canonical duplicate leader in `parent`.
    pub(super) fn build(parent: &RuleIndex, subset: &[usize]) -> Self {
        let mut buckets = RuleBuckets::default();
        let mut sub_targets: FxHashMap<usize, Box<[usize]>> = FxHashMap::default();
        if parent.dup_followers.is_empty() {
            for &ri in subset {
                let ri_u32 = u32::try_from(ri).expect("CSS rule index exceeds u32::MAX");
                let (ks, kl) = parent.bucket_key_spans[ri];
                insert_precomputed_rule_keys(
                    &parent.bucket_keys[ks as usize..ks as usize + kl as usize],
                    ri_u32,
                    parent.quirks,
                    &mut buckets,
                );
            }
        } else {
            let mut grouped: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
            let mut leaders: Vec<usize> = Vec::with_capacity(subset.len());
            for &ri in subset {
                let rep = parent.leader_of(ri);
                match grouped.get_mut(&rep) {
                    Some(v) => v.push(ri),
                    None => {
                        leaders.push(rep);
                        grouped.insert(rep, vec![ri]);
                    }
                }
            }
            leaders.sort_unstable();
            for rep in leaders {
                let rep_u32 = u32::try_from(rep).expect("CSS rule index exceeds u32::MAX");
                let (ks, kl) = parent.bucket_key_spans[rep];
                insert_precomputed_rule_keys(
                    &parent.bucket_keys[ks as usize..ks as usize + kl as usize],
                    rep_u32,
                    parent.quirks,
                    &mut buckets,
                );
                if let Some(members) = grouped.remove(&rep)
                    && (members.len() > 1 || members[0] != rep)
                {
                    sub_targets.insert(rep, members.into_boxed_slice());
                }
            }
        }
        buckets.compact_sub(parent.quirks);
        buckets.partition_unkeyed(&parent.rule_hashes);
        let has_part_rules =
            parent.has_part_rules && subset.iter().any(|&ri| rule_has_part(&parent.rules[ri]));
        Self {
            buckets,
            has_part_rules,
            sub_targets,
        }
    }

    pub(super) fn as_probe<'a>(&'a self, parent: &'a RuleIndex) -> ProbeIndex<'a> {
        let dup_expansion = if self.sub_targets.is_empty() {
            DupExpansion::None
        } else {
            DupExpansion::SubTargets(&self.sub_targets)
        };
        ProbeIndex {
            rules: &parent.rules,
            rule_hashes: &parent.rule_hashes,
            rule_hazards: &parent.rule_hazards,
            any_rule_reads_style_attr: parent.any_rule_reads_style_attr,
            buckets: &self.buckets,
            quirks: parent.quirks,
            has_part_rules: self.has_part_rules,
            dup_expansion,
        }
    }
}

/// Small 4-entry MRU cache of compiled [`SubBuckets`] keyed by rule-subset
/// slice, owned by [`super::MatchCacheBox`]. Because [`SubBuckets`] depends
/// strictly on the immutable [`RuleIndex`] and rule indices, repeated toggles
/// (e.g. NewsSite's 150× `:checked` dropdown flips) reuse compiled sub-buckets
/// with zero allocations and never require DOM-mutation invalidation.
#[derive(Default)]
pub(in crate::selector) struct SubBucketsCache {
    entries: Vec<(u64, Box<[usize]>, SubBuckets)>,
}

impl SubBucketsCache {
    const CAP: usize = 16;

    #[inline]
    fn hash_rules(rules: &[usize]) -> u64 {
        let mut h = (rules.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        for &r in rules {
            h = (h ^ (r as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        h ^ (h >> 32)
    }

    pub(super) fn get_or_build(&mut self, index: &RuleIndex, rules: &[usize]) -> &SubBuckets {
        let h = Self::hash_rules(rules);
        if let Some(pos) = self
            .entries
            .iter()
            .position(|(eh, er, _)| *eh == h && er.as_ref() == rules)
        {
            if pos > 0 {
                let item = self.entries.remove(pos);
                self.entries.insert(0, item);
            }
            return &self.entries[0].2;
        }
        let built = SubBuckets::build(index, rules);
        if self.entries.len() >= Self::CAP {
            self.entries.pop();
        }
        self.entries.insert(0, (h, rules.into(), built));
        &self.entries[0].2
    }
}

impl DomTree {
    /// Selector-side compilation shared by the full and incremental faces:
    /// parsed selector lists, specificities, pseudo routing, and the
    /// rightmost-compound buckets. Cheap to rebuild (one parse per rule) but
    /// far from free on real sheets (~7ms for 1.7MB), so the incremental
    /// path parks the compact `u32` index in [`super::MatchCacheBox`] with
    /// selector fingerprints — and a changed rule list re-parses only unseen
    /// selectors.
    pub(in crate::selector) fn compile_rule_index(&self, rule_selectors: &[&str]) -> RuleIndex {
        let mut rules: Vec<CompiledRule> = Vec::with_capacity(rule_selectors.len());
        let mut dep_builder = RuleDepTablesBuilder::default();
        let mut seen: FxHashMap<&str, usize> = FxHashMap::default();
        for (ri, &s) in rule_selectors.iter().enumerate() {
            if let Some(&leader) = seen.get(s) {
                let rule = rules[leader].clone();
                if !s.is_empty() {
                    let deps = rule.extract_deps();
                    dep_builder.push(ri, deps, &rule);
                }
                rules.push(rule);
                continue;
            }
            seen.insert(s, ri);
            let (rule, deps) = if let Some(rewritten) =
                super::super::selector_pseudo::rewrite_host_has_selector(s)
            {
                compile_rule(&rewritten)
            } else {
                compile_rule(s)
            };
            dep_builder.push(ri, deps, &rule);
            rules.push(rule);
        }
        self.assemble_index_core(rules, dep_builder.finish(), rule_selectors)
    }

    /// Build a lightweight probe-only [`RuleIndex`] (buckets, ancestor hashes,
    /// specificity) skipping all 9 invalidation `dep_*` HashMaps. Used by
    /// one-shot `rule_match_sets` / `rule_match_sets_within`.
    pub(super) fn assemble_sub_index(
        &self,
        rules: Vec<CompiledRule>,
        rule_selectors: &[&str],
    ) -> RuleIndex {
        self.assemble_index_core(rules, RuleDepTables::default(), rule_selectors)
    }

    /// Build the buckets and ancestor hashes over per-rule compiled selectors.
    /// Quirks enters only here (both spellings bucketed), so a
    /// [`CompiledRule`] is reusable across a quirks flip.
    pub(super) fn assemble_index_core(
        &self,
        mut rules: Vec<CompiledRule>,
        deps: RuleDepTables,
        rule_selectors: &[&str],
    ) -> RuleIndex {
        let mut buckets = RuleBuckets::default();
        // In quirks mode class/id matching is ASCII-case-insensitive, so a
        // probe must reach rules keyed in the other case: bucket and probe
        // both spellings there. Over-bucketing is always safe (the matcher
        // has the final word); a bucket the probe cannot reach never is.
        let quirks_mode = self.selector_quirks_mode();
        let quirks = quirks_mode == QuirksMode::Quirks;

        let mut seen: FxHashMap<&str, usize> = FxHashMap::default();
        let mut raw_dups: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
        let mut leader_of: Vec<u32> = Vec::with_capacity(rules.len());
        let mut bucket_keys: Vec<PrecomputedBucketKey> = Vec::with_capacity(rules.len());
        let mut bucket_key_spans: Vec<(u32, u16)> = Vec::with_capacity(rules.len());
        for (ri, rule) in rules.iter().enumerate() {
            let ri_u32 = u32::try_from(ri).expect("CSS rule index exceeds u32::MAX");
            if let Some(&sel_str) = rule_selectors.get(ri) {
                if let Some(&leader) = seen.get(sel_str) {
                    leader_of.push(leader as u32);
                    raw_dups.entry(leader).or_default().push(ri);
                    bucket_key_spans.push((0, 0));
                    continue;
                }
                seen.insert(sel_str, ri);
            }
            leader_of.push(ri_u32);
            let kstart = bucket_keys.len();
            bucket_compiled_rule_recording(
                rule,
                ri_u32,
                quirks,
                &mut buckets,
                Some(&mut bucket_keys),
            );
            // Deduplicate repeated keys on multi-branch rules sharing one key
            // (e.g. `.cls:lang(ja), .cls:lang(ko), .cls:lang(zh)`) so `kl == 1`
            // unlocks `reduce_by_single_bucket_key` and trims `SubBuckets::build`.
            let mut write = kstart;
            for read in kstart..bucket_keys.len() {
                if !bucket_keys[kstart..write].contains(&bucket_keys[read]) {
                    if write != read {
                        bucket_keys.swap(write, read);
                    }
                    write += 1;
                }
            }
            bucket_keys.truncate(write);
            let klen = (write - kstart).min(u16::MAX as usize) as u16;
            bucket_key_spans.push((kstart as u32, klen));
        }
        buckets.compact();

        let (dup_leader, dup_followers) = if raw_dups.is_empty() {
            (Box::default(), FxHashMap::default())
        } else {
            let followers: FxHashMap<usize, Box<[usize]>> = raw_dups
                .into_iter()
                .map(|(k, v)| (k, v.into_boxed_slice()))
                .collect();
            (leader_of.into_boxed_slice(), followers)
        };

        let hashes_for = |list: Option<&SelectorList<DitingSelector>>| -> Vec<SelectorBloomFilter> {
            list.map(|l| {
                l.slice()
                    .iter()
                    .map(|s| SelectorBloomFilter::new(s, quirks_mode))
                    .collect()
            })
            .unwrap_or_default()
        };
        let common_masks = |list: &[SelectorBloomFilter]| -> (Bloom128, Bloom128, Bloom128, u8) {
            let Some(first) = list.first() else {
                return (Bloom128::ZERO, Bloom128::ZERO, Bloom128::ZERO, 0);
            };
            let mut cum = first.fast_mask;
            let mut par = first.parent_mask;
            let mut gp = first.gp_mask;
            let mut st = first.req_state_mask;
            for item in &list[1..] {
                cum = cum.intersect(item.fast_mask);
                par = par.intersect(item.parent_mask);
                gp = gp.intersect(item.gp_mask);
                st &= item.req_state_mask;
                if cum.is_empty() && par.is_empty() && gp.is_empty() && st == 0 {
                    break;
                }
            }
            (cum, par, gp, st)
        };
        let mut rule_hashes: Vec<RuleAncestorHashes> = rules
            .iter()
            .enumerate()
            .map(|(ri, r)| {
                // Duplicate followers are never bucketed or probed directly;
                // only their canonical leader needs Bloom filters & FastListPlan.
                if dup_leader.get(ri).is_some_and(|&l| (l as usize) != ri) {
                    return RuleAncestorHashes::empty();
                }
                let plain = hashes_for(r.plain.as_ref());
                let before_list = r.routing.as_ref().and_then(|rt| rt.before.as_ref());
                let after_list = r.routing.as_ref().and_then(|rt| rt.after.as_ref());
                let before = hashes_for(before_list);
                let after = hashes_for(after_list);
                let (plain_common_mask, plain_parent_mask, plain_gp_mask, plain_common_state) =
                    common_masks(&plain);
                let mut plain_plan = FastListPlan::build(r.plain.as_ref(), &plain);
                let mut pseudo_plans = if before_list.is_some() || after_list.is_some() {
                    let (
                        before_common_mask,
                        before_parent_mask,
                        before_gp_mask,
                        before_common_state,
                    ) = common_masks(&before);
                    let (after_common_mask, after_parent_mask, after_gp_mask, after_common_state) =
                        common_masks(&after);
                    let before_plan = FastListPlan::build(before_list, &before);
                    let after_plan = FastListPlan::build(after_list, &after);
                    Some(Box::new(PseudoListPlans {
                        before_common_mask,
                        before_parent_mask,
                        before_gp_mask,
                        after_common_mask,
                        after_parent_mask,
                        after_gp_mask,
                        before_common_state,
                        after_common_state,
                        before_plan,
                        after_plan,
                    }))
                } else {
                    None
                };
                if !quirks {
                    let (ks, kl) = bucket_key_spans[ri];
                    if kl == 1 {
                        let (kc, ki) = match &bucket_keys[ks as usize] {
                            PrecomputedBucketKey::Class(c) => (Some(c.as_ref()), None),
                            PrecomputedBucketKey::Id(i) => (None, Some(i.as_ref())),
                            _ => (None, None),
                        };
                        if kc.is_some() || ki.is_some() {
                            if r.routing.is_none() {
                                plain_plan.reduce_by_single_bucket_key(kc, ki);
                            } else if r.plain.is_none()
                                && before_list.is_some() != after_list.is_some()
                                && let Some(pp) = pseudo_plans.as_deref_mut()
                            {
                                pp.before_plan.reduce_by_single_bucket_key(kc, ki);
                                pp.after_plan.reduce_by_single_bucket_key(kc, ki);
                            }
                        }
                    }
                }
                let mut rh = RuleAncestorHashes {
                    plain,
                    before,
                    after,
                    plain_common_mask,
                    plain_parent_mask,
                    plain_gp_mask,
                    plain_plan,
                    pseudo_plans,
                    plain_common_state,
                    rule_req_state: 0,
                };
                rh.rule_req_state = rule_gate_masks(&rh).map_or(0, |(_, _, _, st)| st);
                rh
            })
            .collect();
        buckets.partition_unkeyed(&rule_hashes);
        let has_part_rules = rules.iter().any(rule_has_part);
        let (rule_hazards, any_rule_reads_style_attr) = analyze_rule_hazards(&rules);
        let invalidation = InvalidationTable::build(&rules);
        let mut specificity: Vec<Option<u32>> = rules.iter().map(|r| r.specificity).collect();
        rules.shrink_to_fit();
        rule_hashes.shrink_to_fit();
        specificity.shrink_to_fit();
        RuleIndex {
            specificity,
            rules,
            rule_hashes,
            rule_hazards,
            any_rule_reads_style_attr,
            bucket_keys: bucket_keys.into_boxed_slice(),
            bucket_key_spans: bucket_key_spans.into_boxed_slice(),
            buckets,
            quirks,
            has_part_rules,
            dup_followers,
            dup_leader,
            deps,
            invalidation,
        }
    }

    /// Probe elements against the compiled index, appending matches to the
    /// (possibly pre-populated, possibly purge-filtered) hit maps. Shared by
    /// the full build and the incremental sync so the two cannot drift.
    pub(super) fn probe_elements_into(
        &self,
        index: &RuleIndex,
        probe_ids: impl IntoIterator<Item = NodeId>,
        hits: &mut HashMap<usize, Vec<(usize, u32)>>,
        pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
    ) {
        self.probe_elements_into_scoped(index, probe_ids, false, hits, pseudo_hits);
    }

    pub(in crate::selector) fn probe_elements_into_scoped(
        &self,
        index: &RuleIndex,
        probe_ids: impl IntoIterator<Item = NodeId>,
        isolate_outer_shadow: bool,
        hits: &mut HashMap<usize, Vec<(usize, u32)>>,
        pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
    ) {
        self.probe_elements_into_view(
            &index.as_probe(),
            probe_ids,
            isolate_outer_shadow,
            None,
            hits,
            pseudo_hits,
        );
    }

    pub(super) fn probe_elements_into_view(
        &self,
        index: &ProbeIndex<'_>,
        probe_ids: impl IntoIterator<Item = NodeId>,
        isolate_outer_shadow: bool,
        allowed_rules: Option<&[usize]>,
        hits: &mut HashMap<usize, Vec<(usize, u32)>>,
        pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
    ) {
        self.probe_elements_into_view_recording(
            index,
            probe_ids,
            isolate_outer_shadow,
            allowed_rules,
            hits,
            pseudo_hits,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn probe_elements_into_view_recording(
        &self,
        index: &ProbeIndex<'_>,
        probe_ids: impl IntoIterator<Item = NodeId>,
        isolate_outer_shadow: bool,
        allowed_rules: Option<&[usize]>,
        hits: &mut HashMap<usize, Vec<(usize, u32)>>,
        pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
        mut static_candidates_out: Option<&mut Vec<NodeId>>,
    ) {
        let target_frag = {
            let inner_peek = self.borrow_inner();
            (!inner_peek.css_target.is_empty()).then(|| inner_peek.css_target.clone())
        };
        let target_node = target_frag
            .as_deref()
            .and_then(|frag| self.get_element_by_id(frag));
        let mut guard = ScratchGuard::take();
        let scratch = guard.0.as_mut().expect("scratch initialized");
        scratch.live_state.populate(self);
        scratch.lang_cache.begin_pass();
        let inner = self.borrow_inner();
        let is_xml = DomTree::is_xml_document_inner(&inner);
        let active_state = active_tree_state_inner(&inner);
        let focused_node = inner.focused_node;
        let hovered_node = if active_state != 0 {
            inner.hovered_node
        } else {
            None
        };
        let active_node = if active_state != 0 {
            inner.active_node
        } else {
            None
        };
        let active_control = if active_state != 0 {
            inner.active_control
        } else {
            None
        };
        let live_ptrs = LivePointers {
            focused: focused_node,
            hovered: hovered_node,
            active: active_node,
            active_control,
            target: target_node,
            any_live: focused_node.is_some() || active_state != 0 || target_node.is_some(),
            has_shadow_hosts: !inner.shadow_roots_by_host.is_empty(),
            has_form_associated: !inner.form_associated_elements.is_empty(),
        };
        let quirks_mode = if inner.quirks {
            QuirksMode::Quirks
        } else {
            QuirksMode::NoQuirks
        };
        let check_outer_shadow = isolate_outer_shadow && !inner.shadow_roots.is_empty();
        let nodes = inner.nodes.as_slice();
        let gens = inner.generations.as_slice();
        let slot_cap = nodes.len().min(gens.len());
        scratch.prepare_rule_slots(index.rules.len());
        let probe_iter = probe_ids.into_iter();
        let is_singleton = probe_iter.size_hint().1.is_some_and(|hi| hi <= 1);
        let recording = static_candidates_out.is_some();
        let enable_sibling_share = !recording
            && !is_singleton
            && allowed_rules.is_none()
            && !index.rule_hazards.is_empty()
            && sibling_share::is_enabled();
        let ignore_style_attr = !index.any_rule_reads_style_attr;
        let cousin_allowed = true;
        let share_block_mask = HAZ_POS_SIBLING | HAZ_DYNAMIC_NODE;
        if enable_sibling_share {
            scratch.sibling_share.begin_pass(&inner, live_ptrs);
        }
        let sibling_share = &mut scratch.sibling_share;
        let live_state = &scratch.live_state;
        let lang_cache = &mut scratch.lang_cache;
        let caches = &mut scratch.caches;
        let used_selector_caches = &mut scratch.used_selector_caches;
        let anc_bloom = &mut scratch.anc_bloom;
        let fast_anc_bloom = &mut scratch.fast_anc_bloom;
        let candidates = &mut scratch.candidates;
        let gated_hits = &mut scratch.gated_hits;
        let seen_gen = &mut scratch.seen_gen;
        let seen_epoch = &mut scratch.seen_epoch;
        let hits_by_rule = &mut scratch.hits_by_rule;
        let hits_unsorted = &mut scratch.hits_unsorted;
        let touched_hits = &mut scratch.touched_hits;
        let pseudo_by_rule = &mut scratch.pseudo_by_rule;
        let pseudo_unsorted = &mut scratch.pseudo_unsorted;
        let touched_pseudo = &mut scratch.touched_pseudo;
        let mut servo_bloom_parent: Option<Option<NodeId>> = None;
        let mut last_shadow_parent: Option<(NodeId, bool)> = None;
        let mut last_gated_parent: Option<Option<NodeId>> = None;
        let mut last_parent_info: Option<(NodeId, bool, Option<NodeId>)> = None;
        let any_live_unkeyed_gated = !index.buckets.unkeyed_gated.is_empty()
            && index
                .buckets
                .unkeyed_gated
                .iter()
                .any(|g| recording || (g.req_state & !active_state) == 0);
        let unkeyed_gated_needs_bloom = any_live_unkeyed_gated
            && index.buckets.unkeyed_gated.iter().any(|g| {
                (recording || (g.req_state & !active_state) == 0)
                    && (!g.cum.is_empty() || !g.parent.is_empty() || !g.gp.is_empty())
            });
        let any_subj_focus_gated = !recording
            && any_live_unkeyed_gated
            && focused_node.is_some()
            && index
                .buckets
                .unkeyed_gated
                .iter()
                .any(|g| g.subj_focus_only && (g.req_state & !active_state) == 0);
        if any_live_unkeyed_gated && !unkeyed_gated_needs_bloom {
            gated_hits.clear();
            for g in &index.buckets.unkeyed_gated {
                if recording || (!g.subj_focus_only && (g.req_state & !active_state) == 0) {
                    gated_hits.push(g.ri);
                }
            }
        }
        let need_eager_parent = enable_sibling_share
            || unkeyed_gated_needs_bloom
            || !index.buckets.root_only.is_empty();
        for desc_id in probe_iter {
            let idx = desc_id.index();
            if idx >= slot_cap {
                continue;
            }
            // SAFETY: `idx < slot_cap <= gens.len().min(nodes.len())`.
            if unsafe { *gens.get_unchecked(idx) } != desc_id.generation() {
                continue;
            }
            let Some(n) = (unsafe { nodes.get_unchecked(idx) }).as_ref() else {
                continue;
            };
            let NodeData::Element { name, attrs, .. } = &n.data else {
                continue;
            };
            candidates.clear();
            let in_shadow_from_outer_doc = check_outer_shadow
                && parent_in_shadow_tree_cached(
                    &inner,
                    nodes,
                    slot_cap,
                    n.parent,
                    &mut last_shadow_parent,
                );
            if in_shadow_from_outer_doc && !index.has_part_rules {
                continue;
            }
            let mut resolve_parent = || -> (bool, Option<NodeId>) {
                match n.parent {
                    Some(p) => {
                        if let Some((lp, lr, lpe)) = last_parent_info
                            && lp == p
                        {
                            return (lr, lpe);
                        }
                        let pi = p.index();
                        let res = if p == inner.document {
                            (true, None)
                        } else if pi < slot_cap
                            // SAFETY: `pi < slot_cap <= gens.len().min(nodes.len())`.
                            && unsafe { *gens.get_unchecked(pi) } == p.generation()
                            && let Some(pn) = (unsafe { nodes.get_unchecked(pi) }).as_ref()
                        {
                            match pn.data {
                                NodeData::Element { .. } => (false, Some(p)),
                                NodeData::Document => (true, None),
                                _ => (false, None),
                            }
                        } else {
                            (false, None)
                        };
                        last_parent_info = Some((p, res.0, res.1));
                        res
                    }
                    None => (
                        !inner.subdoc_roots.is_empty() && inner.subdoc_roots.contains(&desc_id),
                        None,
                    ),
                }
            };
            let mut fast_anc_opt: Option<AncBlooms> = None;
            let (mut is_root, mut parent_elem) = if need_eager_parent {
                resolve_parent()
            } else {
                (false, None)
            };
            let mut share_ctx: Option<PendingShare> = None;
            if enable_sibling_share {
                match sibling_share.try_emit_hit(
                    &inner,
                    desc_id,
                    n,
                    name,
                    attrs,
                    is_root,
                    in_shadow_from_outer_doc,
                    parent_elem,
                    ignore_style_attr,
                    cousin_allowed,
                    live_ptrs,
                    hits_by_rule,
                    hits_unsorted,
                    pseudo_by_rule,
                    pseudo_unsorted,
                ) {
                    PreMatchShareOutcome::Hit => continue,
                    PreMatchShareOutcome::MissEligible(p) => share_ctx = Some(p),
                    PreMatchShareOutcome::Ineligible => {}
                }
            }
            if any_live_unkeyed_gated {
                if unkeyed_gated_needs_bloom {
                    let fa = fast_anc_bloom.sync_to_parent_blooms(&inner, parent_elem);
                    fast_anc_opt = Some(fa);
                    if last_gated_parent != Some(parent_elem) {
                        gated_hits.clear();
                        for g in &index.buckets.unkeyed_gated {
                            if (recording
                                || (!g.subj_focus_only && (g.req_state & !active_state) == 0))
                                && fa.matches(g.cum, g.parent, g.gp)
                            {
                                gated_hits.push(g.ri);
                            }
                        }
                        last_gated_parent = Some(parent_elem);
                    }
                    if !gated_hits.is_empty() {
                        candidates.extend_from_slice(gated_hits);
                    }
                    if any_subj_focus_gated && focused_node == Some(desc_id) {
                        for g in &index.buckets.unkeyed_gated {
                            if g.subj_focus_only
                                && (g.req_state & !active_state) == 0
                                && fa.matches(g.cum, g.parent, g.gp)
                            {
                                candidates.push(g.ri);
                            }
                        }
                    }
                } else {
                    if !gated_hits.is_empty() {
                        candidates.extend_from_slice(gated_hits);
                    }
                    if any_subj_focus_gated && focused_node == Some(desc_id) {
                        for g in &index.buckets.unkeyed_gated {
                            if g.subj_focus_only && (g.req_state & !active_state) == 0 {
                                candidates.push(g.ri);
                            }
                        }
                    }
                }
            }
            let (need_sort, class_val, id_val) = index.buckets.probe_element_with_attrs(
                &name.local,
                attrs,
                index.quirks,
                is_root,
                candidates,
            );
            if candidates.is_empty() {
                if let Some(pending) = share_ctx {
                    sibling_share.cur_plain.clear();
                    sibling_share.cur_before.clear();
                    sibling_share.cur_after.clear();
                    sibling_share.record_exemplar(
                        &inner,
                        desc_id,
                        n,
                        name,
                        idx,
                        pending,
                        0,
                        cousin_allowed,
                        in_shadow_from_outer_doc,
                    );
                }
                continue;
            }
            let record_exemplar = share_ctx.is_some();
            if need_sort {
                *seen_epoch = seen_epoch.wrapping_add(1);
                if *seen_epoch == 0 {
                    seen_gen.fill(0);
                    *seen_epoch = 1;
                }
                let epoch = *seen_epoch;
                let mut write = 0usize;
                for read in 0..candidates.len() {
                    let ri_u32 = candidates[read];
                    let ri = ri_u32 as usize;
                    if seen_gen[ri] != epoch {
                        seen_gen[ri] = epoch;
                        candidates[write] = ri_u32;
                        write += 1;
                    }
                }
                candidates.truncate(write);
            }
            if let Some(allowed) = allowed_rules {
                match index.dup_expansion {
                    DupExpansion::None => {
                        candidates.retain(|&ri| allowed.binary_search(&(ri as usize)).is_ok());
                    }
                    DupExpansion::LeadersPlusFollowers(map) => {
                        candidates.retain(|&ri| {
                            let riu = ri as usize;
                            allowed.binary_search(&riu).is_ok()
                                || map.get(&riu).is_some_and(|fs| {
                                    fs.iter().any(|f| allowed.binary_search(f).is_ok())
                                })
                        });
                    }
                    DupExpansion::SubTargets(map) => {
                        candidates.retain(|&ri| {
                            let riu = ri as usize;
                            match map.get(&riu) {
                                Some(targets) => {
                                    targets.iter().any(|t| allowed.binary_search(t).is_ok())
                                }
                                None => allowed.binary_search(&riu).is_ok(),
                            }
                        });
                    }
                }
                if candidates.is_empty() {
                    continue;
                }
            }
            if !need_eager_parent {
                let resolved = resolve_parent();
                is_root = resolved.0;
                parent_elem = resolved.1;
            }
            let is_html_in_html = !is_xml && name.ns == ns!(html);
            let elem_state = if focused_node == Some(desc_id) {
                active_state | STATE_SUBJ_FOCUS
            } else {
                active_state
            };
            let mut servo_synced_for_elem = false;
            let mut elem_static_candidate = false;
            let mut always_static_candidate = false;
            let exemplar_fa = if record_exemplar
                && candidates
                    .iter()
                    .any(|&ri| index.rule_hazards[ri as usize] != 0)
            {
                let fa = *fast_anc_opt.get_or_insert_with(|| {
                    fast_anc_bloom.sync_to_parent_blooms(&inner, parent_elem)
                });
                Some(fa)
            } else {
                None
            };

            let mut eval_plan = |plan: &FastListPlan,
                                 common_mask: Bloom128,
                                 common_parent: Bloom128,
                                 common_gp: Bloom128,
                                 common_state: u8,
                                 blooms: &[SelectorBloomFilter],
                                 ri: usize,
                                 list_kind: u8|
             -> Option<u32> {
                match plan.eval_fast(
                    &inner,
                    desc_id,
                    name,
                    attrs,
                    class_val,
                    id_val,
                    is_html_in_html,
                    is_xml,
                    is_root,
                    index.quirks,
                    in_shadow_from_outer_doc,
                    elem_state,
                    common_state,
                    live_state,
                    lang_cache,
                    recording,
                    &mut elem_static_candidate,
                    parent_elem,
                    fast_anc_bloom,
                    &mut fast_anc_opt,
                    common_mask,
                    common_parent,
                    common_gp,
                ) {
                    FastEvalOutcome::Hit(spec) => Some(spec),
                    FastEvalOutcome::Miss => None,
                    FastEvalOutcome::FallbackGeneral {
                        needs_servo_bloom,
                        common_state_mask,
                    } => eval_fallback_general(
                        self,
                        &inner,
                        desc_id,
                        index.rules,
                        ri,
                        list_kind,
                        blooms,
                        common_mask,
                        common_parent,
                        common_gp,
                        needs_servo_bloom,
                        common_state_mask,
                        elem_state,
                        recording,
                        in_shadow_from_outer_doc,
                        parent_elem,
                        quirks_mode,
                        &mut elem_static_candidate,
                        fast_anc_bloom,
                        &mut fast_anc_opt,
                        anc_bloom,
                        &mut servo_bloom_parent,
                        &mut servo_synced_for_elem,
                        caches,
                        used_selector_caches,
                    ),
                }
            };

            let mut entry_haz = 0u8;
            let mut cache_exemplar = record_exemplar;
            if cache_exemplar {
                sibling_share.cur_plain.clear();
                sibling_share.cur_before.clear();
                sibling_share.cur_after.clear();
            }
            for &ri_u32 in candidates.iter() {
                let ri = ri_u32 as usize;
                let rh = &index.rule_hashes[ri];
                if cache_exemplar {
                    let rh_haz = index.rule_hazards[ri];
                    if rh_haz != 0 {
                        if let Some(fa) = exemplar_fa
                            && rule_bloom_rejected(rh, fa)
                        {
                            continue;
                        }
                        entry_haz |= rh_haz;
                        if (entry_haz & share_block_mask) != 0 {
                            cache_exemplar = false;
                        }
                    }
                }
                match &rh.plain_plan {
                    FastListPlan::Never => {}
                    FastListPlan::SingleSimple(
                        super::fast_match::FastCompoundRule::Always,
                        spec,
                    ) if !in_shadow_from_outer_doc => {
                        if recording {
                            always_static_candidate = true;
                        }
                        record_dense_hit(hits_by_rule, hits_unsorted, touched_hits, ri, idx, *spec);
                        if cache_exemplar {
                            sibling_share.cur_plain.push((ri_u32, *spec));
                        }
                    }
                    _ => {
                        if let Some(spec) = eval_plan(
                            &rh.plain_plan,
                            rh.plain_common_mask,
                            rh.plain_parent_mask,
                            rh.plain_gp_mask,
                            rh.plain_common_state,
                            &rh.plain,
                            ri,
                            0,
                        ) {
                            record_dense_hit(
                                hits_by_rule,
                                hits_unsorted,
                                touched_hits,
                                ri,
                                idx,
                                spec,
                            );
                            if cache_exemplar {
                                sibling_share.cur_plain.push((ri_u32, spec));
                            }
                        }
                    }
                }
                if let Some(pp) = rh.pseudo_plans.as_deref() {
                    if !matches!(pp.before_plan, FastListPlan::Never)
                        && let Some(spec) = eval_plan(
                            &pp.before_plan,
                            pp.before_common_mask,
                            pp.before_parent_mask,
                            pp.before_gp_mask,
                            pp.before_common_state,
                            &rh.before,
                            ri,
                            1,
                        )
                    {
                        record_dense_pseudo_hit(
                            pseudo_by_rule,
                            pseudo_unsorted,
                            touched_pseudo,
                            ri,
                            0,
                            idx,
                            spec,
                        );
                        if cache_exemplar {
                            sibling_share.cur_before.push((ri_u32, spec));
                        }
                    }
                    if !matches!(pp.after_plan, FastListPlan::Never)
                        && let Some(spec) = eval_plan(
                            &pp.after_plan,
                            pp.after_common_mask,
                            pp.after_parent_mask,
                            pp.after_gp_mask,
                            pp.after_common_state,
                            &rh.after,
                            ri,
                            2,
                        )
                    {
                        record_dense_pseudo_hit(
                            pseudo_by_rule,
                            pseudo_unsorted,
                            touched_pseudo,
                            ri,
                            1,
                            idx,
                            spec,
                        );
                        if cache_exemplar {
                            sibling_share.cur_after.push((ri_u32, spec));
                        }
                    }
                }
            }
            if let Some(pending) = share_ctx {
                if cache_exemplar {
                    sibling_share.record_exemplar(
                        &inner,
                        desc_id,
                        n,
                        name,
                        idx,
                        pending,
                        entry_haz,
                        cousin_allowed,
                        in_shadow_from_outer_doc,
                    );
                } else if cousin_allowed && !in_shadow_from_outer_doc {
                    sibling_share.record_struct_only_exemplar(n, idx, pending);
                }
            }
            if (elem_static_candidate || always_static_candidate)
                && let Some(out) = static_candidates_out.as_deref_mut()
            {
                out.push(desc_id);
            }
        }
        drop(inner);

        let hits_direct_insert =
            hits.is_empty() && matches!(index.dup_expansion, DupExpansion::None);
        if hits_direct_insert {
            hits.reserve(touched_hits.len());
        }
        let pseudo_direct_insert =
            pseudo_hits.is_empty() && matches!(index.dup_expansion, DupExpansion::None);
        if pseudo_direct_insert {
            pseudo_hits.reserve(touched_pseudo.len());
        }

        // Flush dense hit buckets into `hits` / `pseudo_hits`, sorting only
        // rules whose elements arrived out of ascending slot-index order and
        // cloning exact-capacity slices to any coalesced duplicate followers.
        for ri in touched_hits.drain(..) {
            let mut v = std::mem::take(&mut hits_by_rule[ri]);
            if hits_unsorted[ri] {
                v.sort_unstable_by_key(|&(i, _)| i);
                hits_unsorted[ri] = false;
            }
            match index.dup_expansion {
                DupExpansion::None => {
                    if hits_direct_insert {
                        hits.insert(ri, v);
                    } else {
                        insert_hit_vec(hits, ri, v);
                    }
                }
                DupExpansion::LeadersPlusFollowers(map) => {
                    if let Some(followers) = map.get(&ri) {
                        for &f in followers.iter() {
                            if allowed_rules.is_none_or(|a| a.binary_search(&f).is_ok()) {
                                insert_hit_vec(hits, f, v.to_vec());
                            }
                        }
                    }
                    if allowed_rules.is_none_or(|a| a.binary_search(&ri).is_ok()) {
                        insert_hit_vec(hits, ri, v);
                    }
                }
                DupExpansion::SubTargets(map) => {
                    if let Some(targets) = map.get(&ri) {
                        if let Some(allowed) = allowed_rules {
                            let mut last_allowed: Option<usize> = None;
                            for &t in targets.iter() {
                                if allowed.binary_search(&t).is_ok()
                                    && let Some(prev) = last_allowed.replace(t)
                                {
                                    insert_hit_vec(hits, prev, v.to_vec());
                                }
                            }
                            if let Some(last) = last_allowed {
                                insert_hit_vec(hits, last, v);
                            }
                        } else if let Some((&last, init)) = targets.split_last() {
                            for &t in init {
                                insert_hit_vec(hits, t, v.to_vec());
                            }
                            insert_hit_vec(hits, last, v);
                        }
                    } else if allowed_rules.is_none_or(|a| a.binary_search(&ri).is_ok()) {
                        insert_hit_vec(hits, ri, v);
                    }
                }
            }
        }

        for ri in touched_pseudo.drain(..) {
            let mut pair = std::mem::take(&mut pseudo_by_rule[ri]);
            for slot in 0..2 {
                if pseudo_unsorted[ri][slot] {
                    pair[slot].sort_unstable_by_key(|&(i, _)| i);
                    pseudo_unsorted[ri][slot] = false;
                }
            }
            match index.dup_expansion {
                DupExpansion::None => {
                    if pseudo_direct_insert {
                        pseudo_hits.insert(ri, pair);
                    } else {
                        insert_pseudo_vec(pseudo_hits, ri, pair);
                    }
                }
                DupExpansion::LeadersPlusFollowers(map) => {
                    if let Some(followers) = map.get(&ri) {
                        for &f in followers.iter() {
                            if allowed_rules.is_none_or(|a| a.binary_search(&f).is_ok()) {
                                let cloned = [pair[0].to_vec(), pair[1].to_vec()];
                                insert_pseudo_vec(pseudo_hits, f, cloned);
                            }
                        }
                    }
                    if allowed_rules.is_none_or(|a| a.binary_search(&ri).is_ok()) {
                        insert_pseudo_vec(pseudo_hits, ri, pair);
                    }
                }
                DupExpansion::SubTargets(map) => {
                    if let Some(targets) = map.get(&ri) {
                        if let Some(allowed) = allowed_rules {
                            let mut last_allowed: Option<usize> = None;
                            for &t in targets.iter() {
                                if allowed.binary_search(&t).is_ok()
                                    && let Some(prev) = last_allowed.replace(t)
                                {
                                    let cloned = [pair[0].to_vec(), pair[1].to_vec()];
                                    insert_pseudo_vec(pseudo_hits, prev, cloned);
                                }
                            }
                            if let Some(last) = last_allowed {
                                insert_pseudo_vec(pseudo_hits, last, pair);
                            }
                        } else if let Some((&last, init)) = targets.split_last() {
                            for &t in init {
                                let cloned = [pair[0].to_vec(), pair[1].to_vec()];
                                insert_pseudo_vec(pseudo_hits, t, cloned);
                            }
                            insert_pseudo_vec(pseudo_hits, last, pair);
                        }
                    } else if allowed_rules.is_none_or(|a| a.binary_search(&ri).is_ok()) {
                        insert_pseudo_vec(pseudo_hits, ri, pair);
                    }
                }
            }
        }
    }
}

/// Chrome-style rule-hash match sets for stylesheet application, built by
/// [`DomTree::rule_match_sets`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleMatchSets {
    /// Rule index to matching `(element node index, matched specificity)` pairs,
    /// sorted ascending by node index.
    pub hits: HashMap<usize, Vec<(usize, u32)>>,
    /// Rule index to the first parsed sub-selector's specificity.
    pub specificity: Vec<Option<u32>>,
    /// Pseudo-element rule hit sets, slot-indexed (0 = `::before`, 1 = `::after`).
    pub pseudo_hits: HashMap<usize, [Vec<(usize, u32)>; 2]>,
}

/// The compiled selector-side state a match run probes against: parsed
/// lists, specificities, pseudo routing, and the rightmost-compound
/// buckets (see [`DomTree::rule_match_sets`]). Lives in
/// [`super::MatchCacheBox`] across incremental runs, with its selector texts.
pub(crate) struct RuleIndex {
    /// Per-rule compiled selectors, rule order.
    pub(in crate::selector) rules: Vec<CompiledRule>,
    pub(in crate::selector) rule_hashes: Vec<RuleAncestorHashes>,
    /// Per-rule 1-byte sibling/cousin sharing hazard bitmask.
    pub(in crate::selector) rule_hazards: Box<[u8]>,
    /// True iff any rule in the stylesheet reads the `style` attribute.
    pub(in crate::selector) any_rule_reads_style_attr: bool,
    /// Pre-extracted rightmost bucket keys for leader rules (indexed by `bucket_key_spans`).
    pub(in crate::selector::match_index) bucket_keys: Box<[PrecomputedBucketKey]>,
    pub(in crate::selector::match_index) bucket_key_spans: Box<[(u32, u16)]>,
    pub(in crate::selector) specificity: Vec<Option<u32>>,
    pub(in crate::selector) buckets: RuleBuckets,
    pub(in crate::selector) quirks: bool,
    pub(in crate::selector) has_part_rules: bool,
    /// Duplicate leader -> follower rule indices with identical selector text.
    pub(in crate::selector) dup_followers: FxHashMap<usize, Box<[usize]>>,
    /// Per-rule canonical leader index (empty when `dup_followers` is empty).
    pub(in crate::selector) dup_leader: Box<[u32]>,
    /// Rule-scoped invalidation tables (see [`RuleDeps`]): lowercased
    /// class/id/attribute-name keys to the rules that read them, plus the
    /// structural, state, wild, and zone-unsafe rule lists.
    pub(super) deps: RuleDepTables,
    /// Per-rule rightmost subject key filters for Blink/Servo-style scoped
    /// descendant invalidation inside `Subtree` / `parent_sub` zones.
    pub(super) invalidation: InvalidationTable,
}

/// Probe `ids` against a strictly ascending subset `rules`, using direct
/// full-index filtering when `ids` is tiny and a cached `SubBuckets` otherwise.
#[allow(clippy::too_many_arguments)]
pub(super) fn probe_rule_subset(
    tree: &DomTree,
    cache_index: &RuleIndex,
    sub_cache: &mut SubBucketsCache,
    rules: &[usize],
    ids: &[NodeId],
    isolate_outer_shadow: bool,
    sub_hits: &mut HashMap<usize, Vec<(usize, u32)>>,
    sub_pseudo: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
) {
    if ids.len() <= 16 && rules.len() > ids.len() * 4 {
        tree.probe_elements_into_view(
            &cache_index.as_probe(),
            ids.iter().copied(),
            isolate_outer_shadow,
            Some(rules),
            sub_hits,
            sub_pseudo,
        );
    } else {
        let sub = sub_cache.get_or_build(cache_index, rules);
        tree.probe_elements_into_view(
            &sub.as_probe(cache_index),
            ids.iter().copied(),
            isolate_outer_shadow,
            None,
            sub_hits,
            sub_pseudo,
        );
    }
}
