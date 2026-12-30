//! Rule-bucket compilation and element probing for [`super::RuleMatchSets`].
//!
//! Split out of `match_index.rs` to stay well under the layering audit's
//! 1,500-line god-file cap (ARCHITECTURE.md §6 P2) while keeping index
//! assembly, temporary sub-bucket overlays, and element probing together.

use std::collections::HashMap;

use rustc_hash::{FxHashMap, FxHashSet};

use diting_html5ever::ns;
use diting_selectors::context::QuirksMode;
use diting_selectors::matching::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags,
};
use diting_selectors::parser::SelectorList;

use super::super::dirty::MatchDirty;
use super::super::rule_compile::{CompiledRule, RuleKey, compile_rule, selector_has_part};
use super::super::rule_deps::{RuleDepTables, RuleDepTablesBuilder};
use super::super::{DitingSelector, DomElement};
pub(in crate::selector) use super::fast_match::RuleBuckets;
use super::fast_match::{
    FastListPlan, STATE_SUBJ_FOCUS, WithinWideCache, active_tree_state, bucket_compiled_rule,
    rule_gate_masks,
};
use super::invalidation::{AncBlooms, Bloom128, InvalidationTable, PseudoListPlans};
pub(in crate::selector) use super::invalidation::{RuleAncestorHashes, SelectorBloomFilter};
use crate::tree::{DomTree, DomTreeInner, NodeData, NodeId};

#[path = "probe_scratch.rs"]
mod probe_scratch;

