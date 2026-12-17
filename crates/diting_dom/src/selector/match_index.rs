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

use diting_selectors::context::QuirksMode;
use diting_selectors::matching::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags,
};
use diting_selectors::parser::{AncestorHashes, SelectorList};
use diting_selectors::Element as _;

use super::bloom::AncestorBloom;
use super::rule_compile::{
    compile_rule, compile_rule_for_probe, selector_crosses_shadow, selector_has_part, CompiledRule,
    RuleKey,
};
use super::rule_deps::{RuleDepTables, RuleDepTablesBuilder};
use super::{DitingSelector, DomElement};
use crate::tree::{DomTree, NodeId};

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

fn insert_bucket(map: &mut HashMap<String, Vec<u32>>, key: &str, ri_u32: u32) {
    if let Some(v) = map.get_mut(key) {
        if v.last() != Some(&ri_u32) {
            v.push(ri_u32);
        }
    } else {
        map.insert(key.to_string(), vec![ri_u32]);
    }
}

fn compact_buckets(map: &mut HashMap<String, Vec<u32>>) {
    for v in map.values_mut() {
        // Buckets are populated in non-decreasing rule order; deduplicating
        // once here guarantees strictly ascending unique entries per bucket.
        v.dedup();
        v.shrink_to_fit();
    }
    map.shrink_to_fit();
}

