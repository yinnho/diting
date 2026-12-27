//! Rule-bucket compilation and element probing for [`super::RuleMatchSets`].
//!
//! Split out of `match_index.rs` to stay well under the layering audit's
//! 1,500-line god-file cap (ARCHITECTURE.md §6 P2) while keeping index
//! assembly, temporary sub-bucket overlays, and element probing together.

use std::cell::RefCell;
use std::collections::HashMap;

use rustc_hash::FxHashMap;

use diting_html5ever::LocalName;
use diting_selectors::context::QuirksMode;
use diting_selectors::matching::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags,
};
use diting_selectors::parser::{AncestorHashes, Combinator, Component, Selector, SelectorList};
use precomputed_hash::PrecomputedHash;

use super::super::bloom::AncestorBloom;
use super::super::djb2_hash;
use super::super::rule_compile::{
    CompiledRule, RuleKey, compile_rule, selector_crosses_shadow, selector_has_part,
};
use super::super::rule_deps::{RuleDepTables, RuleDepTablesBuilder};
use super::super::{DitingSelector, DomElement};
use crate::tree::{DomTree, DomTreeInner, NodeId};

/// Rightmost-compound rule buckets shared by `RuleIndex`, `SubBuckets`,
/// `IndexedSelectorSet` (`query.rs`), and shadow-root probing (`shadow_match.rs`).
#[derive(Default)]
pub(in crate::selector) struct RuleBuckets {
    pub(in crate::selector) by_id: FxHashMap<String, Vec<u32>>,
    pub(in crate::selector) by_class: FxHashMap<String, Vec<u32>>,
    pub(in crate::selector) by_attr: FxHashMap<String, Vec<u32>>,
    pub(in crate::selector) by_tag: FxHashMap<String, Vec<u32>>,
    pub(in crate::selector) root_only: Vec<u32>,
    pub(in crate::selector) unkeyed: Vec<u32>,
}

impl RuleBuckets {
    pub(in crate::selector) fn insert_id(&mut self, id: &str, ri_u32: u32, quirks: bool) {
        insert_bucket(&mut self.by_id, id, ri_u32);
        if quirks && id.bytes().any(|b| b.is_ascii_uppercase()) {
            insert_bucket(&mut self.by_id, &id.to_ascii_lowercase(), ri_u32);
        }
    }

    pub(in crate::selector) fn insert_class(&mut self, class: &str, ri_u32: u32, quirks: bool) {
        insert_bucket(&mut self.by_class, class, ri_u32);
        if quirks && class.bytes().any(|b| b.is_ascii_uppercase()) {
            insert_bucket(&mut self.by_class, &class.to_ascii_lowercase(), ri_u32);
        }
    }

    pub(in crate::selector) fn insert_attr(&mut self, attr: &str, ri_u32: u32) {
        insert_bucket(&mut self.by_attr, attr, ri_u32);
    }

    pub(in crate::selector) fn insert_tag(&mut self, tag: &str, ri_u32: u32) {
        insert_bucket(&mut self.by_tag, tag, ri_u32);
    }

    pub(in crate::selector) fn insert_root(&mut self, ri_u32: u32) {
        if self.root_only.last() != Some(&ri_u32) {
            self.root_only.push(ri_u32);
        }
    }

    pub(in crate::selector) fn compact(&mut self) {
        compact_buckets(&mut self.by_id);
        compact_buckets(&mut self.by_class);
        compact_buckets(&mut self.by_attr);
        compact_buckets(&mut self.by_tag);
        self.root_only.dedup();
        self.root_only.shrink_to_fit();
        self.unkeyed.dedup();
        self.unkeyed.shrink_to_fit();
    }

