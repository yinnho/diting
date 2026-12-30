//! The rule-hash match index: per-rule match sets for `compute_styles`,
//! built by bucketing rules on their rightmost compound key and probing
//! elements against the plausible buckets (batch 191), plus the
//! dirty-stamp incremental sync that keeps those sets coherent across DOM
//! mutations (batches 191/199, #111/#123). Split out of `selector.rs` in
//! batch 202 to ride under the layering audit's god-file cap — pure index
//! and sync logic; the parse/adapter face stays in the parent module.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::Hasher as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_MATCH_SET_REV: AtomicU64 = AtomicU64::new(1);

#[inline]
pub(super) fn next_match_set_rev() -> u64 {
    NEXT_MATCH_SET_REV.fetch_add(1, Ordering::Relaxed)
}

mod fast_match;
mod invalidation;
mod probe;
mod rule_cache;
mod within;

pub(crate) use fast_match::WithinWideCache;
pub(super) use invalidation::{Bloom128, FastAncestorBloom, selector_ancestor_bloom128};
pub(crate) use probe::RuleIndex;
pub use probe::RuleMatchSets;
pub(super) use probe::{RuleBuckets, matched_selector_specificity};
pub use rule_cache::clear_thread_rule_index_cache;

use rustc_hash::FxHashSet;

use super::dirty::{
    MatchDirty, StateRuleReach, classify_state_rule_for_kinds, emit_scoped_hit_adds,
    extend_rule_match_sets, partition_anchored_state_rules, resolve_state_buckets,
    route_affected_rules, rule_depends_on_live_control,
};
use super::rule_compile::{CompiledRule, compile_rule, compile_rule_for_probe};
use super::rule_deps::RuleDepTablesBuilder;
use crate::tree::{DomTree, NodeId};
use fast_match::{STATE_ACTIVE, STATE_FOCUS, STATE_HOVER, active_tree_state};
use probe::{SubBuckets, compact_hit_maps};

/// Collect the sorted, deduplicated rule indices affected by `dirty`, along
/// with per-rule dependency-side firing bitsets (`fired_subj`, `fired_desc`,
/// `fired_sib`). Shared by main-document and within-root incremental syncs.
pub(super) fn collect_affected_rules(
    idx: &RuleIndex,
    dirty: &MatchDirty,
) -> (Vec<usize>, Vec<bool>, Vec<bool>, Vec<bool>) {
    let mut affected: Vec<usize> = Vec::new();
    if dirty.structure {
        affected.extend(idx.deps.struct_rules.iter().map(|&r| r as usize));
        affected.extend(idx.deps.zone_unsafe_rules.iter().map(|&r| r as usize));
    }
    if dirty.state {
        affected.extend(idx.deps.state_rules.iter().map(|&r| r as usize));
    } else if !dirty.state_nodes.is_empty() {
        for &r in idx.deps.state_rules.iter() {
            let r = r as usize;
            let rule = &idx.rules[r];
            if rule.dep_flags.zone_unsafe()
                || classify_state_rule_for_kinds(rule, dirty.state_kinds, dirty.state_ancestors)
                    != StateRuleReach::None
            {
                affected.push(r);
            }
        }
    }
    let has_attr_keys =
        !dirty.classes.is_empty() || !dirty.ids.is_empty() || !dirty.attrs.is_empty();
    let track_subj = has_attr_keys && !dirty.state && !dirty.state_nodes.is_empty();
    let mut fired_subj = if track_subj {
        vec![false; idx.rules.len()]
    } else {
        Vec::new()
    };
    let mut fired_desc = if has_attr_keys {
        vec![false; idx.rules.len()]
    } else {
        Vec::new()
    };
    let mut fired_sib = if has_attr_keys {
        vec![false; idx.rules.len()]
    } else {
        Vec::new()
    };
    if has_attr_keys {
        for (subj, desc, sib, keys) in [
            (
                &idx.deps.dep_class,
                &idx.deps.dep_class_desc,
                &idx.deps.dep_class_sib,
                &dirty.classes,
            ),
            (
                &idx.deps.dep_id,
                &idx.deps.dep_id_desc,
                &idx.deps.dep_id_sib,
                &dirty.ids,
            ),
            (
                &idx.deps.dep_attr,
                &idx.deps.dep_attr_desc,
                &idx.deps.dep_attr_sib,
                &dirty.attrs,
            ),
        ] {
            for k in keys {
                let k = k.as_str();
                if let Some(rules) = desc.get(k) {
                    for &r in rules.iter() {
                        let r = r as usize;
                        fired_desc[r] = true;
                        affected.push(r);
                    }
                }
                if let Some(rules) = sib.get(k) {
                    for &r in rules.iter() {
                        let r = r as usize;
                        fired_sib[r] = true;
                        affected.push(r);
                    }
                }
                if let Some(rules) = subj.get(k) {
                    for &r in rules.iter() {
                        let r = r as usize;
                        if track_subj {
                            fired_subj[r] = true;
                        }
                        affected.push(r);
                    }
                }
            }
        }
    }
    let live_wide =
        dirty.live || (dirty.state && (dirty.state_kinds & MatchDirty::STATE_KIND_LIVE) != 0);
    if has_attr_keys {
        affected.extend(idx.deps.wild_rules.iter().map(|&r| r as usize));
    } else if live_wide {
        for &r in idx.deps.wild_rules.iter() {
            let r = r as usize;
            if rule_depends_on_live_control(&idx.rules[r]) {
                affected.push(r);
            }
        }
    } else if !dirty.state_nodes.is_empty()
        && (dirty.state_kinds & MatchDirty::STATE_KIND_LIVE) != 0
    {
        for &r in idx.deps.wild_rules.iter() {
            let r = r as usize;
            let rule = &idx.rules[r];
            if rule.dep_flags.zone_unsafe()
                || classify_state_rule_for_kinds(rule, dirty.state_kinds, dirty.state_ancestors)
                    != StateRuleReach::None
            {
                affected.push(r);
            }
        }
    }
    affected.sort_unstable();
    affected.dedup();
    (affected, fired_subj, fired_desc, fired_sib)
}