fn compact_hit_maps(
    hits: &mut HashMap<usize, Vec<(usize, u32)>>,
    pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
) {
    for v in hits.values_mut() {
        v.shrink_to_fit();
    }
    hits.shrink_to_fit();
    for slots in pseudo_hits.values_mut() {
        for v in slots.iter_mut() {
            v.shrink_to_fit();
        }
    }
    pseudo_hits.shrink_to_fit();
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
    /// descendants of `roots`. The document-rooted probe never reaches an
    /// orphan tree, so reusing it there would silently match no rule.
    pub fn rule_match_sets_within(
        &self,
        rule_selectors: &[&str],
        roots: &[NodeId],
    ) -> RuleMatchSets {
        let mut probe_ids: Vec<NodeId> = Vec::new();
        for root in roots {
            if self.with_node(*root, |n| n.is_element()).unwrap_or(false) {
                probe_ids.push(*root);
                if let Some(sr) = self.shadow_root(*root) {
                    probe_ids.extend(self.descendants(sr));
                }
            }
            let desc = self.descendants(*root);
            for &nid in &desc {
                if let Some(sr) = self.shadow_root(nid) {
                    probe_ids.extend(self.descendants(sr));
                }
            }
            probe_ids.extend(desc);
        }
        self.rule_match_sets_probing(rule_selectors, probe_ids)
    }

    fn rule_match_sets_probing(
        &self,
        rule_selectors: &[&str],
        probe_ids: Vec<NodeId>,
    ) -> RuleMatchSets {
        // One-shot full probe never consults invalidation dep tables, so skip
        // RuleDeps / RuleDepTables allocation entirely.
        let rules: Vec<CompiledRule> = rule_selectors
            .iter()
            .map(|s| {
                if let Some(rewritten) = super::selector_pseudo::rewrite_host_has_selector(s) {
                    compile_rule_for_probe(&rewritten)
                } else {
                    compile_rule_for_probe(s)
                }
            })
            .collect();
        let index = self.assemble_sub_index(rules);
        let mut hits = HashMap::new();
        let mut pseudo_hits = HashMap::new();
        self.probe_elements_into(&index, probe_ids, &mut hits, &mut pseudo_hits);
        RuleMatchSets {
            hits,
            specificity: index.specificity,
            pseudo_hits,
        }
    }

    /// Selector-side compilation shared by the full and incremental faces:
    /// parsed selector lists, specificities, pseudo routing, and the
    /// rightmost-compound buckets. Cheap to rebuild (one parse per rule) but
    /// far from free on real sheets (~7ms for 1.7MB), so the incremental
    /// path parks the compact `u32` index in [`MatchCacheBox`] with selector
    /// fingerprints — and a changed rule list re-parses only unseen selectors.
    pub(super) fn compile_rule_index(&self, rule_selectors: &[&str]) -> RuleIndex {
        let mut rules = Vec::with_capacity(rule_selectors.len());
        let mut dep_builder = RuleDepTablesBuilder::default();
        for (ri, s) in rule_selectors.iter().enumerate() {
            let (rule, deps) =
                if let Some(rewritten) = super::selector_pseudo::rewrite_host_has_selector(s) {
                    compile_rule(&rewritten)
                } else {
                    compile_rule(s)
                };
            dep_builder.push(ri, deps, rule.dep_flags);
            rules.push(rule);
        }
        self.assemble_index_core(rules, dep_builder.finish())
    }

    /// Build a lightweight probe-only [`RuleIndex`] (buckets, ancestor hashes,
    /// specificity) skipping all 9 invalidation `dep_*` HashMaps. Used by
    /// one-shot `rule_match_sets`, `reprobe_rules`, and `remap_match_cache`'s
    /// fresh-rule sub-probe.
    fn assemble_sub_index(&self, rules: Vec<CompiledRule>) -> RuleIndex {
        self.assemble_index_core(rules, RuleDepTables::default())
    }

    /// Build the buckets and ancestor hashes over per-rule compiled selectors.
    /// Quirks enters only here (both spellings bucketed), so a
    /// [`CompiledRule`] is reusable across a quirks flip.
    fn assemble_index_core(&self, mut rules: Vec<CompiledRule>, deps: RuleDepTables) -> RuleIndex {
        let mut by_id: HashMap<String, Vec<u32>> = HashMap::new();
        let mut by_class: HashMap<String, Vec<u32>> = HashMap::new();
        let mut by_attr: HashMap<String, Vec<u32>> = HashMap::new();
        let mut by_tag: HashMap<String, Vec<u32>> = HashMap::new();
        // Rules where no sub-selector has an id/class/tag key (universal,
        // attr-only, pseudo-only compounds) stay candidates for every
        // element.
        let mut unkeyed: Vec<u32> = Vec::new();
        // In quirks mode class/id matching is ASCII-case-insensitive, so a
        // probe must reach rules keyed in the other case: bucket and probe
        // both spellings there. Over-bucketing is always safe (the matcher
        // has the final word); a bucket the probe cannot reach never is.
        let quirks_mode = self.selector_quirks_mode();
        let quirks = quirks_mode == QuirksMode::Quirks;
        for (ri, rule) in rules.iter().enumerate() {
            let ri_u32 = u32::try_from(ri).expect("CSS rule index exceeds u32::MAX");
            let mut bucketed = false;
            let mut has_any_sel = false;
            let mut has_unkeyed = false;
            rule.for_each_rightmost_key(|key| {
                has_any_sel = true;
                match key {
                    Some(RuleKey::Id(id)) => {
                        insert_bucket(&mut by_id, id, ri_u32);
                        if quirks && id.bytes().any(|b| b.is_ascii_uppercase()) {
                            insert_bucket(&mut by_id, &id.to_ascii_lowercase(), ri_u32);
                        }
                        bucketed = true;
                    }
                    Some(RuleKey::Class(class)) => {
                        insert_bucket(&mut by_class, class, ri_u32);
                        if quirks && class.bytes().any(|b| b.is_ascii_uppercase()) {
                            insert_bucket(&mut by_class, &class.to_ascii_lowercase(), ri_u32);
                        }
                        bucketed = true;
                    }
                    Some(RuleKey::Attr(attr)) => {
                        insert_bucket(&mut by_attr, attr.as_ref(), ri_u32);
                        bucketed = true;
                    }
                    Some(RuleKey::Tag(tag)) => {
                        insert_bucket(&mut by_tag, tag, ri_u32);
                        bucketed = true;
                    }
                    None => {
                        has_unkeyed = true;
                    }
                }
            });
            if !has_any_sel || has_unkeyed || !bucketed {
                unkeyed.push(ri_u32);
            }
        }
        compact_buckets(&mut by_id);
        compact_buckets(&mut by_class);
        compact_buckets(&mut by_attr);
        compact_buckets(&mut by_tag);
        unkeyed.dedup();
        unkeyed.shrink_to_fit();
        let hashes_for = |list: Option<&SelectorList<DitingSelector>>| -> Vec<AncestorHashes> {
            list.map(|l| {
                l.slice()
                    .iter()
                    .map(|s| AncestorHashes::new(s, quirks_mode))
                    .collect()
            })
            .unwrap_or_default()
        };
        let mut rule_hashes: Vec<RuleAncestorHashes> = rules
            .iter()
            .map(|r| RuleAncestorHashes {
                plain: hashes_for(r.plain.as_ref()),
                before: hashes_for(r.routing.as_ref().and_then(|rt| rt.before.as_ref())),
                after: hashes_for(r.routing.as_ref().and_then(|rt| rt.after.as_ref())),
            })
            .collect();
        let has_part_rules = rules.iter().any(|r| {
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
        });
        let mut specificity: Vec<Option<u32>> = rules.iter().map(|r| r.specificity).collect();
        rules.shrink_to_fit();
        rule_hashes.shrink_to_fit();
        specificity.shrink_to_fit();
        RuleIndex {
            specificity,
            rules,
            rule_hashes,
            by_id,
            by_class,
            by_attr,
            by_tag,
            unkeyed,
            quirks,
            has_part_rules,
            deps,
        }
    }

    /// Probe elements against the compiled index, appending matches to the
    /// (possibly pre-populated, possibly purge-filtered) hit maps. Shared by
    /// the full build and the incremental sync so the two cannot drift.
    fn probe_elements_into(
        &self,
        index: &RuleIndex,
        probe_ids: impl IntoIterator<Item = NodeId>,
        hits: &mut HashMap<usize, Vec<(usize, u32)>>,
        pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
    ) {
        self.probe_elements_into_scoped(index, probe_ids, false, hits, pseudo_hits);
    }

    pub(super) fn probe_elements_into_scoped(
        &self,
        index: &RuleIndex,
        probe_ids: impl IntoIterator<Item = NodeId>,
        isolate_outer_shadow: bool,
        hits: &mut HashMap<usize, Vec<(usize, u32)>>,
        pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
    ) {
        let quirks_mode = self.selector_quirks_mode();
        let mut caches = diting_selectors::context::SelectorCaches::default();
        let mut anc_bloom = AncestorBloom::new();
        let mut candidates: Vec<usize> = Vec::new();
        for desc_id in probe_ids {
            if isolate_outer_shadow
                && !index.has_part_rules
                && DomElement::new(self, desc_id)
                    .containing_shadow_host()
                    .is_some()
            {
                continue;
            }
            candidates.clear();
            let mut need_sort = false;
            let raw_parent = self.with_node(desc_id, |n| {
                let name = n.as_element()?;
                if !index.unkeyed.is_empty() {
                    candidates.extend(index.unkeyed.iter().map(|&r| r as usize));
                }
                let mut probe = |bucket: &HashMap<String, Vec<u32>>, key: &str| {
                    if let Some(rules) = bucket.get(key) {
                        if !rules.is_empty() {
                            if !need_sort {
                                if let Some(&last) = candidates.last() {
                                    if (rules[0] as usize) <= last {
                                        need_sort = true;
                                    }
                                }
                            }
                            candidates.extend(rules.iter().map(|&r| r as usize));
                        }
                    }
                };
                // Tag selectors bucket under the parser's lower_name; HTML tags
                // are already lowercase, so avoid allocating unless uppercase
                // bytes appear (e.g. foreign SVG camelCase tags).
                let local = name.local.as_str();
                if local.bytes().any(|b| b.is_ascii_uppercase()) {
                    probe(&index.by_tag, &local.to_ascii_lowercase());
                } else {
                    probe(&index.by_tag, local);
                }
                if !index.by_attr.is_empty() {
                    if let Some(attrs) = n.attrs() {
                        for attr in attrs {
                            let aname = attr.name.local.as_str();
                            if aname.bytes().any(|b| b.is_ascii_uppercase()) {
                                probe(&index.by_attr, &aname.to_ascii_lowercase());
                            } else {
                                probe(&index.by_attr, aname);
                            }
                        }
                    }
                }
                if let Some(id) = n.get_attribute("id") {
                    probe(&index.by_id, id);
                    if index.quirks {
                        probe(&index.by_id, &id.to_ascii_lowercase());
                    }
                }
                if let Some(class) = n.get_attribute("class") {
                    // ASCII whitespace only, same as has_class (takumi #2400).
                    for c in class.split_ascii_whitespace() {
                        probe(&index.by_class, c);
                        if index.quirks {
                            probe(&index.by_class, &c.to_ascii_lowercase());
                        }
                    }
                }
                Some(n.parent)
            });
            let Some(Some(raw_parent)) = raw_parent else {
                continue;
            };
            if candidates.is_empty() {
                continue;
            }
            if need_sort {
                candidates.sort_unstable();
                candidates.dedup();
            }
            let parent_elem =
                raw_parent.filter(|&p| self.with_node(p, |pn| pn.is_element()).unwrap_or(false));
            anc_bloom.sync_to_parent(self, parent_elem);
            let mut context = MatchingContext::new(
                MatchingMode::Normal,
                Some(anc_bloom.filter()),
                &mut caches,
                quirks_mode,
                NeedsSelectorFlags::No,
                MatchingForInvalidation::No,
            );
            let element = DomElement::new(self, desc_id);
            for &ri in &candidates {
                let rh = &index.rule_hashes[ri];
                if let Some(list) = index.rules[ri].plain.as_ref() {
                    if let Some(spec) = matched_selector_specificity(
                        list,
                        &rh.plain,
                        element,
                        &mut context,
                        isolate_outer_shadow,
                    ) {
                        hits.entry(ri).or_default().push((desc_id.index(), spec));
                    }
                }
                if let Some(routing) = index.rules[ri].routing.as_ref() {
                    let slots = [
                        (routing.before.as_ref(), rh.before.as_slice()),
                        (routing.after.as_ref(), rh.after.as_slice()),
                    ];
                    for (slot, (list, hashes)) in slots.into_iter().enumerate() {
                        if let Some(list) = list {
                            if let Some(spec) = matched_selector_specificity(
                                list,
                                hashes,
                                element,
                                &mut context,
                                isolate_outer_shadow,
                            ) {
                                pseudo_hits.entry(ri).or_default()[slot]
                                    .push((desc_id.index(), spec));
                            }
                        }
                    }
                }
            }
        }
        // The walk is document order, not node-index order; the cascade
        // binary-searches these, so each rule's hit set ends ascending.
        for rule_hits in hits.values_mut().chain(
            pseudo_hits
                .values_mut()
                .flat_map(|rule_slots| rule_slots.iter_mut()),
        ) {
            rule_hits.sort_unstable_by_key(|&(i, _)| i);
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
        self.rule_match_sets_incremental_scoped(rule_selectors, css_key, false)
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
        self.rule_match_sets_incremental_scoped(rule_selectors, css_key, true)
    }

    fn rule_match_sets_incremental_scoped(
        &self,
        rule_selectors: &[&str],
        css_key: u64,
        isolate_outer_shadow: bool,
    ) -> Arc<RuleMatchSets> {
        let trace = std::env::var("DITING_MATCH_TRACE").is_ok();
        let dirty = self.take_match_dirty();
        let will_rebuild = dirty.full
            || dirty.freed
            || (dirty.roots.len() + dirty.purge_roots.len()).saturating_mul(4)
                > self.node_slot_count();
        let incoming_fp = selectors_fingerprint(rule_selectors);
        let cache = match self.take_match_cache() {
            // Same rule list & isolation posture: reuse as-is.
            Some(cache)
                if cache.isolate_outer_shadow == isolate_outer_shadow
                    && cache.selectors_fp == incoming_fp =>
            {
                cache
            }
            // The css changed (insertRule, a new <style>): carry over every
            // rule whose selector text is unchanged — a hit set is a pure
            // function of selector text and tree — and probe only the
            // rest. The dirty sync below then brings the carried sets up
            // to the current tree like any other run. A quirks flip needs no
            // guard here: the remap compiles under the current mode and
            // set_quirks stamps a full re-probe. When the dirty flags already
            // guarantee a full rebuild immediately below, skip the fresh-rule
            // probe so we do not match the whole document twice.
            Some(cache) if cache.isolate_outer_shadow == isolate_outer_shadow => self
                .remap_match_cache(
                    cache,
                    rule_selectors,
                    css_key,
                    trace,
                    will_rebuild,
                    isolate_outer_shadow,
                ),
            Some(_) | None => {
                // First run (or isolation-posture switch): full build against
                // fresh buckets, then park the result for the next sync.
                let index = self.compile_rule_index(rule_selectors);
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
                self.set_match_cache(MatchCacheBox {
                    selectors_fp: incoming_fp,
                    selector_hashes: selector_hashes_box(rule_selectors),
                    isolate_outer_shadow,
                    index,
                    sets: sets.clone(),
                });
                if trace {
                    eprintln!(
                        "[match-trace] FULL-BUILD key={css_key:#x} rules={} elements={}",
                        rule_selectors.len(),
                        sets.hits.values().map(Vec::len).sum::<usize>(),
                    );
                }
                return sets;
            }
        };

        let rebuild = |tree: &Self, cache: MatchCacheBox| -> Arc<RuleMatchSets> {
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
            tree.set_match_cache(MatchCacheBox {
                sets: sets.clone(),
                ..cache
            });
            sets
        };

        if dirty.full || dirty.freed {
            if trace {
                eprintln!("[match-trace] REBUILD(dirty.full) key={css_key:#x}");
            }
            return rebuild(self, cache);
        }

        let slots = self.node_slot_count();
        let mut seen = vec![false; slots];
        let mut mark = |nid: NodeId| {
            let i = nid.index();
            if i < slots && !seen[i] {
                seen[i] = true;
                true
            } else {
                false
            }
        };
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

        // Pass 1 — element-scoped: inserted, moved and removed subtrees.
        // Their members re-probe against every rule (new nodes were never
        // matched; moved ones have new ancestors). Slots is a safe index
        // ceiling: the arena never shrinks, and freed slots that come back
        // carry their own insert stamps.
        let mut candidates: Vec<NodeId> = Vec::new();
        for root in dirty
            .roots
            .iter()
            .copied()
            .chain(dirty.purge_roots.iter().copied())
        {
            if mark(root) {
                candidates.push(root);
            }
            for d in self.descendants(root) {
                if mark(d) {
                    candidates.push(d);
                }
            }
        }
        // A mass mutation (initial parse, big innerHTML) costs more to
        // resolve than a full rebuild — same as the pre-incremental world.
        if candidates.len() * 4 > slots {
            if trace {
                eprintln!(
                    "[match-trace] REBUILD(candidate-gate) key={css_key:#x} candidates={} slots={slots}",
                    candidates.len()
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
        let mut affected: Vec<usize> = Vec::new();
        let idx = &cache.index;
        if dirty.structure {
            affected.extend(idx.deps.struct_rules.iter().map(|&r| r as usize));
            // Slot/shadow/`&`/invalid rules re-match on structure too —
            // their flip surface is not describable with dep keys, and an
            // inserted subtree can rewire slot assignment around itself.
            affected.extend(idx.deps.zone_unsafe_rules.iter().map(|&r| r as usize));
        }
        if dirty.state {
            affected.extend(idx.deps.state_rules.iter().map(|&r| r as usize));
        }
        // A descendant- or sibling-side dep firing decides the re-match
        // zone (subtree / parent); a subject-side firing alone only ever
        // flips the written element itself.
        let mut fired_desc = vec![false; idx.rules.len()];
        let mut fired_sib = vec![false; idx.rules.len()];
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
                    affected.extend(rules.iter().map(|&r| r as usize));
                }
            }
        }
        // Live control state can sit on any element; an attr write can
        // flip a wild pseudo on the written element or below it (a `slot=`
        // reassignment, inherited `:dir`). A pure structure/state window
        // cannot — the inserted subtree re-probes in pass 1, and
        // hover/focus on untouched elements did not move.
        if dirty.live
            || !dirty.classes.is_empty()
            || !dirty.ids.is_empty()
            || !dirty.attrs.is_empty()
        {
            affected.extend(idx.deps.wild_rules.iter().map(|&r| r as usize));
        }
        affected.sort_unstable();
        affected.dedup();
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

        // The hit sets hand out and park behind a shared Arc: the style run
        // consumes its handle and drops it, so the unwrap below moves in
        // place — the clone-out this replaced was a per-sync cost the size
        // of the whole hit map, dwarfing the incremental work itself. A
        // caller that holds its handle across syncs pays one copy here,
        // exactly the old behavior.
        let mut sets = Arc::unwrap_or_clone(cache.sets);
        let cache_index = &cache.index;

        // Purge every candidate index from the hit sets, then re-probe the
        // attached ones. Detached subtree members stay purged (a full
        // rebuild probes only document+shadow descendants), and a freed
        // slot's stale hits die here too.
        let candidates_len = candidates.len();
        for rule_hits in sets
            .hits
            .values_mut()
            .chain(sets.pseudo_hits.values_mut().flat_map(|s| s.iter_mut()))
        {
            rule_hits.retain(|&(i, _)| !(i < slots && seen[i]));
        }
        let attached: Vec<NodeId> = candidates
            .into_iter()
            .filter(|&c| self.match_probe_attached(c))
            .collect();
        if trace {
            eprintln!(
                "[match-trace] INCREMENTAL key={css_key:#x} roots={} purge={} candidates={} attached={} affected-rules={}",
                dirty.roots.len(),
                dirty.purge_roots.len(),
                candidates_len,
                attached.len(),
                affected.len()
            );
        }
        self.probe_elements_into_scoped(
            cache_index,
            attached,
            isolate_outer_shadow,
            &mut sets.hits,
            &mut sets.pseudo_hits,
        );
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
            #[allow(clippy::too_many_arguments)]
            fn reprobe_rules(
                tree: &DomTree,
                src_rules: &[CompiledRule],
                sets: &mut RuleMatchSets,
                rules: &[usize],
                document_wide: bool,
                zone_seen: &[bool],
                zone_ids: &[NodeId],
                isolate_outer_shadow: bool,
            ) {
                if rules.is_empty() {
                    return;
                }
                if document_wide {
                    for r in rules {
                        sets.hits.remove(r);
                        sets.pseudo_hits.remove(r);
                    }
                } else {
                    // Outside the zone the affected rules' hits cannot have
                    // moved (that is the zone invariant) — keep them;
                    // inside, purge and re-probe.
                    let in_zone = |v: &mut Vec<(usize, u32)>| {
                        v.retain(|&(i, _)| !(i < zone_seen.len() && zone_seen[i]))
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
                let sub =
                    tree.assemble_sub_index(rules.iter().map(|&r| src_rules[r].clone()).collect());
                let mut sub_hits = HashMap::new();
                let mut sub_pseudo = HashMap::new();
                let probe_ids = if document_wide {
                    if isolate_outer_shadow && !sub.has_part_rules {
                        tree.descendants(tree.document())
                    } else {
                        tree.match_probe_all_ids()
                    }
                } else {
                    zone_ids.to_vec()
                };
                tree.probe_elements_into_scoped(
                    &sub,
                    probe_ids,
                    isolate_outer_shadow,
                    &mut sub_hits,
                    &mut sub_pseudo,
                );
                for (k, v) in sub_hits {
                    sets.hits.entry(rules[k]).or_default().extend(v);
                }
                for (k, v) in sub_pseudo {
                    let [a, b] = v;
                    let t = sets.pseudo_hits.entry(rules[k]).or_default();
                    t[0].extend(a);
                    t[1].extend(b);
                }
                if !document_wide {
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
                            let mut child = tree.with_node(a, |n| n.first_child).flatten();
                            while let Some(c) = child {
                                mark(c, &mut seen, &mut ids);
                                if ids.len() > budget {
                                    return None;
                                }
                                child = tree.with_node(c, |n| n.next_sibling).flatten();
                            }
                        }
                        ZoneReach::Subtree => {
                            for d in tree.descendants(a) {
                                mark(d, &mut seen, &mut ids);
                                if ids.len() > budget {
                                    return None;
                                }
                            }
                        }
                    }
                }
                Some((seen, ids))
            }
            let mut wide: Vec<usize> = Vec::new();
            let mut elem: Vec<usize> = Vec::new();
            let mut subtree: Vec<usize> = Vec::new();
            let mut parent: Vec<usize> = Vec::new();
            let mut parent_sub: Vec<usize> = Vec::new();
            for &r in &affected {
                let flags = cache_index.rules[r].dep_flags;
                if flags.zone_unsafe() {
                    wide.push(r);
                } else if dirty.structure && flags.structural() || fired_sib[r] {
                    // A structural flip lands on the change parent's
                    // children (sibling subjects, `:empty` on the parent
                    // itself); rules that keep walking down from those
                    // children (`.a + .b .c`) need the whole subtree.
                    if flags.has_desc() {
                        parent_sub.push(r);
                    } else {
                        parent.push(r);
                    }
                } else if fired_desc[r] || (flags.wild() && flags.wild_inherited()) {
                    subtree.push(r);
                } else {
                    // Subject-side fire only — including structural rules
                    // whose sibling conditions did not move (a class write
                    // on `:first-child`'s subject) and subject pseudos
                    // (`:visited`, `:checked`): the flip is at the written
                    // element itself.
                    elem.push(r);
                }
            }
            // A zone is only built for the shapes that have rules waiting;
            // state/live windows and an over-grown zone demote theirs to a
            // document-wide re-match instead.
            let elem_forced_wide = dirty.state || dirty.live || dirty.elem_zone_full;
            let parent_forced_wide = dirty.state || dirty.live || dirty.parent_zone_full;
            let demote = |want_wide: bool,
                          anchors: &HashSet<NodeId>,
                          rules: &[usize],
                          reach: ZoneReach|
             -> (bool, Vec<bool>, Vec<NodeId>) {
                if want_wide || rules.is_empty() || anchors.is_empty() {
                    return (true, Vec::new(), Vec::new());
                }
                match build_zone(self, anchors, slots, reach) {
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
            #[cfg(test)]
            let scoped_rules = elem.len() + subtree.len() + parent.len() + parent_sub.len();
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
                &cache_index.rules,
                &mut sets,
                &wide,
                true,
                &[],
                &[],
                isolate_outer_shadow,
            );
            reprobe_rules(
                self,
                &cache_index.rules,
                &mut sets,
                &elem,
                false,
                &elem_seen,
                &elem_ids,
                isolate_outer_shadow,
            );
            reprobe_rules(
                self,
                &cache_index.rules,
                &mut sets,
                &subtree,
                false,
                &subtree_seen,
                &subtree_ids,
                isolate_outer_shadow,
            );
            reprobe_rules(
                self,
                &cache_index.rules,
                &mut sets,
                &parent,
                false,
                &parent_seen,
                &parent_ids,
                isolate_outer_shadow,
            );
            reprobe_rules(
                self,
                &cache_index.rules,
                &mut sets,
                &parent_sub,
                false,
                &parent_sub_seen,
                &parent_sub_ids,
                isolate_outer_shadow,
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
                            + parent_sub_ids.len(),
                    )
                })
            });
        } else {
            #[cfg(test)]
            LAST_SYNC_SCOPED.with(|c| c.set(None));
        }
        // A fresh build only keys rules that matched at least one element;
        // drop the rule entries the purge emptied so the shapes stay
        // identical.
        sets.hits.retain(|_, v| !v.is_empty());
        sets.pseudo_hits
            .retain(|_, s| s.iter().any(|v| !v.is_empty()));
        #[cfg(test)]
        LAST_SYNC_AFFECTED.with(|c| c.set(Some(affected.len())));
        let out = Arc::new(sets);
        self.set_match_cache(MatchCacheBox {
            sets: out.clone(),
            ..cache
        });
        out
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
        let index = self.assemble_index_core(compiled, dep_builder.finish());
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
            // A sub-index of just the fresh rules: probing the full index
            // and filtering would still gather every bucket's candidates
            // (thousands of `... span` rules per span on atomic sheets).
            let sub =
                self.assemble_sub_index(fresh.iter().map(|&j| index.rules[j].clone()).collect());
            let mut sub_hits = HashMap::new();
            let mut sub_pseudo = HashMap::new();
            let probe_ids = if isolate_outer_shadow && !sub.has_part_rules {
                self.descendants(self.document())
            } else {
                self.match_probe_all_ids()
            };
            self.probe_elements_into_scoped(
                &sub,
                probe_ids,
                isolate_outer_shadow,
                &mut sub_hits,
                &mut sub_pseudo,
            );
            hits.extend(sub_hits.into_iter().map(|(k, v)| (fresh[k], v)));
            pseudo_hits.extend(sub_pseudo.into_iter().map(|(k, v)| (fresh[k], v)));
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
            selectors_fp: selectors_fingerprint(rule_selectors),
            selector_hashes: new_hashes,
            isolate_outer_shadow,
            sets: Arc::new(RuleMatchSets {
                hits,
                specificity: index.specificity.clone(),
                pseudo_hits,
            }),
            index,
        }
    }
}