    /// Probe an element node against these buckets, appending candidate rule
    /// indices to `candidates`. Returns `true` if `candidates` may be unsorted
    /// or contain duplicates and therefore needs `sort_unstable` + `dedup`.
    pub(in crate::selector) fn probe_element(
        &self,
        node: &crate::tree::Node,
        local: &str,
        quirks: bool,
        is_root: bool,
        candidates: &mut Vec<usize>,
    ) -> bool {
        let mut need_sort = false;
        if !self.unkeyed.is_empty() {
            candidates.extend(self.unkeyed.iter().map(|&r| r as usize));
        }
        if is_root && !self.root_only.is_empty() {
            if !need_sort
                && let Some(&last) = candidates.last()
                && (self.root_only[0] as usize) <= last
            {
                need_sort = true;
            }
            candidates.extend(self.root_only.iter().map(|&r| r as usize));
        }
        let mut probe = |bucket: &FxHashMap<String, Vec<u32>>, key: &str| {
            if let Some(rules) = bucket.get(key)
                && !rules.is_empty()
            {
                if !need_sort
                    && let Some(&last) = candidates.last()
                    && (rules[0] as usize) <= last
                {
                    need_sort = true;
                }
                candidates.extend(rules.iter().map(|&r| r as usize));
            }
        };
        if local.bytes().any(|b| b.is_ascii_uppercase()) {
            probe(&self.by_tag, &local.to_ascii_lowercase());
        } else {
            probe(&self.by_tag, local);
        }
        if !self.by_attr.is_empty()
            && let Some(attrs) = node.attrs()
        {
            for attr in attrs {
                let aname = attr.name.local.as_str();
                if aname.bytes().any(|b| b.is_ascii_uppercase()) {
                    probe(&self.by_attr, &aname.to_ascii_lowercase());
                } else {
                    probe(&self.by_attr, aname);
                }
            }
        }
        if let Some(id) = node.get_attribute("id") {
            probe(&self.by_id, id);
            if quirks && id.bytes().any(|b| b.is_ascii_uppercase()) {
                probe(&self.by_id, &id.to_ascii_lowercase());
            }
        }
        if let Some(class) = node.get_attribute("class") {
            // ASCII whitespace only, same as has_class (takumi #2400).
            for c in class.split_ascii_whitespace() {
                probe(&self.by_class, c);
                if quirks && c.bytes().any(|b| b.is_ascii_uppercase()) {
                    probe(&self.by_class, &c.to_ascii_lowercase());
                }
            }
        }
        need_sort
    }
}

fn insert_bucket(map: &mut FxHashMap<String, Vec<u32>>, key: &str, ri_u32: u32) {
    if let Some(v) = map.get_mut(key) {
        if v.last() != Some(&ri_u32) {
            v.push(ri_u32);
        }
    } else {
        map.insert(key.to_string(), vec![ri_u32]);
    }
}

fn bucket_rule(rule: &CompiledRule, ri_u32: u32, quirks: bool, buckets: &mut RuleBuckets) {
    let mut bucketed = false;
    let mut has_any_sel = false;
    let mut has_unkeyed = false;
    rule.for_each_rightmost_key(|key| {
        has_any_sel = true;
        match key {
            Some(RuleKey::Id(id)) => {
                buckets.insert_id(id, ri_u32, quirks);
                bucketed = true;
            }
            Some(RuleKey::Class(class)) => {
                buckets.insert_class(class, ri_u32, quirks);
                bucketed = true;
            }
            Some(RuleKey::Attr(attr)) => {
                buckets.insert_attr(attr.as_ref(), ri_u32);
                bucketed = true;
            }
            Some(RuleKey::Tag(tag)) => {
                buckets.insert_tag(tag, ri_u32);
                bucketed = true;
            }
            Some(RuleKey::Root) => {
                buckets.insert_root(ri_u32);
                bucketed = true;
            }
            None => {
                has_unkeyed = true;
            }
        }
    });
    if !has_any_sel || has_unkeyed || !bucketed {
        buckets.unkeyed.push(ri_u32);
    }
}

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

/// Borrowed view over a full [`RuleIndex`] or a temporary [`SubBuckets`]
/// overlay referencing the parent index's compiled rules and ancestor hashes
/// (zero `CompiledRule` clones and zero `AncestorHashes` recomputation).
pub(super) struct ProbeIndex<'a> {
    rules: &'a [CompiledRule],
    rule_hashes: &'a [RuleAncestorHashes],
    buckets: &'a RuleBuckets,
    quirks: bool,
    has_part_rules: bool,
}

impl RuleIndex {
    pub(super) fn as_probe(&self) -> ProbeIndex<'_> {
        ProbeIndex {
            rules: &self.rules,
            rule_hashes: &self.rule_hashes,
            buckets: &self.buckets,
            quirks: self.quirks,
            has_part_rules: self.has_part_rules,
        }
    }
}

pub(super) struct SubBuckets {
    buckets: RuleBuckets,
    pub(super) has_part_rules: bool,
}

impl SubBuckets {
    /// Build temporary rightmost-compound buckets over a strictly ascending,
    /// deduplicated slice of rule indices into `parent.rules`.
    pub(super) fn build(parent: &RuleIndex, subset: &[usize]) -> Self {
        let mut buckets = RuleBuckets::default();
        for &ri in subset {
            let ri_u32 = u32::try_from(ri).expect("CSS rule index exceeds u32::MAX");
            bucket_rule(&parent.rules[ri], ri_u32, parent.quirks, &mut buckets);
        }
        let has_part_rules =
            parent.has_part_rules && subset.iter().any(|&ri| rule_has_part(&parent.rules[ri]));
        Self {
            buckets,
            has_part_rules,
        }
    }