/// Probe `ids` against a strictly ascending subset `rules`, using direct
/// full-index filtering when `ids` is tiny and `SubBuckets` otherwise.
pub(super) fn probe_rule_subset(
    tree: &DomTree,
    cache_index: &RuleIndex,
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
        let sub = SubBuckets::build(cache_index, rules);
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

/// Independent 128-bit hash of one selector string using std's pre-optimized
/// SipHash-1-3 (`DefaultHasher`) over two domain-separated lanes (so debug-mode
/// builds avoid byte-by-byte unoptimized Rust loops).
fn hash_selector_pair(sel: &str) -> (u64, u64) {
    let bytes = sel.as_bytes();
    let mut h1 = DefaultHasher::new();
    h1.write_u8(0x01);
    h1.write_usize(bytes.len());
    h1.write(bytes);
    let mut h2 = DefaultHasher::new();
    h2.write_u64(0x243f_6a88_85a3_08d3);
    h2.write_usize(bytes.len());
    h2.write(bytes);
    h2.write_u8(0xff);
    (h1.finish(), h2.finish())
}

/// Deterministic 128-bit fingerprint `(count, h1, h2)` of an ordered selector
/// slice, with a per-selector length separator so `["ab", "c"] != ["a", "bc"]`.
fn selectors_fingerprint(rule_selectors: &[&str]) -> (usize, u64, u64) {
    let mut h1 = DefaultHasher::new();
    let mut h2 = DefaultHasher::new();
    h1.write_usize(rule_selectors.len());
    h2.write_u64(0x9e37_79b9_7f4a_7c15);
    h2.write_usize(rule_selectors.len());
    for &sel in rule_selectors {
        let bytes = sel.as_bytes();
        h1.write_usize(bytes.len());
        h1.write(bytes);
        h1.write_u8(0xff);
        h2.write_u8(0xa5);
        h2.write_usize(bytes.len());
        h2.write(bytes);
    }
    (rule_selectors.len(), h1.finish(), h2.finish())
}

fn selector_hashes_box(rule_selectors: &[&str]) -> Box<[(u64, u64)]> {
    rule_selectors
        .iter()
        .map(|&s| hash_selector_pair(s))
        .collect()
}

impl DomTree {
    /// Build [`RuleMatchSets`] for one stylesheet's rule selectors: the
    /// per-rule document match sets `compute_styles` needs, without one
    /// full-document querySelectorAll per rule.
    ///
    /// A rule selector can only match an element that carries the
    /// rightmost compound's id/class/tag, so rules are bucketed by that
    /// key and each element's keys probe only the plausible buckets; the
    /// servo matcher then confirms candidates exactly as the
    /// querySelector path would. A selector that fails to parse yields no
    /// bucket and no hits, the "never matches" outcome the old per-rule
    /// qSA error path produced.
    pub fn rule_match_sets(&self, rule_selectors: &[&str]) -> RuleMatchSets {
        // Rule matching is document-rooted (the same scope posture as a
        // document-rooted querySelectorAll): no :scope binding here. Shadow
        // descendants join the probe set so shadow `<style>` rules can match
        // shadow elements — the cascade's global-rule-pool approximation
        // (spec-scoped styles are a v3 concern). Combinators still stop at
        // the shadow root: the matcher climbs ordinary parent links, and a
        // shadow root has none.
        let mut probe_ids: Vec<NodeId> = self.descendants(self.document());
        for root in self.shadow_roots() {
            probe_ids.extend(self.descendants(root));
        }
        self.rule_match_sets_probing(rule_selectors, probe_ids)
    }

    /// Subtree-scoped variant (fabricated iframe documents): probe only the
    /// descendants of `roots` (crossing nested shadow roots iteratively). The
    /// document-rooted probe never reaches an orphan tree, so reusing it there
    /// would silently match no rule.
    pub fn rule_match_sets_within(
        &self,
        rule_selectors: &[&str],
        roots: &[NodeId],
    ) -> RuleMatchSets {
        let mut probe_ids: Vec<NodeId> = Vec::new();
        {
            let inner = self.borrow_inner();
            for &root in roots {
                within::collect_within_probe_ids_inner(&inner, root, &mut probe_ids, None);
            }
        }
        self.rule_match_sets_probing(rule_selectors, probe_ids)
    }

    fn rule_match_sets_probing(
        &self,
        rule_selectors: &[&str],
        probe_ids: Vec<NodeId>,
    ) -> RuleMatchSets {
        // One-shot full probe never consults invalidation dep tables, so skip
        // RuleDeps / RuleDepTables allocation entirely; deduplicate identical
        // selector texts so duplicate `<style>` rules compile once.
        let mut seen: rustc_hash::FxHashMap<&str, usize> = rustc_hash::FxHashMap::default();
        let mut rules: Vec<CompiledRule> = Vec::with_capacity(rule_selectors.len());
        for (ri, &s) in rule_selectors.iter().enumerate() {
            if let Some(&leader) = seen.get(s) {
                rules.push(rules[leader].clone());
                continue;
            }
            seen.insert(s, ri);
            let compiled =
                if let Some(rewritten) = super::selector_pseudo::rewrite_host_has_selector(s) {
                    compile_rule_for_probe(&rewritten)
                } else {
                    compile_rule_for_probe(s)
                };
            rules.push(compiled);
        }
        let index = self.assemble_sub_index(rules, rule_selectors);
        let mut hits = HashMap::new();
        let mut pseudo_hits = HashMap::new();
        self.probe_elements_into(&index, probe_ids, &mut hits, &mut pseudo_hits);
        RuleMatchSets {
            hits,
            specificity: index.specificity,
            pseudo_hits,
        }
    }

    /// The full probe set: document descendants plus every shadow tree's,
    /// the same population `rule_match_sets` covers.
    pub(super) fn match_probe_all_ids(&self) -> Vec<NodeId> {
        let mut probe_ids: Vec<NodeId> = self.descendants(self.document());
        for root in self.shadow_roots() {
            probe_ids.extend(self.descendants(root));
        }
        probe_ids
    }

    /// Whether `nid` is reachable from the document or a shadow root — the
    /// population a fresh full match would probe. Detached subtrees (removed
    /// but not freed, or awaiting re-insertion) must not contribute hits a
    /// full rebuild would not produce.
    fn match_probe_attached(&self, nid: NodeId) -> bool {
        let inner = self.borrow_inner();
        let mut current = Some(nid);
        for _ in 0..=inner.nodes.len() {
            let Some(c) = current else { return false };
            if inner.generations.get(c.index()).copied() != Some(c.generation()) {
                return false;
            }
            if c == inner.document || inner.shadow_roots.contains_key(&c) {
                return true;
            }
            current = inner
                .nodes
                .get(c.index())
                .and_then(|n| n.as_ref())
                .and_then(|n| n.parent);
        }
        false
    }

    /// Incremental face for repeated layout runs against the same stylesheet
    /// (#111): the hit sets persist in the tree's [`MatchCacheBox`] with the
    /// selector texts they were matched for, and DOM mutations recorded in [`MatchDirty`] since the
    /// last sync only re-probe the elements they could have affected. The
    /// result is bit-for-bit what a fresh full match produces — the
    /// correctness argument is stamp completeness: an insert/re-parent only
    /// changes matches inside the moved subtree (ancestor chains) plus the
    /// two child lists it touches (sibling combinators, :nth-child) plus the
    /// parent chain (:has anchoring); an attribute write only changes the
    /// element, its subtree, its siblings, and its ancestor chain. Anything
    /// the registry cannot express falls back to a full rebuild. A changed
    /// rule list (insertRule) carries every rule whose selector text
    /// survived and matches only the new ones (`remap_match_cache`);
    /// `css_key` only labels the trace lines.
    pub fn rule_match_sets_incremental(
        &self,
        rule_selectors: &[&str],
        css_key: u64,
    ) -> Arc<RuleMatchSets> {
        self.rule_match_sets_incremental_patched(rule_selectors, css_key, false, |_, _, _, _| {})
            .0
    }

    /// Incremental outer-document stylesheet matching (W3C CSS Scoping L1 §3.1):
    /// identical to [`Self::rule_match_sets_outer_document`], while persisting the
    /// compiled [`RuleIndex`] and live hit sets in [`MatchCacheBox`] across DOM
    /// mutations on pages with Shadow DOM.
    pub fn rule_match_sets_outer_document_incremental(
        &self,
        rule_selectors: &[&str],
        css_key: u64,
    ) -> Arc<RuleMatchSets> {
        self.rule_match_sets_incremental_patched(rule_selectors, css_key, true, |_, _, _, _| {})
            .0
    }

    /// Delta-reporting incremental match sync for `diting_layout`'s persistent
    /// per-node rule buckets.
    ///
    /// Returns `(sets, rev, mode)`:
    /// - `mode == 0`: no rule matches changed (`rev` unchanged; `on_patch` not called).
    /// - `mode == 1`: scoped incremental patch emitted in exact application order via
    ///   `on_patch(opcode, arg1, arg2, triples)`:
    ///   - `0`: purge all rules on slots `arg1`
    ///   - `1`: purge rules `arg1` (sorted) on slots `arg2`
    ///   - `2`: add normal `(slot, ri, spec)` hits in `triples`
    ///   - `3`: add `::before` `(slot, ri, spec)` hits in `triples`
    ///   - `4`: add `::after` `(slot, ri, spec)` hits in `triples`
    /// - `mode == 2`: full build / remap / document-wide reprobe (rebuild buckets from `sets`).
    pub fn rule_match_sets_incremental_patched<F>(
        &self,
        rule_selectors: &[&str],
        css_key: u64,
        isolate_outer_shadow: bool,
        mut on_patch: F,
    ) -> (Arc<RuleMatchSets>, u64, u64, u8)
    where
        F: FnMut(u8, &[usize], &[usize], &[(usize, usize, u32)]),
    {
        let trace = std::env::var("DITING_MATCH_TRACE").is_ok();
        let dirty = self.take_match_dirty();
        let will_rebuild = dirty.full
            || dirty.freed
            || (dirty.roots.len() + dirty.purge_roots.len()).saturating_mul(4)
                > self.node_slot_count();

        let existing = self.take_match_cache();
        // O(1) css_key fast path: when the caller supplies the same non-zero
        // stylesheet hash, rule count, isolation posture, and boundary selector
        // hashes, skip the O(total_selector_bytes) double SipHash fingerprint.
        let fast_hit = existing.as_ref().is_some_and(|c| {
            css_key != 0
                && c.isolate_outer_shadow == isolate_outer_shadow
                && c.css_key == Some(css_key)
                && c.selectors_fp.0 == rule_selectors.len()
                && (rule_selectors.is_empty()
                    || (c.selector_hashes.first().copied()
                        == rule_selectors.first().map(|s| hash_selector_pair(s))
                        && c.selector_hashes.last().copied()
                            == rule_selectors.last().map(|s| hash_selector_pair(s))))
        });

        let mut remapped = false;
        let cache = if fast_hit {
            existing.expect("checked Some above")
        } else {
            let incoming_fp = selectors_fingerprint(rule_selectors);
            match existing {
                // Same rule list & isolation posture under a new key: reuse as-is.
                Some(mut cache)
                    if cache.isolate_outer_shadow == isolate_outer_shadow
                        && cache.selectors_fp == incoming_fp =>
                {
                    cache.css_key = (css_key != 0).then_some(css_key);
                    cache
                }
                // The css changed (insertRule, a new <style>): carry over every
                // rule whose selector text is unchanged and probe only the rest.
                Some(cache) if cache.isolate_outer_shadow == isolate_outer_shadow => {
                    remapped = true;
                    let mut mapped = self.remap_match_cache(
                        cache,
                        rule_selectors,
                        css_key,
                        trace,
                        will_rebuild,
                        isolate_outer_shadow,
                    );
                    mapped.css_key = (css_key != 0).then_some(css_key);
                    mapped.rev = next_match_set_rev();
                    mapped
                }
                Some(_) | None => {
                    let (index, selector_hashes) = rule_cache::get_or_compile_rule_index(
                        self,
                        rule_selectors,
                        incoming_fp,
                        self.is_quirks(),
                    );
                    let mut hits = HashMap::new();
                    let mut pseudo_hits = HashMap::new();
                    let probe_ids = if isolate_outer_shadow && !index.has_part_rules {
                        self.descendants(self.document())
                    } else {
                        self.match_probe_all_ids()
                    };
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
                    let rev = next_match_set_rev();
                    self.set_match_cache(MatchCacheBox {
                        css_key: (css_key != 0).then_some(css_key),
                        rev,
                        selectors_fp: incoming_fp,
                        selector_hashes,
                        isolate_outer_shadow,
                        index,
                        sets: sets.clone(),
                    });
                    if trace {
                        let _ = std::io::Write::write_fmt(
                            &mut std::io::stderr(),
                            format_args!(
                                "[match-trace] FULL-BUILD key={css_key:#x} rules={} elements={}\n",
                                rule_selectors.len(),
                                sets.hits.values().map(Vec::len).sum::<usize>(),
                            ),
                        );
                    }
                    return (sets, 0, rev, 2);
                }
            }
        };
        let prev_rev = cache.rev;

        let rebuild = |tree: &Self, cache: MatchCacheBox| -> (Arc<RuleMatchSets>, u64, u64, u8) {
            #[cfg(test)]
            LAST_SYNC_AFFECTED.with(|c| c.set(None));
            #[cfg(test)]
            LAST_SYNC_SCOPED.with(|c| c.set(None));
            let mut hits = HashMap::new();
            let mut pseudo_hits = HashMap::new();
            let probe_ids = if isolate_outer_shadow && !cache.index.has_part_rules {
                tree.descendants(tree.document())
            } else {
                tree.match_probe_all_ids()
            };
            tree.probe_elements_into_scoped(
                &cache.index,
                probe_ids,
                isolate_outer_shadow,
                &mut hits,
                &mut pseudo_hits,
            );
            compact_hit_maps(&mut hits, &mut pseudo_hits);
            let sets = Arc::new(RuleMatchSets {
                hits,
                specificity: cache.index.specificity.clone(),
                pseudo_hits,
            });
            let rev = next_match_set_rev();
            tree.set_match_cache(MatchCacheBox {
                rev,
                sets: sets.clone(),
                ..cache
            });
            (sets, prev_rev, rev, 2)
        };

        if dirty.full || dirty.freed {
            if trace {
                eprintln!("[match-trace] REBUILD(dirty.full) key={css_key:#x}");
            }
            return rebuild(self, cache);
        }

        let slots = self.node_slot_count();
        // Fast gate: the stamp count is a lower bound on the candidate
        // count (every root contributes at least itself), so a mass
        // mutation (initial parse, big innerHTML) skips candidate
        // resolution entirely and rebuilds — the pre-incremental cost.
        let stamp_count = dirty.roots.len() + dirty.purge_roots.len();
        if stamp_count.saturating_mul(4) > slots {
            if trace {
                eprintln!(
                    "[match-trace] REBUILD(stamp-gate) key={css_key:#x} stamps={stamp_count} slots={slots}"
                );
            }
            return rebuild(self, cache);
        }

        // Pass 1 — element-scoped: inserted, moved, detached, and freed
        // subtrees. Use sparse FxHashSet tracking when `slots` is large relative
        // to `stamp_count` so a small dirty window in a high-water-mark arena
        // never allocates multi-MB dense `Vec<bool>` buffers.
        enum SlotSeen {
            Empty,
            Dense(Vec<bool>),
            Sparse(rustc_hash::FxHashSet<usize>),
        }
        impl SlotSeen {
            #[inline]
            fn insert(&mut self, i: usize, slots: usize) -> bool {
                if i >= slots {
                    return false;
                }
                match self {
                    Self::Empty => false,
                    Self::Dense(v) => {
                        if v[i] {
                            false
                        } else {
                            v[i] = true;
                            true
                        }
                    }
                    Self::Sparse(s) => s.insert(i),
                }
            }
            #[inline]
            fn contains(&self, i: usize, slots: usize) -> bool {
                if i >= slots {
                    return false;
                }
                match self {
                    Self::Empty => false,
                    Self::Dense(v) => v[i],
                    Self::Sparse(s) => s.contains(&i),
                }
            }
        }
        let mut purge_seen = SlotSeen::Empty;
        let mut purged_slots: Vec<usize> = Vec::new();
        let mut purge_count = 0usize;
        let mut attached: Vec<NodeId> = Vec::new();
        if stamp_count > 0 {
            let use_sparse = slots > 1024 && stamp_count.saturating_mul(16) < slots;
            purge_seen = if use_sparse {
                SlotSeen::Sparse(rustc_hash::FxHashSet::default())
            } else {
                SlotSeen::Dense(vec![false; slots])
            };
            let mut probe_seen = if use_sparse {
                SlotSeen::Sparse(rustc_hash::FxHashSet::default())
            } else {
                SlotSeen::Dense(vec![false; slots])
            };
            let is_live = |nid: NodeId| -> bool {
                let inner = self.borrow_inner();
                let i = nid.index();
                inner.generations.get(i).copied() == Some(nid.generation())
                    && inner.nodes.get(i).is_some_and(Option::is_some)
            };
            let mut mark_purge = |nid: NodeId| {
                let idx = nid.index();
                if purge_seen.insert(idx, slots) {
                    purge_count += 1;
                    purged_slots.push(idx);
                }
            };
            for root in dirty
                .roots
                .iter()
                .copied()
                .chain(dirty.purge_roots.iter().copied())
            {
                mark_purge(root);
                if !is_live(root) {
                    continue;
                }
                if probe_seen.insert(root.index(), slots) {
                    let root_attached = self.match_probe_attached(root);
                    if root_attached {
                        attached.push(root);
                    }
                    for d in self.descendants(root) {
                        mark_purge(d);
                        if probe_seen.insert(d.index(), slots) && root_attached {
                            attached.push(d);
                        }
                    }
                }
            }
        }
        // A mass mutation (initial parse, big innerHTML) costs more to
        // resolve than a full rebuild — same as the pre-incremental world.
        if purge_count * 4 > slots {
            if trace {
                eprintln!(
                    "[match-trace] REBUILD(candidate-gate) key={css_key:#x} candidates={purge_count} slots={slots}"
                );
            }
            return rebuild(self, cache);
        }

        // Pass 2 — rule-scoped: everything else a mutation can flip lives
        // OUTSIDE those subtrees only through a rule that depends on what
        // changed (see RuleDeps): the changed class tokens / ids /
        // attribute names, hover-focus state, sibling structure, or a
        // pseudo-class we do not scope. Those rules (usually a handful)
        // re-match inside the mutations' zone; every other rule's hits
        // outside the pass-1 subtrees cannot have moved.
        let idx = &cache.index;
        let has_attr_keys =
            !dirty.classes.is_empty() || !dirty.ids.is_empty() || !dirty.attrs.is_empty();
        let scoped_state = !dirty.state && !dirty.state_nodes.is_empty();
        let (affected, fired_subj, fired_desc, fired_sib) = collect_affected_rules(idx, &dirty);
        // Re-matching most of the sheet document-wide is a rebuild anyway.
        if affected.len() * 2 > idx.rules.len() {
            if trace {
                eprintln!(
                    "[match-trace] REBUILD(rule-gate) key={css_key:#x} affected={} rules={}",
                    affected.len(),
                    idx.rules.len()
                );
            }
            return rebuild(self, cache);
        }

        if purge_count == 0 && affected.is_empty() {
            if trace {
                eprintln!(
                    "[match-trace] INCREMENTAL key={css_key:#x} roots={} purge={} candidates=0 attached=0 affected-rules=0",
                    dirty.roots.len(),
                    dirty.purge_roots.len(),
                );
            }
            #[cfg(test)]
            LAST_SYNC_SCOPED.with(|c| c.set(None));
            #[cfg(test)]
            LAST_SYNC_AFFECTED.with(|c| c.set(Some(0)));
            let out = cache.sets.clone();
            let rev = cache.rev;
            self.set_match_cache(cache);
            return (out, prev_rev, rev, if remapped { 2 } else { 0 });
        }

        // The hit sets hand out and park behind a shared Arc: the style run
        // consumes its handle and drops it, so the unwrap below moves in
        // place — the clone-out this replaced was a per-sync cost the size
        // of the whole hit map, dwarfing the incremental work itself. A
        // caller that holds its handle across syncs pays one copy here,
        // exactly the old behavior.
        let mut sets = Arc::unwrap_or_clone(cache.sets);
        let cache_index = &cache.index;
        let mut emit_scoped = !remapped;

        // Purge every touched slot from the hit sets, then re-probe the
        // attached live nodes. Detached and freed slots stay purged, and
        // pure attr/state updates (`purge_count == 0`) skip scanning every
        // rule's hit vector altogether.
        if purge_count > 0 {
            if emit_scoped {
                on_patch(0, &purged_slots, &[], &[]);
            }
            let (min_p, max_p) = purged_slots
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
                rule_hits.retain(|&(i, _)| !purge_seen.contains(i, slots));
            }
        }
        if trace {
            eprintln!(
                "[match-trace] INCREMENTAL key={css_key:#x} roots={} purge={} candidates={purge_count} attached={} affected-rules={}",
                dirty.roots.len(),
                dirty.purge_roots.len(),
                attached.len(),
                affected.len()
            );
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
        if !affected.is_empty() {
            // The re-match stays inside the mutations' zone instead of the
            // whole document, with the zone shape chosen per rule by which
            // of its deps actually fired (see RuleDeps' side split):
            // subject-side only — the written elements; descendant-side or
            // a wild pseudo — the written elements' subtrees; structural or
            // sibling-side — the change parents' subtrees. Rules whose
            // matching crosses boundaries the zone walks cannot see (:has
            // matches elements other than the subject; slots, shadow, `&`),
            // and state/live windows, re-match document-wide, as does any
            // zone that grew to the document.
            #[derive(Clone, Copy)]
            enum ZoneMask<'a> {
                Dense(&'a [bool]),
                Sparse(&'a FxHashSet<usize>),
            }
            impl ZoneMask<'_> {
                #[inline]
                fn contains(self, i: usize) -> bool {
                    match self {
                        Self::Dense(v) => i < v.len() && v[i],
                        Self::Sparse(s) => s.contains(&i),
                    }
                }
            }
            #[allow(clippy::too_many_arguments)]
            fn reprobe_rules<F>(
                tree: &DomTree,
                cache_index: &RuleIndex,
                sets: &mut RuleMatchSets,
                rules: &[usize],
                document_wide: bool,
                zone_seen: ZoneMask<'_>,
                zone_ids: &[NodeId],
                isolate_outer_shadow: bool,
                emit_scoped: bool,
                on_patch: &mut F,
            ) where
                F: FnMut(u8, &[usize], &[usize], &[(usize, usize, u32)]),
            {
                if rules.is_empty() || (!document_wide && zone_ids.is_empty()) {
                    return;
                }
                if document_wide {
                    let active_state = active_tree_state(tree);
                    let mut live_req: Vec<(usize, u8)> = Vec::with_capacity(rules.len());
                    for &r in rules {
                        sets.hits.remove(&r);
                        sets.pseudo_hits.remove(&r);
                        let leader = cache_index.leader_of(r);
                        let req_state = cache_index
                            .rule_hashes
                            .get(leader)
                            .map_or(0, |rh| rh.rule_req_state);
                        if (req_state & !active_state) != 0 {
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
                    let budget = tree.node_slot_count().max(64) / 4;
                    let (anchored, rem_wide) = partition_anchored_state_rules(
                        tree,
                        &live_req,
                        &cache_index.rules,
                        None,
                        false,
                        budget,
                    );
                    for (bucket_rules, cands) in anchored {
                        if cands.is_empty() {
                            continue;
                        }
                        let mut sh = HashMap::new();
                        let mut sp = HashMap::new();
                        probe_rule_subset(
                            tree,
                            cache_index,
                            &bucket_rules,
                            &cands,
                            isolate_outer_shadow,
                            &mut sh,
                            &mut sp,
                        );
                        extend_rule_match_sets(sets, sh, sp);
                    }
                    if rem_wide.is_empty() {
                        return;
                    }
                    let mut sub_hits = HashMap::new();
                    let mut sub_pseudo = HashMap::new();
                    let sub = SubBuckets::build(cache_index, &rem_wide);
                    let probe_ids = if isolate_outer_shadow && !sub.has_part_rules {
                        tree.descendants(tree.document())
                    } else {
                        tree.match_probe_all_ids()
                    };
                    tree.probe_elements_into_view(
                        &sub.as_probe(cache_index),
                        probe_ids,
                        isolate_outer_shadow,
                        None,
                        &mut sub_hits,
                        &mut sub_pseudo,
                    );
                    extend_rule_match_sets(sets, sub_hits, sub_pseudo);
                    return;
                }
                let mut purged_slots: Vec<usize> = Vec::new();
                // Outside the zone the affected rules' hits cannot have
                // moved (that is the zone invariant) — keep them;
                // inside, purge and re-probe.
                let mut in_zone = |v: &mut Vec<(usize, u32)>| {
                    v.retain(|&(i, _)| {
                        if zone_seen.contains(i) {
                            if emit_scoped {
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
                if emit_scoped && !purged_slots.is_empty() {
                    purged_slots.sort_unstable();
                    purged_slots.dedup();
                    on_patch(1, rules, &purged_slots, &[]);
                }
                let mut sub_hits = HashMap::new();
                let mut sub_pseudo = HashMap::new();
                probe_rule_subset(
                    tree,
                    cache_index,
                    rules,
                    zone_ids,
                    isolate_outer_shadow,
                    &mut sub_hits,
                    &mut sub_pseudo,
                );
                if emit_scoped {
                    emit_scoped_hit_adds(&sub_hits, &sub_pseudo, on_patch);
                }
                extend_rule_match_sets(sets, sub_hits, sub_pseudo);
                // A cold build's hit vecs come in document order (the
                // probe walks the tree); the zone merge interleaves
                // survivors with zone-order hits. Same set, different
                // order — sort back.
                for r in rules {
                    if let Some(v) = sets.hits.get_mut(r) {
                        v.sort_unstable_by_key(|&(i, _)| i);
                    }
                    if let Some(s) = sets.pseudo_hits.get_mut(r) {
                        for v in s.iter_mut() {
                            v.sort_unstable_by_key(|&(i, _)| i);
                        }
                    }
                }
            }
            /// How far a zone reaches below its anchors — the per-rule
            /// choice is the whole point of the side split.
            #[derive(Clone, Copy, PartialEq)]
            enum ZoneReach {
                /// The anchors only: a subject-side dep flip lands on the
                /// written element itself.
                Anchors,
                /// Anchor plus its children: sibling-position rules
                /// (`:first-child`, `.a + .b` subjects) live here.
                Children,
                /// Anchor plus its subtree: descendant-side deps and
                /// sibling rules that continue downward.
                Subtree,
            }
            fn build_zone(
                tree: &DomTree,
                anchors: &HashSet<NodeId>,
                always_include: &HashSet<NodeId>,
                inv_filter: Option<&invalidation::InvalidationSet>,
                slots: usize,
                reach: ZoneReach,
            ) -> Option<(Vec<bool>, Vec<NodeId>)> {
                // The demotion gate is ids.len()*4 > slots: walking a huge
                // zone just to demote it afterwards wastes the walk, so the
                // budget comes in here — bail the moment it is crossed.
                let budget = slots / 4;
                let mut seen = vec![false; slots];
                let mut ids = Vec::new();
                let mark = |c: NodeId, seen: &mut Vec<bool>, ids: &mut Vec<NodeId>| {
                    if ids.len() > budget {
                        return;
                    }
                    if c.index() < seen.len() && !seen[c.index()] {
                        seen[c.index()] = true;
                        ids.push(c);
                    }
                };
                for &a in anchors {
                    // Attachment is inherited downward: a detached anchor's
                    // subtree is detached with it, so skip it wholesale —
                    // probing it would add hits a cold build
                    // (attached-only) never produces, while its stale hits
                    // already died in pass 1's purge.
                    if !tree.match_probe_attached(a) {
                        continue;
                    }
                    mark(a, &mut seen, &mut ids);
                    if ids.len() > budget {
                        return None;
                    }
                    match reach {
                        ZoneReach::Anchors => {}
                        ZoneReach::Children => {
                            let inner = tree.borrow_inner();
                            let mut child = inner
                                .nodes
                                .get(a.index())
                                .and_then(Option::as_ref)
                                .and_then(|n| n.first_child);
                            let mut steps = 0usize;
                            while let Some(c) = child {
                                steps += 1;
                                if steps > slots {
                                    break;
                                }
                                mark(c, &mut seen, &mut ids);
                                if ids.len() > budget {
                                    return None;
                                }
                                child = inner
                                    .nodes
                                    .get(c.index())
                                    .and_then(Option::as_ref)
                                    .and_then(|n| n.next_sibling);
                            }
                        }
                        ZoneReach::Subtree => {
                            let inner = tree.borrow_inner();
                            let mut stack: Vec<NodeId> = Vec::with_capacity(32);
                            let mut child = inner
                                .nodes
                                .get(a.index())
                                .and_then(Option::as_ref)
                                .and_then(|n| n.last_child);
                            let mut steps = 0usize;
                            while let Some(c) = child {
                                steps += 1;
                                if steps > slots {
                                    break;
                                }
                                stack.push(c);
                                child = inner
                                    .nodes
                                    .get(c.index())
                                    .and_then(Option::as_ref)
                                    .and_then(|n| n.prev_sibling);
                            }
                            let mut visited = 0usize;
                            while let Some(d) = stack.pop() {
                                visited += 1;
                                if visited > slots {
                                    break;
                                }
                                let Some(dn) = inner.nodes.get(d.index()).and_then(Option::as_ref)
                                else {
                                    continue;
                                };
                                let include = match inv_filter {
                                    Some(inv) => {
                                        always_include.contains(&d) || inv.matches_node(dn)
                                    }
                                    None => true,
                                };
                                if include {
                                    mark(d, &mut seen, &mut ids);
                                    if ids.len() > budget {
                                        return None;
                                    }
                                }
                                let mut c = dn.last_child;
                                let mut csteps = 0usize;
                                while let Some(cid) = c {
                                    csteps += 1;
                                    if csteps > slots {
                                        break;
                                    }
                                    stack.push(cid);
                                    c = inner
                                        .nodes
                                        .get(cid.index())
                                        .and_then(Option::as_ref)
                                        .and_then(|n| n.prev_sibling);
                                }
                            }
                        }
                    }
                }
                Some((seen, ids))
            }
            let routed = route_affected_rules(
                &cache_index.rules,
                &dirty,
                &affected,
                &fired_subj,
                &fired_desc,
                &fired_sib,
                has_attr_keys,
            );
            let mut wide = routed.wide;
            let mut elem = routed.elem;
            let mut subtree = routed.subtree;
            let mut parent = routed.parent;
            let mut parent_sub = routed.parent_sub;
            let state_zones = if scoped_state {
                resolve_state_buckets(
                    self,
                    &dirty.state_nodes,
                    None,
                    false,
                    slots / 4,
                    routed.state_buckets,
                    &mut wide,
                )
            } else {
                Vec::new()
            };
            // A zone is only built for the shapes that have rules waiting;
            // an overflowed zone demotes its rules to a document-wide re-match
            // while state/live-dependent rules were already routed to `wide`.
            let elem_forced_wide = dirty.elem_zone_full;
            let parent_forced_wide = dirty.parent_zone_full;
            let demote = |want_wide: bool,
                          anchors: &HashSet<NodeId>,
                          rules: &[usize],
                          reach: ZoneReach|
             -> (bool, Vec<bool>, Vec<NodeId>) {
                if want_wide || rules.is_empty() || anchors.is_empty() {
                    return (true, Vec::new(), Vec::new());
                }
                let inv_owned = (reach == ZoneReach::Subtree)
                    .then(|| cache_index.invalidation.union_for_rules(rules));
                let inv_ref = inv_owned.as_ref().filter(|set| !set.is_unrestricted());
                match build_zone(self, anchors, &dirty.elem_zones, inv_ref, slots, reach) {
                    Some((seen, ids)) => (false, seen, ids),
                    None => (true, Vec::new(), Vec::new()),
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
                emit_scoped = false;
            }
            #[cfg(test)]
            let scoped_rules = elem.len()
                + subtree.len()
                + parent.len()
                + parent_sub.len()
                + state_zones.iter().map(|(r, _, _)| r.len()).sum::<usize>();
            if std::env::var("DITING_ZONE_DEBUG").is_ok() {
                eprintln!(
                    "[zone-debug] affected={} wide={} elem={} ({} ids) subtree={} ({} ids) parent={} ({} ids) parent_sub={} ({} ids) elem_anchors={} parent_anchors={}",
                    affected.len(),
                    wide.len(),
                    elem.len(),
                    elem_ids.len(),
                    subtree.len(),
                    subtree_ids.len(),
                    parent.len(),
                    parent_ids.len(),
                    parent_sub.len(),
                    parent_sub_ids.len(),
                    dirty.elem_zones.len(),
                    dirty.parent_zones.len(),
                );
            }
            reprobe_rules(
                self,
                cache_index,
                &mut sets,
                &wide,
                true,
                ZoneMask::Dense(&[]),
                &[],
                isolate_outer_shadow,
                false,
                &mut on_patch,
            );
            for (rules, seen, ids) in &state_zones {
                reprobe_rules(
                    self,
                    cache_index,
                    &mut sets,
                    rules,
                    false,
                    ZoneMask::Sparse(seen),
                    ids,
                    isolate_outer_shadow,
                    emit_scoped,
                    &mut on_patch,
                );
            }
            reprobe_rules(
                self,
                cache_index,
                &mut sets,
                &elem,
                false,
                ZoneMask::Dense(&elem_seen),
                &elem_ids,
                isolate_outer_shadow,
                emit_scoped,
                &mut on_patch,
            );
            reprobe_rules(
                self,
                cache_index,
                &mut sets,
                &subtree,
                false,
                ZoneMask::Dense(&subtree_seen),
                &subtree_ids,
                isolate_outer_shadow,
                emit_scoped,
                &mut on_patch,
            );
            reprobe_rules(
                self,
                cache_index,
                &mut sets,
                &parent,
                false,
                ZoneMask::Dense(&parent_seen),
                &parent_ids,
                isolate_outer_shadow,
                emit_scoped,
                &mut on_patch,
            );
            reprobe_rules(
                self,
                cache_index,
                &mut sets,
                &parent_sub,
                false,
                ZoneMask::Dense(&parent_sub_seen),
                &parent_sub_ids,
                isolate_outer_shadow,
                emit_scoped,
                &mut on_patch,
            );
            #[cfg(test)]
            LAST_SYNC_SCOPED.with(|c| {
                c.set(if scoped_rules == 0 {
                    None
                } else {
                    Some(
                        elem_ids.len()
                            + subtree_ids.len()
                            + parent_ids.len()
                            + parent_sub_ids.len()
                            + state_zones
                                .iter()
                                .map(|(_, _, ids)| ids.len())
                                .sum::<usize>(),
                    )
                })
            });
        } else {
            #[cfg(test)]
            LAST_SYNC_SCOPED.with(|c| c.set(None));
        }
        // A fresh build only keys rules that matched at least one element;
        // drop the rule entries the purge emptied so the shapes stay
        // identical. When Pass 1 purged nothing, only `affected` rules can
        // have emptied.
        if purge_count > 0 {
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
        #[cfg(test)]
        LAST_SYNC_AFFECTED.with(|c| c.set(Some(affected.len())));
        let rev = next_match_set_rev();
        let out = Arc::new(sets);
        self.set_match_cache(MatchCacheBox {
            rev,
            sets: out.clone(),
            ..cache
        });
        (out, prev_rev, rev, if emit_scoped { 1 } else { 2 })
    }
}

#[cfg(test)]
thread_local! {
    /// Fresh-rule count of the last remap on this thread — test probe.
    pub(crate) static LAST_REMAP_FRESH: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// The last sync's path: `Some(affected rule count)` when it stayed
    /// incremental, `None` when it rebuilt — test probe.
    pub(crate) static LAST_SYNC_AFFECTED: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// The last sync's re-match domain: `Some(zone size)` when the
    /// affected rules re-matched inside the attr-write zone, `None` when
    /// document-wide or rebuilt — test probe.
    pub(crate) static LAST_SYNC_SCOPED: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

impl DomTree {
    /// Rebuild the persisted match state for a changed rule list without
    /// re-matching the unchanged rules. New rule `j` takes the hit sets of
    /// an old rule whose selector text is byte-equal (which old index, if
    /// several, does not matter: equal text, equal sets); rules with no
    /// such twin are probed against every attached element. The carried
    /// sets still describe the tree as of the last sync — the caller's
    /// dirty sync runs next, exactly as on an unchanged sheet.
    fn remap_match_cache(
        &self,
        old: MatchCacheBox,
        rule_selectors: &[&str],
        css_key: u64,
        trace: bool,
        skip_probe: bool,
        isolate_outer_shadow: bool,
    ) -> MatchCacheBox {
        let mut old_pos: HashMap<(u64, u64), usize> =
            HashMap::with_capacity(old.selector_hashes.len());
        for (i, &h) in old.selector_hashes.iter().enumerate() {
            old_pos.entry(h).or_insert(i);
        }
        let new_hashes = selector_hashes_box(rule_selectors);
        // Equal selector hash, equal compiled selector: only unseen texts
        // re-parse; carried rules stream transient RuleDeps directly into
        // RuleDepTablesBuilder without buffering Vec<RuleDeps>.
        let mut compiled: Vec<CompiledRule> = Vec::with_capacity(rule_selectors.len());
        let mut dep_builder = RuleDepTablesBuilder::default();
        for (ri, (sel, h)) in rule_selectors.iter().zip(new_hashes.iter()).enumerate() {
            match old_pos.get(h) {
                Some(&i) => {
                    let rule = old.index.rules[i].clone();
                    let deps = rule.extract_deps();
                    dep_builder.push(ri, deps, rule.dep_flags);
                    compiled.push(rule);
                }
                None => {
                    let (rule, deps) = if let Some(rewritten) =
                        super::selector_pseudo::rewrite_host_has_selector(sel)
                    {
                        compile_rule(&rewritten)
                    } else {
                        compile_rule(sel)
                    };
                    dep_builder.push(ri, deps, rule.dep_flags);
                    compiled.push(rule);
                }
            }
        }
        let index = self.assemble_index_core(compiled, dep_builder.finish(), rule_selectors);
        let mut hits = HashMap::new();
        let mut pseudo_hits = HashMap::new();
        let mut fresh: Vec<usize> = Vec::new();
        for (j, h) in new_hashes.iter().enumerate() {
            match old_pos.get(h) {
                Some(&i) => {
                    if !skip_probe {
                        if let Some(h) = old.sets.hits.get(&i) {
                            hits.insert(j, h.clone());
                        }
                        if let Some(p) = old.sets.pseudo_hits.get(&i) {
                            pseudo_hits.insert(j, p.clone());
                        }
                    }
                }
                None => fresh.push(j),
            }
        }
        let fresh_count = fresh.len();
        if fresh_count > 0 && !skip_probe {
            // A sub-index of just the fresh rules borrowing `index.rules` /
            // `index.rule_hashes`: probing the full index and filtering would
            // still gather every bucket's candidates (thousands of `... span`
            // rules per span on atomic sheets).
            let sub = SubBuckets::build(&index, &fresh);
            let mut sub_hits = HashMap::new();
            let mut sub_pseudo = HashMap::new();
            let probe_ids = if isolate_outer_shadow && !sub.has_part_rules {
                self.descendants(self.document())
            } else {
                self.match_probe_all_ids()
            };
            self.probe_elements_into_view(
                &sub.as_probe(&index),
                probe_ids,
                isolate_outer_shadow,
                None,
                &mut sub_hits,
                &mut sub_pseudo,
            );
            hits.extend(sub_hits);
            pseudo_hits.extend(sub_pseudo);
        }
        #[cfg(test)]
        LAST_REMAP_FRESH.with(|c| c.set(Some(fresh_count)));
        if trace {
            eprintln!(
                "[match-trace] REMAP key={css_key:#x} rules {}->{} fresh={fresh_count}",
                old.selector_hashes.len(),
                rule_selectors.len()
            );
        }
        MatchCacheBox {
            css_key: (css_key != 0).then_some(css_key),
            rev: next_match_set_rev(),
            selectors_fp: selectors_fingerprint(rule_selectors),
            selector_hashes: Arc::from(new_hashes),
            isolate_outer_shadow,
            sets: Arc::new(RuleMatchSets {
                hits,
                specificity: index.specificity.clone(),
                pseudo_hits,
            }),
            index: Arc::new(index),
        }
    }
}

/// The persisted match state for [`DomTree::rule_match_sets_incremental`]:
/// the compiled index and the live hit sets for `selectors_fp`, valid as long
/// as every tree mutation since the last sync carried a [`MatchDirty`]
/// stamp.
pub(crate) struct MatchCacheBox {
    /// Non-zero stylesheet hash that validated `selectors_fp` on the previous sync.
    pub(super) css_key: Option<u64>,
    /// Monotonic revision bumped whenever `sets` changes, unchanged on 0-dirty hits.
    pub(super) rev: u64,
    /// Deterministic 128-bit fingerprint `(count, h1, h2)` of the selector
    /// texts `index` was compiled from (with per-selector length separators).
    selectors_fp: (usize, u64, u64),
    /// Per-rule 128-bit hashes aligned with `index.rules` for `remap_match_cache`,
    /// avoiding 20k+ heap `String` clones per cached DOM.
    selector_hashes: Arc<[(u64, u64)]>,
    isolate_outer_shadow: bool,
    index: Arc<RuleIndex>,
    /// Shared with the handle the last sync handed out: when the caller
    /// drops its handle before the next sync (the style run's shape), the
    /// sync moves the sets in place instead of copying the whole hit map.
    sets: Arc<RuleMatchSets>,
}

impl MatchCacheBox {
    /// True if writing a plain (non-`class`, non-`id`, non-prefixed)
    /// ASCII-lowercase attribute `attr_lower` could flip ANY selector in this
    /// cache's compiled [`RuleIndex`].
    #[inline]
    pub(crate) fn tracks_plain_attr(&self, attr_lower: &str, is_pseudo_attr: bool) -> bool {
        let deps = &self.index.deps;
        if is_pseudo_attr && !deps.wild_rules.is_empty() {
            return true;
        }
        if !deps.zone_unsafe_rules.is_empty()
            && !deps.wild_rules.is_empty()
            && deps
                .zone_unsafe_rules
                .iter()
                .any(|&r| self.index.rules[r as usize].dep_flags.wild())
        {
            return true;
        }
        (!deps.dep_attr.is_empty() && deps.dep_attr.contains_key(attr_lower))
            || (!deps.dep_attr_desc.is_empty() && deps.dep_attr_desc.contains_key(attr_lower))
            || (!deps.dep_attr_sib.is_empty() && deps.dep_attr_sib.contains_key(attr_lower))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree_sink::parse_html;

    #[test]
    fn rule_index_uses_compact_u32_buckets_and_shrinks() {
        let tree = parse_html(
            r#"<!DOCTYPE html><html><body>
                <div id="hero" class="card active" data-x="1"><span>hi</span></div>
            </body></html>"#,
        );
        let sels = ["#hero", ".card", "[data-x]", "span", "*", ".active span"];
        let idx = tree.compile_rule_index(&sels);
        assert_eq!(std::mem::size_of_val(&idx.buckets.by_id["hero"][0]), 4);
        assert_eq!(idx.buckets.by_id["hero"].as_slice(), &[0u32]);
        assert_eq!(
            idx.buckets.by_id["hero"].capacity(),
            idx.buckets.by_id["hero"].len()
        );
        assert_eq!(idx.buckets.by_class["card"].as_slice(), &[1u32]);
        assert_eq!(
            idx.buckets.by_class["card"].capacity(),
            idx.buckets.by_class["card"].len()
        );
        assert_eq!(idx.buckets.by_attr["data-x"].as_slice(), &[2u32]);
        assert_eq!(idx.buckets.by_tag["span"].as_slice(), &[3u32, 5u32]);
        assert_eq!(idx.buckets.unkeyed.as_slice(), &[4u32]);
        assert_eq!(idx.buckets.unkeyed.capacity(), idx.buckets.unkeyed.len());
        assert_eq!(idx.deps.dep_class_desc["active"].as_ref(), &[5u32]);

        let sets = tree.rule_match_sets(&sels);
        for (ri, sel) in sels.iter().enumerate() {
            assert!(
                sets.hits.contains_key(&ri),
                "expected compact u32 index to match rule {ri} ({sel})",
            );
        }
    }

    #[test]
    fn match_cache_fingerprint_hit_miss_and_collision_separation() {
        assert_ne!(
            selectors_fingerprint(&["ab", "c"]),
            selectors_fingerprint(&["a", "bc"]),
            "per-selector length separator must distinguish concatenation collisions"
        );
        assert_ne!(
            selectors_fingerprint(&[".a", ".b"]),
            selectors_fingerprint(&[".b", ".a"]),
            "fingerprint must be order-sensitive"
        );
        assert_ne!(selectors_fingerprint(&[""]), selectors_fingerprint(&[]));
        assert_ne!(
            selectors_fingerprint(&["", ""]),
            selectors_fingerprint(&[""])
        );
        assert_eq!(
            selectors_fingerprint(&[".a", ".b"]),
            selectors_fingerprint(&[".a", ".b"])
        );

        let tree = parse_html(
            r#"<!DOCTYPE html><html><body>
                <div class="a"></div><div class="b"></div><div class="c"></div>
            </body></html>"#,
        );
        let initial = [".a", ".b"];
        let s1 = tree.rule_match_sets_incremental(&initial, 1);
        assert_eq!(*s1, tree.rule_match_sets(&initial));

        // Cache hit: same selectors reuse index without remapping.
        LAST_REMAP_FRESH.with(|c| c.set(None));
        LAST_SYNC_AFFECTED.with(|c| c.set(None));
        let s2 = tree.rule_match_sets_incremental(&initial, 2);
        assert_eq!(LAST_REMAP_FRESH.with(|c| c.get()), None);
        assert_eq!(LAST_SYNC_AFFECTED.with(|c| c.get()), Some(0));
        assert_eq!(*s2, tree.rule_match_sets(&initial));

        // Cache miss: changing one selector remaps only the unseen rule.
        let updated = [".a", ".c"];
        LAST_REMAP_FRESH.with(|c| c.set(None));
        let s3 = tree.rule_match_sets_incremental(&updated, 3);
        assert_eq!(LAST_REMAP_FRESH.with(|c| c.get()), Some(1));
        assert_eq!(*s3, tree.rule_match_sets(&updated));
    }

    #[test]
    fn compiled_rule_is_compact_and_extract_deps_preserves_invalidation() {
        use super::super::rule_deps::RuleDepFlags;

        // Stripping the 9-Vec<String> RuleDeps (~224 B + heap) and Vec<Option<RuleKey>>
        // shrinks CompiledRule from ~288-312 B down to <= 64 B (guarded at <= 128 B).
        assert!(
            std::mem::size_of::<CompiledRule>() <= 128,
            "CompiledRule grew past 128 B cap: {} B",
            std::mem::size_of::<CompiledRule>()
        );
        assert_eq!(std::mem::size_of::<RuleDepFlags>(), 1);

        // Verify compile_rule(sel).1 == rule.extract_deps() across every
        // invalidation flag and edge case (plain, descendant, sibling+descendant,
        // :has, :dir, :hover, ::before/::after, unboxed ::placeholder, invalid).
        let cases = [
            ".card",
            "#hero .item[data-k='1']",
            ".a + .b .c",
            "section:has(.mark) span",
            "div:dir(rtl)",
            "a:hover::before, a:focus::after",
            "input::placeholder",
            "dialog::backdrop, ::-webkit-scrollbar",
            ".trailing-comma, ",
            "",
        ];
        for sel in cases {
            let (rule, direct_deps) = compile_rule(sel);
            let extracted = rule.extract_deps();
            assert_eq!(
                extracted, direct_deps,
                "extract_deps() drifted from compile_rule() on selector {sel:?}"
            );
            assert_eq!(
                RuleDepFlags::from_deps(&extracted),
                rule.dep_flags,
                "RuleDepFlags drifted on selector {sel:?}"
            );
        }

        // Verify remap_match_cache rebuilds full dep tables from cached
        // CompiledRules (zero lost invalidation on subsequent DOM mutations).
        let tree = parse_html(
            r#"<!DOCTYPE html><html><body>
                <div id="wrap" class="a"><span class="sib"></span><div class="b"><em class="c">x</em></div></div>
            </body></html>"#,
        );
        let initial = [".a .c", ".sib + .b .c", "div:has(.c)"];
        let s1 = tree.rule_match_sets_incremental(&initial, 10);
        assert_eq!(*s1, tree.rule_match_sets(&initial));

        // Insert a new rule -> triggers remap_match_cache carrying all 3 old rules.
        let remapped = [".a .c", ".sib + .b .c", "div:has(.c)", ".added"];
        let s2 = tree.rule_match_sets_incremental(&remapped, 11);
        assert_eq!(*s2, tree.rule_match_sets(&remapped));

        // Mutate descendant & sibling classes after remap; incremental sync must
        // match a fresh full build bit-for-bit.
        let wrap = tree.get_element_by_id("wrap").unwrap();
        tree.set_attribute_noted(wrap, "class", "off");
        let s3 = tree.rule_match_sets_incremental(&remapped, 11);
        assert_eq!(*s3, tree.rule_match_sets(&remapped));
        assert!(!s3.hits.contains_key(&0), ".a .c must clear after remap");
    }

    #[test]
    fn freed_nodes_and_same_window_slot_reuse_stay_incremental_and_exact() {
        use crate::tree::{Attribute, NodeData, ShadowRootMode};
        use diting_html5ever::{LocalName, Namespace, QualName, ns};

        let mut pad = String::new();
        for i in 0..80 {
            pad.push_str(&format!("<p class=\"pad\">p{i}</p>"));
        }
        let tree = parse_html(&format!(
            r#"<!DOCTYPE html><html><body>
                <div id="box">
                    <div id="rm" class="old"><span class="child">c</span></div>
                    <div id="sib" class="after">s</div>
                    <div id="attr-victim" class="hot"></div>
                    <x-card id="host"></x-card>
                </div>
                {pad}
            </body></html>"#
        ));
        let host = tree.get_element_by_id("host").unwrap();
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let mk_el = |tag: &str, attrs: &[(&str, &str)]| NodeData::Element {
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
        };
        let shadow_inner = tree.new_node(mk_el("span", &[("class", "old"), ("part", "lbl")]));
        tree.append_child(sr, shadow_inner);

        let sels = [
            ".old",
            ".child",
            ".old + .after",
            ".hot",
            ".fresh",
            ".hot.m1",
            ".hot.m2",
            ".hot.m3",
            ".hot.m4",
            ".hot.m5",
            ".hot.m6",
            ".pad",
            "div:has(.child)",
            "x-card::part(lbl)",
            ".u0",
            ".u1",
            ".u2",
            ".u3",
            ".u4",
            ".u5",
            ".u6",
            ".u7",
            ".u8",
            ".u9",
        ];

        // Prime incremental cache.
        let s0 = tree.rule_match_sets_incremental(&sels, 1);
        assert_eq!(*s0, tree.rule_match_sets(&sels));

        // 1. Freeing a subtree stays incremental (no full rebuild) and purges
        //    both root and descendant stale hits bit-for-bit.
        let rm = tree.get_element_by_id("rm").unwrap();
        let rm_slot = rm.index();
        tree.remove(rm);
        LAST_SYNC_AFFECTED.with(|c| c.set(None));
        let s1 = tree.rule_match_sets_incremental(&sels, 1);
        assert!(
            LAST_SYNC_AFFECTED.with(|c| c.get()).is_some(),
            "removing a small subtree must stay incremental instead of rebuilding"
        );
        assert_eq!(*s1, tree.rule_match_sets(&sels));

        // 2. Same-window attr edit + remove + slot recycle + insert: stale
        //    anchor in elem_zones must not corrupt or mask the new live node
        //    occupying the recycled slot.
        let box_el = tree.get_element_by_id("box").unwrap();
        let victim = tree.get_element_by_id("attr-victim").unwrap();
        tree.set_attribute_noted(victim, "class", "hot m1");
        tree.remove(victim);
        let recycled = tree.new_node(mk_el("div", &[("class", "fresh")]));
        let recycled_slot = recycled.index();
        assert!(
            recycled_slot == victim.index() || recycled_slot == rm_slot,
            "new allocation should recycle a freed slot"
        );
        tree.append_child(box_el, recycled);
        LAST_SYNC_AFFECTED.with(|c| c.set(None));
        let s2 = tree.rule_match_sets_incremental(&sels, 1);
        assert!(
            LAST_SYNC_AFFECTED.with(|c| c.get()).is_some(),
            "same-window remove+recycle must stay incremental"
        );
        assert_eq!(*s2, tree.rule_match_sets(&sels));

        // 3. Same-window insert -> remove -> recycle -> insert (stale gen in
        //    dirty.roots before live gen at the same slot).
        let temp = tree.new_node(mk_el("div", &[("class", "old")]));
        tree.append_child(box_el, temp);
        let temp_slot = temp.index();
        tree.remove(temp);
        let replacement = tree.new_node(mk_el("div", &[("class", "fresh")]));
        assert_eq!(replacement.index(), temp_slot);
        tree.append_child(box_el, replacement);
        LAST_SYNC_AFFECTED.with(|c| c.set(None));
        let s3 = tree.rule_match_sets_incremental(&sels, 1);
        assert!(LAST_SYNC_AFFECTED.with(|c| c.get()).is_some());
        assert_eq!(*s3, tree.rule_match_sets(&sels));

        // 4. Pure single-element class toggle triggers small-zone direct probe
        //    with zero Pass-1 purge, and an idle sync takes the O(1) no-op path.
        tree.set_attribute_noted(recycled, "class", "hot m2");
        let s4 = tree.rule_match_sets_incremental(&sels, 1);
        assert!(LAST_SYNC_AFFECTED.with(|c| c.get()).is_some());
        assert_eq!(*s4, tree.rule_match_sets(&sels));

        let s4_idle = tree.rule_match_sets_incremental(&sels, 1);
        assert_eq!(LAST_SYNC_AFFECTED.with(|c| c.get()), Some(0));
        assert_eq!(*s4_idle, tree.rule_match_sets(&sels));

        // 5. Removing a shadow host purges its shadow descendants incrementally.
        tree.remove(host);
        LAST_SYNC_AFFECTED.with(|c| c.set(None));
        let s5 = tree.rule_match_sets_incremental(&sels, 1);
        assert!(LAST_SYNC_AFFECTED.with(|c| c.get()).is_some());
        assert_eq!(*s5, tree.rule_match_sets(&sels));
        assert!(
            !s5.hits.contains_key(&0),
            "shadow descendant's `.old` hit must be purged when host is removed"
        );
    }

    #[test]
    fn duplicate_rules_fast_single_compound_and_state_mask_parity() {
        let html = r#"<!doctype html><html><body>
            <div id="hero" dir="ltr" class="wrap">
                <span class="dup a b" data-id="1">one</span>
                <span class="dup a" data-id="2">two</span>
                <input class="chk" type="checkbox">
                <button class="btn always">Go</button>
                <svg viewBox="0 0 10 10"><linearGradient class="dup"></linearGradient></svg>
            </div>
        </body></html>"#;
        let tree = parse_html(html);
        let sels = [
            ".dup",
            ".dup",
            ".dup",
            ".dup::before",
            ".dup::before",
            r#"[dir="ltr"] .dup"#,
            r#"[dir="ltr"] .dup"#,
            "*",
            "span",
            "linearGradient",
            "lineargradient",
            ".a.b",
            "span.a",
            "#hero",
            "[data-id]",
            r#"[data-id="1"]"#,
            r#"[type="CHECKBOX"]"#,
            ".a, .btn",
            ".btn:hover",
            ".btn:active",
            ".btn:focus",
            ".btn:focus-within",
            ".btn:focus-visible",
            ".btn:not(:hover)",
            ".btn:hover, .btn.always",
            ".wrap:hover .dup",
        ];

        let verify_all = |label: &str| {
            let cold = tree.rule_match_sets(&sels);
            let inc = tree.rule_match_sets_incremental(&sels, 77);
            assert_eq!(*inc, cold, "inc != cold at {label}");
            for (ri, &sel) in sels.iter().enumerate() {
                if sel.contains("::before") {
                    continue;
                }
                let mut expected: Vec<usize> = tree
                    .descendants(tree.document())
                    .into_iter()
                    .filter(|&nid| tree.matches_selector(nid, sel).unwrap_or(false))
                    .map(|nid| nid.index())
                    .collect();
                expected.sort_unstable();
                let got: Vec<usize> = cold
                    .hits
                    .get(&ri)
                    .map(|v| v.iter().map(|&(i, _)| i).collect())
                    .unwrap_or_default();
                assert_eq!(got, expected, "rule {ri} ({sel}) mismatch at {label}");
            }
            assert_eq!(cold.hits.get(&0), cold.hits.get(&1));
            assert_eq!(cold.hits.get(&0), cold.hits.get(&2));
            assert_eq!(cold.pseudo_hits.get(&3), cold.pseudo_hits.get(&4));
            assert_eq!(cold.hits.get(&5), cold.hits.get(&6));
        };

        verify_all("idle");

        let btn = tree.query_selector(".btn").unwrap().unwrap();
        tree.set_hovered_node(Some(btn));
        verify_all("hovered btn");

        tree.set_active_node(Some(btn));
        tree.set_focused_node(Some(btn));
        verify_all("active+focused btn");

        tree.set_hovered_node(None);
        tree.set_active_node(None);
        tree.set_focused_node(None);
        let sp = tree
            .query_selector(r#"span[data-id="2"]"#)
            .unwrap()
            .unwrap();
        tree.set_attribute_noted(sp, "class", "dup a b");
        verify_all("cleared states + class write");

        let host = tree.get_element_by_id("hero").unwrap();
        let sr = tree
            .attach_shadow_root(host, crate::tree::ShadowRootMode::Open)
            .unwrap();
        let inner_el = tree.new_node(crate::tree::NodeData::Element {
            name: diting_html5ever::QualName::new(
                None,
                diting_html5ever::ns!(html),
                diting_html5ever::LocalName::from("p"),
            ),
            attrs: vec![crate::tree::Attribute {
                name: diting_html5ever::QualName::new(
                    None,
                    diting_html5ever::Namespace::default(),
                    diting_html5ever::LocalName::from("class"),
                ),
                value: "sh".to_string(),
            }],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        tree.append_child(sr, inner_el);
        let sh_sets = tree.rule_match_sets_for_shadow_roots(&[sr], &[".sh", ".sh", ".sh::before"]);
        assert_eq!(sh_sets.hits.get(&0), sh_sets.hits.get(&1));
        assert_eq!(sh_sets.hits.get(&0).map(|v| v[0].0), Some(inner_el.index()));
    }
}