/// CSS Selectors §16: a comma-separated selector list carries the highest
/// specificity among the sub-selectors that actually matched `element`, NEVER
/// the specificity of an unrelated sibling selector in the same list.
pub(super) fn matched_selector_specificity(
    selector_list: &SelectorList<DitingSelector>,
    hashes: &[AncestorHashes],
    element: DomElement<'_>,
    context: &mut MatchingContext<DitingSelector>,
    isolate_outer_shadow: bool,
) -> Option<u32> {
    let in_shadow_from_outer_doc = isolate_outer_shadow
        && context.shadow_host().is_none()
        && element.containing_shadow_host().is_some();
    let mut best: Option<u32> = None;
    for (selector, anc) in selector_list.slice().iter().zip(hashes.iter()) {
        if in_shadow_from_outer_doc && !selector_has_part(selector) {
            continue;
        }
        let spec = selector.specificity();
        if best.is_some_and(|b| spec <= b) {
            continue;
        }
        let anc_opt = (!selector_crosses_shadow(selector)).then_some(anc);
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

/// Precomputed per-sub-selector [`AncestorHashes`] for one rule, aligned with
/// `CompiledRule::{plain, routing.before, routing.after}` under the index's
/// quirks mode.
pub(super) struct RuleAncestorHashes {
    pub(super) plain: Vec<AncestorHashes>,
    pub(super) before: Vec<AncestorHashes>,
    pub(super) after: Vec<AncestorHashes>,
}

/// The compiled selector-side state a match run probes against: parsed
/// lists, specificities, pseudo routing, and the rightmost-compound
/// buckets (see [`DomTree::rule_match_sets`]). Lives in
/// [`MatchCacheBox`] across incremental runs, with its selector texts.
pub(crate) struct RuleIndex {
    /// Per-rule compiled selectors, rule order.
    pub(super) rules: Vec<CompiledRule>,
    pub(super) rule_hashes: Vec<RuleAncestorHashes>,
    pub(super) specificity: Vec<Option<u32>>,
    pub(super) by_id: HashMap<String, Vec<u32>>,
    pub(super) by_class: HashMap<String, Vec<u32>>,
    pub(super) by_attr: HashMap<String, Vec<u32>>,
    pub(super) by_tag: HashMap<String, Vec<u32>>,
    pub(super) unkeyed: Vec<u32>,
    pub(super) quirks: bool,
    pub(super) has_part_rules: bool,
    /// Rule-scoped invalidation tables (see [`RuleDeps`]): lowercased
    /// class/id/attribute-name keys to the rules that read them, plus the
    /// structural, state, wild, and zone-unsafe rule lists.
    deps: RuleDepTables,
}

/// The persisted match state for [`DomTree::rule_match_sets_incremental`]:
/// the compiled index and the live hit sets for `selectors_fp`, valid as long
/// as every tree mutation since the last sync carried a [`MatchDirty`]
/// stamp.
pub(crate) struct MatchCacheBox {
    /// Deterministic 128-bit fingerprint `(count, h1, h2)` of the selector
    /// texts `index` was compiled from (with per-selector length separators).
    selectors_fp: (usize, u64, u64),
    /// Per-rule 128-bit hashes aligned with `index.rules` for `remap_match_cache`,
    /// avoiding 20k+ heap `String` clones per cached DOM.
    selector_hashes: Box<[(u64, u64)]>,
    isolate_outer_shadow: bool,
    index: RuleIndex,
    /// Shared with the handle the last sync handed out: when the caller
    /// drops its handle before the next sync (the style run's shape), the
    /// sync moves the sets in place instead of copying the whole hit map.
    sets: Arc<RuleMatchSets>,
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
        assert_eq!(std::mem::size_of_val(&idx.by_id["hero"][0]), 4);
        assert_eq!(idx.by_id["hero"].as_slice(), &[0u32]);
        assert_eq!(idx.by_id["hero"].capacity(), idx.by_id["hero"].len());
        assert_eq!(idx.by_class["card"].as_slice(), &[1u32]);
        assert_eq!(idx.by_class["card"].capacity(), idx.by_class["card"].len());
        assert_eq!(idx.by_attr["data-x"].as_slice(), &[2u32]);
        assert_eq!(idx.by_tag["span"].as_slice(), &[3u32, 5u32]);
        assert_eq!(idx.unkeyed.as_slice(), &[4u32]);
        assert_eq!(idx.unkeyed.capacity(), idx.unkeyed.len());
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
}