pub(super) use probe_scratch::compact_hit_maps;
use probe_scratch::{
    ScratchGuard, insert_hit_vec, insert_pseudo_vec, record_dense_hit, record_dense_pseudo_hit,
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

fn is_in_shadow_tree(inner: &DomTreeInner, node: NodeId) -> bool {
    let mut cur = node;
    for _ in 0..=inner.nodes.len() {
        let Some(n) = inner.nodes.get(cur.index()).and_then(|n| n.as_ref()) else {
            return false;
        };
        match n.parent {
            Some(p) => cur = p,
            None => return inner.shadow_roots.contains_key(&cur),
        }
    }
    false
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

fn wide_cache_attr_touched(
    deps: &RuleDepTables,
    wc_rules: &[usize],
    dirty: &MatchDirty,
) -> (bool, bool) {
    let mut subj = false;
    let mut desc = false;
    let scan = |map: &HashMap<Box<str>, Box<[u32]>>, keys: &[String], flag: &mut bool| {
        if *flag || map.is_empty() || keys.is_empty() {
            return;
        }
        for k in keys {
            if let Some(list) = map.get(k.as_str())
                && list
                    .iter()
                    .any(|&r| wc_rules.binary_search(&(r as usize)).is_ok())
            {
                *flag = true;
                return;
            }
        }
    };
    scan(&deps.dep_class_desc, &dirty.classes, &mut desc);
    scan(&deps.dep_id_desc, &dirty.ids, &mut desc);
    scan(&deps.dep_attr_desc, &dirty.attrs, &mut desc);
    if desc {
        return (true, true);
    }
    scan(&deps.dep_class, &dirty.classes, &mut subj);
    scan(&deps.dep_id, &dirty.ids, &mut subj);
    scan(&deps.dep_attr, &dirty.attrs, &mut subj);
    (subj, false)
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
                bucket_compiled_rule(&parent.rules[ri], ri_u32, parent.quirks, &mut buckets);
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
                bucket_compiled_rule(&parent.rules[rep], rep_u32, parent.quirks, &mut buckets);
                if let Some(members) = grouped.remove(&rep)
                    && (members.len() > 1 || members[0] != rep)
                {
                    sub_targets.insert(rep, members.into_boxed_slice());
                }
            }
        }
        buckets.compact();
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
    const CAP: usize = 4;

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
        for (ri, rule) in rules.iter().enumerate() {
            let ri_u32 = u32::try_from(ri).expect("CSS rule index exceeds u32::MAX");
            if let Some(&sel_str) = rule_selectors.get(ri) {
                if let Some(&leader) = seen.get(sel_str) {
                    leader_of.push(leader as u32);
                    raw_dups.entry(leader).or_default().push(ri);
                    continue;
                }
                seen.insert(sel_str, ri);
            }
            leader_of.push(ri_u32);
            bucket_compiled_rule(rule, ri_u32, quirks, &mut buckets);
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
        let common_masks = |list: &[SelectorBloomFilter]| -> (Bloom128, Bloom128, Bloom128) {
            let Some(first) = list.first() else {
                return (Bloom128::ZERO, Bloom128::ZERO, Bloom128::ZERO);
            };
            let mut cum = first.fast_mask;
            let mut par = first.parent_mask;
            let mut gp = first.gp_mask;
            for item in &list[1..] {
                cum = cum.intersect(item.fast_mask);
                par = par.intersect(item.parent_mask);
                gp = gp.intersect(item.gp_mask);
                if cum.is_empty() && par.is_empty() && gp.is_empty() {
                    break;
                }
            }
            (cum, par, gp)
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
                let (plain_common_mask, plain_parent_mask, plain_gp_mask) = common_masks(&plain);
                let mut plain_plan = FastListPlan::build(r.plain.as_ref(), &plain);
                let mut pseudo_plans = if before_list.is_some() || after_list.is_some() {
                    let (before_common_mask, before_parent_mask, before_gp_mask) =
                        common_masks(&before);
                    let (after_common_mask, after_parent_mask, after_gp_mask) =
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
                        before_plan,
                        after_plan,
                    }))
                } else {
                    None
                };
                if !quirks {
                    let (mut n_keys, mut kc, mut ki) = (0usize, None, None);
                    r.for_each_rightmost_key(|k| {
                        n_keys += 1;
                        if n_keys == 1 {
                            match k {
                                Some(RuleKey::Class(c)) => kc = Some(c),
                                Some(RuleKey::Id(i)) => ki = Some(i),
                                _ => {}
                            }
                        }
                    });
                    if n_keys == 1 && (kc.is_some() || ki.is_some()) {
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
                let mut rh = RuleAncestorHashes {
                    plain,
                    before,
                    after,
                    plain_common_mask,
                    plain_parent_mask,
                    plain_gp_mask,
                    plain_plan,
                    pseudo_plans,
                    rule_req_state: 0,
                };
                rh.rule_req_state = rule_gate_masks(&rh).map_or(0, |(_, _, _, st)| st);
                rh
            })
            .collect();
        buckets.partition_unkeyed(&rule_hashes);
        let has_part_rules = rules.iter().any(rule_has_part);
        let invalidation = InvalidationTable::build(&rules);
        let mut specificity: Vec<Option<u32>> = rules.iter().map(|r| r.specificity).collect();
        rules.shrink_to_fit();
        rule_hashes.shrink_to_fit();
        specificity.shrink_to_fit();
        RuleIndex {
            specificity,
            rules,
            rule_hashes,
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
        let is_xml = self.is_xml_document();
        let active_state = active_tree_state(self);
        let focused_node = self.focused_node();
        let inner = self.borrow_inner();
        let quirks_mode = if inner.quirks {
            QuirksMode::Quirks
        } else {
            QuirksMode::NoQuirks
        };
        let check_outer_shadow = isolate_outer_shadow && !inner.shadow_roots.is_empty();
        let mut guard = ScratchGuard::take();
        let scratch = guard.0.as_mut().expect("scratch initialized");
        scratch.prepare_rule_slots(index.rules.len());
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
        let recording = static_candidates_out.is_some();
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
                    gated_hits.push(g.ri as usize);
                }
            }
        }
        let need_eager_parent = unkeyed_gated_needs_bloom || !index.buckets.root_only.is_empty();
        for desc_id in probe_ids {
            candidates.clear();
            let idx = desc_id.index();
            if inner.generations.get(idx).copied() != Some(desc_id.generation()) {
                continue;
            }
            let Some(Some(n)) = inner.nodes.get(idx) else {
                continue;
            };
            let NodeData::Element { name, attrs, .. } = &n.data else {
                continue;
            };
            let in_shadow_from_outer_doc = if check_outer_shadow {
                match n.parent {
                    None => false,
                    Some(p) => match last_shadow_parent {
                        Some((lp, cached)) if lp == p => cached,
                        _ => {
                            let res = is_in_shadow_tree(&inner, p);
                            last_shadow_parent = Some((p, res));
                            res
                        }
                    },
                }
            } else {
                false
            };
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
                        let res = if p == inner.document {
                            (true, None)
                        } else if inner.generations.get(p.index()).copied() == Some(p.generation())
                            && let Some(Some(pn)) = inner.nodes.get(p.index())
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
                                gated_hits.push(g.ri as usize);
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
                                candidates.push(g.ri as usize);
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
                                candidates.push(g.ri as usize);
                            }
                        }
                    }
                }
            }
            let (need_sort, class_val, id_val) = index.buckets.probe_element_with_attrs(
                n,
                &name.local,
                index.quirks,
                is_root,
                candidates,
            );
            if candidates.is_empty() {
                continue;
            }
            if need_sort {
                *seen_epoch = seen_epoch.wrapping_add(1);
                if *seen_epoch == 0 {
                    seen_gen.fill(0);
                    *seen_epoch = 1;
                }
                let epoch = *seen_epoch;
                let mut write = 0usize;
                for read in 0..candidates.len() {
                    let ri = candidates[read];
                    if seen_gen[ri] != epoch {
                        seen_gen[ri] = epoch;
                        candidates[write] = ri;
                        write += 1;
                    }
                }
                candidates.truncate(write);
            }
            if let Some(allowed) = allowed_rules {
                match index.dup_expansion {
                    DupExpansion::None => {
                        candidates.retain(|ri| allowed.binary_search(ri).is_ok());
                    }
                    DupExpansion::LeadersPlusFollowers(map) => {
                        candidates.retain(|ri| {
                            allowed.binary_search(ri).is_ok()
                                || map.get(ri).is_some_and(|fs| {
                                    fs.iter().any(|f| allowed.binary_search(f).is_ok())
                                })
                        });
                    }
                    DupExpansion::SubTargets(map) => {
                        candidates.retain(|ri| match map.get(ri) {
                            Some(targets) => {
                                targets.iter().any(|t| allowed.binary_search(t).is_ok())
                            }
                            None => allowed.binary_search(ri).is_ok(),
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
            let element = DomElement::new(self, desc_id);
            let mut elem_static_candidate = false;

            let mut eval_plan = |plan: &FastListPlan,
                                 common_mask: Bloom128,
                                 common_parent: Bloom128,
                                 common_gp: Bloom128,
                                 blooms: &[SelectorBloomFilter],
                                 list_opt: Option<&SelectorList<DitingSelector>>|
             -> Option<u32> {
                match plan {
                    FastListPlan::Never => None,
                    FastListPlan::SingleSimple(comp, spec) => {
                        if in_shadow_from_outer_doc {
                            return None;
                        }
                        if recording {
                            elem_static_candidate = true;
                        }
                        comp.matches(
                            name,
                            attrs,
                            class_val,
                            id_val,
                            is_html_in_html,
                            is_root,
                            index.quirks,
                        )
                        .then_some(*spec)
                    }
                    FastListPlan::MultiSimple(items) => {
                        if in_shadow_from_outer_doc {
                            return None;
                        }
                        if recording {
                            elem_static_candidate = true;
                        }
                        for (comp, spec) in items.iter() {
                            if comp.matches(
                                name,
                                attrs,
                                class_val,
                                id_val,
                                is_html_in_html,
                                is_root,
                                index.quirks,
                            ) {
                                return Some(*spec);
                            }
                        }
                        None
                    }
                    FastListPlan::SingleChain(ch) => {
                        if in_shadow_from_outer_doc {
                            return None;
                        }
                        let fa = if let Some(fa) = fast_anc_opt {
                            fa
                        } else {
                            let fa = fast_anc_bloom.sync_to_parent_blooms(&inner, parent_elem);
                            fast_anc_opt = Some(fa);
                            fa
                        };
                        if !fa.matches(ch.cum_mask, ch.parent_mask, ch.gp_mask) {
                            return None;
                        }
                        if recording {
                            elem_static_candidate = true;
                        }
                        ch.matches_after_bloom(
                            &inner,
                            fast_anc_bloom.stack_slice(),
                            name,
                            attrs,
                            class_val,
                            id_val,
                            is_html_in_html,
                            is_xml,
                            is_root,
                            index.quirks,
                        )
                        .then_some(ch.specificity)
                    }
                    FastListPlan::MultiChain(chs) => {
                        if in_shadow_from_outer_doc {
                            return None;
                        }
                        let fa = if let Some(fa) = fast_anc_opt {
                            fa
                        } else {
                            let fa = fast_anc_bloom.sync_to_parent_blooms(&inner, parent_elem);
                            fast_anc_opt = Some(fa);
                            fa
                        };
                        if !fa.matches(common_mask, common_parent, common_gp) {
                            return None;
                        }
                        let anc_stack = fast_anc_bloom.stack_slice();
                        for ch in chs.iter() {
                            if !fa.matches(ch.cum_mask, ch.parent_mask, ch.gp_mask) {
                                continue;
                            }
                            if recording {
                                elem_static_candidate = true;
                            }
                            if ch.matches_after_bloom(
                                &inner,
                                anc_stack,
                                name,
                                attrs,
                                class_val,
                                id_val,
                                is_html_in_html,
                                is_xml,
                                is_root,
                                index.quirks,
                            ) {
                                return Some(ch.specificity);
                            }
                        }
                        None
                    }
                    &FastListPlan::General {
                        needs_servo_bloom,
                        common_state_mask,
                    } => {
                        if !recording && (common_state_mask & !elem_state) != 0 {
                            return None;
                        }
                        let fa = if let Some(fa) = fast_anc_opt {
                            fa
                        } else {
                            let fa = fast_anc_bloom.sync_to_parent_blooms(&inner, parent_elem);
                            fast_anc_opt = Some(fa);
                            fa
                        };
                        if !fa.matches(common_mask, common_parent, common_gp) {
                            return None;
                        }
                        let list = list_opt?;
                        // Verify at least one sub-selector passes static Bloom128
                        // (and active state) BEFORE syncing the 4 KB Servo AncestorBloom.
                        let start_idx = if blooms.len() == 1 {
                            if in_shadow_from_outer_doc && !blooms[0].has_part {
                                return None;
                            }
                            if recording {
                                elem_static_candidate = true;
                                if (common_state_mask & !elem_state) != 0 {
                                    return None;
                                }
                            }
                            0
                        } else {
                            let mut any_static = false;
                            let mut first_live: Option<usize> = None;
                            for (bi, b) in blooms.iter().enumerate() {
                                if in_shadow_from_outer_doc && !b.has_part {
                                    continue;
                                }
                                if !fa.matches(b.fast_mask, b.parent_mask, b.gp_mask) {
                                    continue;
                                }
                                any_static = true;
                                if (b.req_state_mask & !elem_state) == 0 {
                                    first_live = Some(bi);
                                    break;
                                }
                            }
                            if recording && any_static {
                                elem_static_candidate = true;
                            }
                            first_live?
                        };
                        let bloom_ref = if needs_servo_bloom {
                            if !servo_synced_for_elem {
                                if servo_bloom_parent != Some(parent_elem) {
                                    anc_bloom.sync_to_parent_inner(&inner, parent_elem);
                                    servo_bloom_parent = Some(parent_elem);
                                }
                                servo_synced_for_elem = true;
                            }
                            Some(anc_bloom.filter())
                        } else {
                            None
                        };
                        *used_selector_caches = true;
                        let mut context = MatchingContext::new(
                            MatchingMode::Normal,
                            bloom_ref,
                            caches,
                            quirks_mode,
                            NeedsSelectorFlags::No,
                            MatchingForInvalidation::No,
                        );
                        let slice = list.slice();
                        if slice.len() == 1 {
                            let bloom = &blooms[0];
                            if !bloom.any_anc_hashes.is_empty()
                                && let Some(bf) = context.bloom_filter
                                && !bloom
                                    .any_anc_hashes
                                    .iter()
                                    .any(|&h| bf.might_contain_hash(h))
                            {
                                return None;
                            }
                            let anc_opt = (!bloom.crosses_shadow).then_some(&bloom.ancestor);
                            diting_selectors::matching::matches_selector(
                                &slice[0],
                                0,
                                anc_opt,
                                element,
                                &mut context,
                            )
                            .then_some(bloom.specificity)
                        } else {
                            matched_selector_specificity_fast(
                                &slice[start_idx..],
                                &blooms[start_idx..],
                                fa,
                                elem_state,
                                element,
                                &mut context,
                                in_shadow_from_outer_doc,
                            )
                        }
                    }
                }
            };

            for &ri in candidates.iter() {
                let rh = &index.rule_hashes[ri];
                if let Some(spec) = eval_plan(
                    &rh.plain_plan,
                    rh.plain_common_mask,
                    rh.plain_parent_mask,
                    rh.plain_gp_mask,
                    &rh.plain,
                    index.rules[ri].plain.as_ref(),
                ) {
                    record_dense_hit(hits_by_rule, hits_unsorted, touched_hits, ri, idx, spec);
                }
                if let (Some(routing), Some(pp)) =
                    (index.rules[ri].routing.as_ref(), rh.pseudo_plans.as_deref())
                {
                    if let Some(spec) = eval_plan(
                        &pp.before_plan,
                        pp.before_common_mask,
                        pp.before_parent_mask,
                        pp.before_gp_mask,
                        &rh.before,
                        routing.before.as_ref(),
                    ) {
                        record_dense_pseudo_hit(
                            pseudo_by_rule,
                            pseudo_unsorted,
                            touched_pseudo,
                            ri,
                            0,
                            idx,
                            spec,
                        );
                    }
                    if let Some(spec) = eval_plan(
                        &pp.after_plan,
                        pp.after_common_mask,
                        pp.after_parent_mask,
                        pp.after_gp_mask,
                        &rh.after,
                        routing.after.as_ref(),
                    ) {
                        record_dense_pseudo_hit(
                            pseudo_by_rule,
                            pseudo_unsorted,
                            touched_pseudo,
                            ri,
                            1,
                            idx,
                            spec,
                        );
                    }
                }
            }
            if elem_static_candidate && let Some(out) = static_candidates_out.as_deref_mut() {
                out.push(desc_id);
            }
        }
        drop(inner);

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
                    insert_hit_vec(hits, ri, v);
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
                    insert_pseudo_vec(pseudo_hits, ri, pair);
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

fn matched_selector_specificity_fast(
    selectors: &[diting_selectors::parser::Selector<DitingSelector>],
    hashes: &[SelectorBloomFilter],
    fast_anc: AncBlooms,
    active_state: u8,
    element: DomElement<'_>,
    context: &mut MatchingContext<DitingSelector>,
    in_shadow_from_outer_doc: bool,
) -> Option<u32> {
    let mut best: Option<u32> = None;
    for (selector, bloom) in selectors.iter().zip(hashes.iter()) {
        if in_shadow_from_outer_doc && !bloom.has_part {
            continue;
        }
        if (bloom.req_state_mask & !active_state) != 0 {
            continue;
        }
        let spec = bloom.specificity;
        if best.is_some_and(|b| spec <= b) {
            continue;
        }
        if !fast_anc.matches(bloom.fast_mask, bloom.parent_mask, bloom.gp_mask) {
            continue;
        }
        if !bloom.any_anc_hashes.is_empty()
            && let Some(bf) = context.bloom_filter
            && !bloom
                .any_anc_hashes
                .iter()
                .any(|&h| bf.might_contain_hash(h))
        {
            continue;
        }
        let anc_opt = (!bloom.crosses_shadow).then_some(&bloom.ancestor);
        if diting_selectors::matching::matches_selector(selector, 0, anc_opt, element, context) {
            best = Some(spec);
        }
    }
    best
}

/// CSS Selectors §16: a comma-separated selector list carries the highest
/// specificity among the sub-selectors that actually matched `element`, NEVER
/// the specificity of an unrelated sibling selector in the same list.
///
/// `in_shadow_from_outer_doc` is precomputed once per element by the caller:
/// true iff matching an outer-document stylesheet against a shadow descendant
/// (`isolate_outer_shadow && context.shadow_host().is_none() && in_shadow`),
/// restricting matching to `::part(...)` sub-selectors.
pub(in crate::selector) fn matched_selector_specificity(
    selector_list: &SelectorList<DitingSelector>,
    hashes: &[SelectorBloomFilter],
    element: DomElement<'_>,
    context: &mut MatchingContext<DitingSelector>,
    in_shadow_from_outer_doc: bool,
) -> Option<u32> {
    let mut best: Option<u32> = None;
    for (selector, bloom) in selector_list.slice().iter().zip(hashes.iter()) {
        if in_shadow_from_outer_doc && !bloom.has_part {
            continue;
        }
        let spec = bloom.specificity;
        if best.is_some_and(|b| spec <= b) {
            continue;
        }
        if !bloom.any_anc_hashes.is_empty()
            && let Some(bf) = context.bloom_filter
            && !bloom
                .any_anc_hashes
                .iter()
                .any(|&h| bf.might_contain_hash(h))
        {
            continue;
        }
        let anc_opt = (!bloom.crosses_shadow).then_some(&bloom.ancestor);
        if diting_selectors::matching::matches_selector(selector, 0, anc_opt, element, context) {
            best = Some(spec);
        }
    }
    best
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