    pub(super) fn as_probe<'a>(&'a self, parent: &'a RuleIndex) -> ProbeIndex<'a> {
        ProbeIndex {
            rules: &parent.rules,
            rule_hashes: &parent.rule_hashes,
            buckets: &self.buckets,
            quirks: parent.quirks,
            has_part_rules: self.has_part_rules,
        }
    }
}

fn compact_buckets(map: &mut FxHashMap<String, Vec<u32>>) {
    for v in map.values_mut() {
        // Buckets are populated in non-decreasing rule order; deduplicating
        // once here guarantees strictly ascending unique entries per bucket.
        v.dedup();
        v.shrink_to_fit();
    }
    map.shrink_to_fit();
}

pub(super) fn compact_hit_maps(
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

struct ProbeScratch {
    caches: diting_selectors::context::SelectorCaches,
    anc_bloom: AncestorBloom,
    candidates: Vec<usize>,
}

impl ProbeScratch {
    fn new() -> Self {
        Self {
            caches: diting_selectors::context::SelectorCaches::default(),
            anc_bloom: AncestorBloom::new(),
            candidates: Vec::with_capacity(32),
        }
    }
}

thread_local! {
    static PROBE_SCRATCH: RefCell<Option<ProbeScratch>> = const { RefCell::new(None) };
}

struct ScratchGuard(Option<ProbeScratch>);

impl ScratchGuard {
    fn take() -> Self {
        let s = PROBE_SCRATCH.with(|cell| cell.borrow_mut().take());
        Self(Some(s.unwrap_or_else(ProbeScratch::new)))
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        if let Some(mut s) = self.0.take() {
            if s.candidates.capacity() > 4096 {
                s.candidates = Vec::with_capacity(32);
            } else {
                s.candidates.clear();
            }
            PROBE_SCRATCH.with(|cell| {
                let mut slot = cell.borrow_mut();
                if slot.is_none() {
                    *slot = Some(s);
                }
            });
        }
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
        let mut rules = Vec::with_capacity(rule_selectors.len());
        let mut dep_builder = RuleDepTablesBuilder::default();
        for (ri, s) in rule_selectors.iter().enumerate() {
            let (rule, deps) = if let Some(rewritten) =
                super::super::selector_pseudo::rewrite_host_has_selector(s)
            {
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
    /// one-shot `rule_match_sets` / `rule_match_sets_within`.
    pub(super) fn assemble_sub_index(&self, rules: Vec<CompiledRule>) -> RuleIndex {
        self.assemble_index_core(rules, RuleDepTables::default())
    }

    /// Build the buckets and ancestor hashes over per-rule compiled selectors.
    /// Quirks enters only here (both spellings bucketed), so a
    /// [`CompiledRule`] is reusable across a quirks flip.
    pub(super) fn assemble_index_core(
        &self,
        mut rules: Vec<CompiledRule>,
        deps: RuleDepTables,
    ) -> RuleIndex {
        let mut buckets = RuleBuckets::default();
        // In quirks mode class/id matching is ASCII-case-insensitive, so a
        // probe must reach rules keyed in the other case: bucket and probe
        // both spellings there. Over-bucketing is always safe (the matcher
        // has the final word); a bucket the probe cannot reach never is.
        let quirks_mode = self.selector_quirks_mode();
        let quirks = quirks_mode == QuirksMode::Quirks;
        for (ri, rule) in rules.iter().enumerate() {
            let ri_u32 = u32::try_from(ri).expect("CSS rule index exceeds u32::MAX");
            bucket_rule(rule, ri_u32, quirks, &mut buckets);
        }
        buckets.compact();
        let hashes_for = |list: Option<&SelectorList<DitingSelector>>| -> Vec<SelectorBloomFilter> {
            list.map(|l| {
                l.slice()
                    .iter()
                    .map(|s| SelectorBloomFilter::new(s, quirks_mode))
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
        let has_part_rules = rules.iter().any(rule_has_part);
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
            deps,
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
        let (quirks_mode, check_outer_shadow) = {
            let inner = self.borrow_inner();
            let qm = if inner.quirks {
                QuirksMode::Quirks
            } else {
                QuirksMode::NoQuirks
            };
            (qm, isolate_outer_shadow && !inner.shadow_roots.is_empty())
        };
        let mut guard = ScratchGuard::take();
        let scratch = guard.0.as_mut().expect("scratch initialized");
        scratch.caches = diting_selectors::context::SelectorCaches::default();
        let caches = &mut scratch.caches;
        let anc_bloom = &mut scratch.anc_bloom;
        let candidates = &mut scratch.candidates;
        let mut bloom_needs_seed = true;
        let mut last_shadow_parent: Option<(NodeId, bool)> = None;
        for desc_id in probe_ids {
            candidates.clear();
            let mut need_sort = false;
            let elem_info = {
                let inner = self.borrow_inner();
                let idx = desc_id.index();
                if inner.generations.get(idx).copied() != Some(desc_id.generation()) {
                    None
                } else if let Some(Some(n)) = inner.nodes.get(idx) {
                    if let Some(name) = n.as_element() {
                        let in_shadow = if check_outer_shadow {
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
                        if in_shadow && !index.has_part_rules {
                            None
                        } else {
                            let is_root = match n.parent {
                                Some(p) => {
                                    p == inner.document
                                        || (inner.generations.get(p.index()).copied()
                                            == Some(p.generation())
                                            && inner
                                                .nodes
                                                .get(p.index())
                                                .and_then(|pn| pn.as_ref())
                                                .is_some_and(|pn| pn.is_document()))
                                }
                                None => {
                                    !inner.subdoc_roots.is_empty()
                                        && inner.subdoc_roots.contains(&desc_id)
                                }
                            };
                            need_sort = index.buckets.probe_element(
                                n,
                                name.local.as_str(),
                                index.quirks,
                                is_root,
                                candidates,
                            );
                            let parent_elem = n.parent.filter(|&p| {
                                inner.generations.get(p.index()).copied() == Some(p.generation())
                                    && inner
                                        .nodes
                                        .get(p.index())
                                        .and_then(|pn| pn.as_ref())
                                        .is_some_and(|pn| pn.is_element())
                            });
                            Some((parent_elem, in_shadow))
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            let Some((parent_elem, in_shadow_from_outer_doc)) = elem_info else {
                continue;
            };
            if candidates.is_empty() {
                continue;
            }
            if need_sort {
                candidates.sort_unstable();
                candidates.dedup();
            }
            if let Some(allowed) = allowed_rules {
                candidates.retain(|ri| allowed.binary_search(ri).is_ok());
                if candidates.is_empty() {
                    continue;
                }
            }
            if bloom_needs_seed {
                let view = self.read_view();
                anc_bloom.seed_from_view(&view, parent_elem);
                bloom_needs_seed = false;
            } else {
                anc_bloom.sync_to_parent(self, parent_elem);
            }
            let mut context = MatchingContext::new(
                MatchingMode::Normal,
                Some(anc_bloom.filter()),
                caches,
                quirks_mode,
                NeedsSelectorFlags::No,
                MatchingForInvalidation::No,
            );
            let element = DomElement::new(self, desc_id);
            for &ri in candidates.iter() {
                let rh = &index.rule_hashes[ri];
                if let Some(list) = index.rules[ri].plain.as_ref()
                    && let Some(spec) = matched_selector_specificity(
                        list,
                        &rh.plain,
                        element,
                        &mut context,
                        in_shadow_from_outer_doc,
                    )
                {
                    hits.entry(ri).or_default().push((desc_id.index(), spec));
                }
                if let Some(routing) = index.rules[ri].routing.as_ref() {
                    let slots = [
                        (routing.before.as_ref(), rh.before.as_slice()),
                        (routing.after.as_ref(), rh.after.as_slice()),
                    ];
                    for (slot, (list, hashes)) in slots.into_iter().enumerate() {
                        if let Some(list) = list
                            && let Some(spec) = matched_selector_specificity(
                                list,
                                hashes,
                                element,
                                &mut context,
                                in_shadow_from_outer_doc,
                            )
                        {
                            pseudo_hits.entry(ri).or_default()[slot].push((desc_id.index(), spec));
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
        if in_shadow_from_outer_doc && !selector_has_part(selector) {
            continue;
        }
        let spec = selector.specificity();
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
        let anc_opt = (!selector_crosses_shadow(selector)).then_some(&bloom.ancestor);
        if diting_selectors::matching::matches_selector(selector, 0, anc_opt, element, context) {
            best = Some(spec);
        }
    }
    best
}

/// Extract one concrete Bloom-filter hash (matching `bloom.rs::for_each_element_hash`)
/// from a selector's rightmost compound, preferring ID > Class > Tag > Attr.
fn rightmost_bloom_hash(selector: &Selector<DitingSelector>, quirks: bool) -> Option<u32> {
    let mut best: Option<(u8, u32)> = None;
    for comp in selector.iter() {
        let cand = match comp {
            Component::ID(id) if !quirks => Some((4, djb2_hash(id.0.as_bytes()))),
            Component::Class(class) if !quirks => Some((3, djb2_hash(class.0.as_bytes()))),
            Component::LocalName(name) => Some((
                2,
                LocalName::from(name.lower_name.0.as_str()).precomputed_hash(),
            )),
            Component::AttributeInNoNamespaceExists {
                local_name_lower, ..
            } => Some((
                1,
                LocalName::from(local_name_lower.0.as_str()).precomputed_hash(),
            )),
            Component::AttributeInNoNamespace { local_name, .. } => {
                let lower = local_name.0.as_str().to_ascii_lowercase();
                Some((1, LocalName::from(lower.as_str()).precomputed_hash()))
            }
            Component::AttributeOther(attr) => Some((
                1,
                LocalName::from(attr.local_name_lower.0.as_str()).precomputed_hash(),
            )),
            _ => None,
        };
        if let Some((rank, h)) = cand
            && best.is_none_or(|(br, _)| rank > br)
        {
            best = Some((rank, h));
        }
    }
    best.map(|(_, h)| h)
}

/// For ancestor `:is(...)` / `:where(...)` compounds (e.g. Tailwind v4
/// `:is(.badge-0, .chip-0) > :where(span, strong)`) that `AncestorHashes`
/// skips because they are disjunctions, collect the union of branch hashes
/// whenever EVERY branch in the list yields a concrete Bloom hash.
fn collect_disjunctive_ancestor_hashes(
    selector: &Selector<DitingSelector>,
    quirks: bool,
) -> Vec<u32> {
    if selector_crosses_shadow(selector) {
        return Vec::new();
    }
    let mut in_ancestor_compound = false;
    let mut best_group: Vec<u32> = Vec::new();
    for comp in selector.iter_raw_match_order() {
        match comp {
            Component::Combinator(Combinator::Child | Combinator::Descendant) => {
                in_ancestor_compound = true;
            }
            Component::Combinator(_) => {
                in_ancestor_compound = false;
            }
            Component::Is(list) | Component::Where(list)
                if in_ancestor_compound && !list.slice().is_empty() && list.slice().len() <= 8 =>
            {
                let mut group = Vec::with_capacity(list.slice().len());
                let mut all_ok = true;
                for sub in list.slice() {
                    if let Some(h) = rightmost_bloom_hash(sub, quirks) {
                        if !group.contains(&h) {
                            group.push(h);
                        }
                    } else {
                        all_ok = false;
                        break;
                    }
                }
                if all_ok
                    && !group.is_empty()
                    && (best_group.is_empty() || group.len() < best_group.len())
                {
                    best_group = group;
                }
            }
            _ => {}
        }
    }
    best_group
}

/// Per-sub-selector Bloom prefilter combining Servo's conjunctive
/// [`AncestorHashes`] with an optional disjunctive `:is()`/`:where()` ancestor
/// hash set.
pub(in crate::selector) struct SelectorBloomFilter {
    pub(in crate::selector) ancestor: AncestorHashes,
    pub(in crate::selector) any_anc_hashes: Vec<u32>,
}

impl SelectorBloomFilter {
    fn new(selector: &Selector<DitingSelector>, quirks_mode: QuirksMode) -> Self {
        let ancestor = AncestorHashes::new(selector, quirks_mode);
        let any_anc_hashes = if ancestor.packed_hashes == [0, 0, 0] {
            collect_disjunctive_ancestor_hashes(selector, quirks_mode == QuirksMode::Quirks)
        } else {
            Vec::new()
        };
        Self {
            ancestor,
            any_anc_hashes,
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

/// Precomputed per-sub-selector Bloom prefilters for one rule, aligned with
/// `CompiledRule::{plain, routing.before, routing.after}` under the index's
/// quirks mode.
pub(in crate::selector) struct RuleAncestorHashes {
    pub(in crate::selector) plain: Vec<SelectorBloomFilter>,
    pub(in crate::selector) before: Vec<SelectorBloomFilter>,
    pub(in crate::selector) after: Vec<SelectorBloomFilter>,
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
    /// Rule-scoped invalidation tables (see [`RuleDeps`]): lowercased
    /// class/id/attribute-name keys to the rules that read them, plus the
    /// structural, state, wild, and zone-unsafe rule lists.
    pub(super) deps: RuleDepTables,
}
