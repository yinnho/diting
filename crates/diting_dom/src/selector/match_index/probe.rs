//! Rule-bucket compilation and element probing for [`super::RuleMatchSets`].
//!
//! Split out of `match_index.rs` to stay well under the layering audit's
//! 1,500-line god-file cap (ARCHITECTURE.md §6 P2) while keeping index
//! assembly, temporary sub-bucket overlays, and element probing together.

use std::collections::HashMap;

use diting_selectors::context::QuirksMode;
use diting_selectors::matching::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags,
};
use diting_selectors::parser::{AncestorHashes, SelectorList};

use super::super::bloom::AncestorBloom;
use super::super::rule_compile::{
    compile_rule, selector_crosses_shadow, selector_has_part, CompiledRule, RuleKey,
};
use super::super::rule_deps::{RuleDepTables, RuleDepTablesBuilder};
use super::super::{DitingSelector, DomElement};
use crate::tree::{DomTree, DomTreeInner, NodeId};

fn insert_bucket(map: &mut HashMap<String, Vec<u32>>, key: &str, ri_u32: u32) {
    if let Some(v) = map.get_mut(key) {
        if v.last() != Some(&ri_u32) {
            v.push(ri_u32);
        }
    } else {
        map.insert(key.to_string(), vec![ri_u32]);
    }
}

#[allow(clippy::too_many_arguments)]
fn bucket_rule(
    rule: &CompiledRule,
    ri_u32: u32,
    quirks: bool,
    by_id: &mut HashMap<String, Vec<u32>>,
    by_class: &mut HashMap<String, Vec<u32>>,
    by_attr: &mut HashMap<String, Vec<u32>>,
    by_tag: &mut HashMap<String, Vec<u32>>,
    unkeyed: &mut Vec<u32>,
) {
    let mut bucketed = false;
    let mut has_any_sel = false;
    let mut has_unkeyed = false;
    rule.for_each_rightmost_key(|key| {
        has_any_sel = true;
        match key {
            Some(RuleKey::Id(id)) => {
                insert_bucket(by_id, id, ri_u32);
                if quirks && id.bytes().any(|b| b.is_ascii_uppercase()) {
                    insert_bucket(by_id, &id.to_ascii_lowercase(), ri_u32);
                }
                bucketed = true;
            }
            Some(RuleKey::Class(class)) => {
                insert_bucket(by_class, class, ri_u32);
                if quirks && class.bytes().any(|b| b.is_ascii_uppercase()) {
                    insert_bucket(by_class, &class.to_ascii_lowercase(), ri_u32);
                }
                bucketed = true;
            }
            Some(RuleKey::Attr(attr)) => {
                insert_bucket(by_attr, attr.as_ref(), ri_u32);
                bucketed = true;
            }
            Some(RuleKey::Tag(tag)) => {
                insert_bucket(by_tag, tag, ri_u32);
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
    by_id: &'a HashMap<String, Vec<u32>>,
    by_class: &'a HashMap<String, Vec<u32>>,
    by_attr: &'a HashMap<String, Vec<u32>>,
    by_tag: &'a HashMap<String, Vec<u32>>,
    unkeyed: &'a [u32],
    quirks: bool,
    has_part_rules: bool,
}

impl RuleIndex {
    pub(super) fn as_probe(&self) -> ProbeIndex<'_> {
        ProbeIndex {
            rules: &self.rules,
            rule_hashes: &self.rule_hashes,
            by_id: &self.by_id,
            by_class: &self.by_class,
            by_attr: &self.by_attr,
            by_tag: &self.by_tag,
            unkeyed: &self.unkeyed,
            quirks: self.quirks,
            has_part_rules: self.has_part_rules,
        }
    }
}

pub(super) struct SubBuckets {
    by_id: HashMap<String, Vec<u32>>,
    by_class: HashMap<String, Vec<u32>>,
    by_attr: HashMap<String, Vec<u32>>,
    by_tag: HashMap<String, Vec<u32>>,
    unkeyed: Vec<u32>,
    pub(super) has_part_rules: bool,
}

impl SubBuckets {
    /// Build temporary rightmost-compound buckets over a strictly ascending,
    /// deduplicated slice of rule indices into `parent.rules`.
    pub(super) fn build(parent: &RuleIndex, subset: &[usize]) -> Self {
        let mut by_id = HashMap::new();
        let mut by_class = HashMap::new();
        let mut by_attr = HashMap::new();
        let mut by_tag = HashMap::new();
        let mut unkeyed = Vec::new();
        for &ri in subset {
            let ri_u32 = u32::try_from(ri).expect("CSS rule index exceeds u32::MAX");
            bucket_rule(
                &parent.rules[ri],
                ri_u32,
                parent.quirks,
                &mut by_id,
                &mut by_class,
                &mut by_attr,
                &mut by_tag,
                &mut unkeyed,
            );
        }
        let has_part_rules =
            parent.has_part_rules && subset.iter().any(|&ri| rule_has_part(&parent.rules[ri]));
        Self {
            by_id,
            by_class,
            by_attr,
            by_tag,
            unkeyed,
            has_part_rules,
        }
    }

    pub(super) fn as_probe<'a>(&'a self, parent: &'a RuleIndex) -> ProbeIndex<'a> {
        ProbeIndex {
            rules: &parent.rules,
            rule_hashes: &parent.rule_hashes,
            by_id: &self.by_id,
            by_class: &self.by_class,
            by_attr: &self.by_attr,
            by_tag: &self.by_tag,
            unkeyed: &self.unkeyed,
            quirks: parent.quirks,
            has_part_rules: self.has_part_rules,
        }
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
            bucket_rule(
                rule,
                ri_u32,
                quirks,
                &mut by_id,
                &mut by_class,
                &mut by_attr,
                &mut by_tag,
                &mut unkeyed,
            );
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
        let has_part_rules = rules.iter().any(rule_has_part);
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
        let mut caches = diting_selectors::context::SelectorCaches::default();
        let mut anc_bloom = AncestorBloom::new();
        let mut candidates: Vec<usize> = Vec::new();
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
                                probe(index.by_tag, &local.to_ascii_lowercase());
                            } else {
                                probe(index.by_tag, local);
                            }
                            if !index.by_attr.is_empty() {
                                if let Some(attrs) = n.attrs() {
                                    for attr in attrs {
                                        let aname = attr.name.local.as_str();
                                        if aname.bytes().any(|b| b.is_ascii_uppercase()) {
                                            probe(index.by_attr, &aname.to_ascii_lowercase());
                                        } else {
                                            probe(index.by_attr, aname);
                                        }
                                    }
                                }
                            }
                            if let Some(id) = n.get_attribute("id") {
                                probe(index.by_id, id);
                                if index.quirks {
                                    probe(index.by_id, &id.to_ascii_lowercase());
                                }
                            }
                            if let Some(class) = n.get_attribute("class") {
                                // ASCII whitespace only, same as has_class (takumi #2400).
                                for c in class.split_ascii_whitespace() {
                                    probe(index.by_class, c);
                                    if index.quirks {
                                        probe(index.by_class, &c.to_ascii_lowercase());
                                    }
                                }
                            }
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
                        in_shadow_from_outer_doc,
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
                                in_shadow_from_outer_doc,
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
    hashes: &[AncestorHashes],
    element: DomElement<'_>,
    context: &mut MatchingContext<DitingSelector>,
    in_shadow_from_outer_doc: bool,
) -> Option<u32> {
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
pub(in crate::selector) struct RuleAncestorHashes {
    pub(in crate::selector) plain: Vec<AncestorHashes>,
    pub(in crate::selector) before: Vec<AncestorHashes>,
    pub(in crate::selector) after: Vec<AncestorHashes>,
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
    pub(in crate::selector) by_id: HashMap<String, Vec<u32>>,
    pub(in crate::selector) by_class: HashMap<String, Vec<u32>>,
    pub(in crate::selector) by_attr: HashMap<String, Vec<u32>>,
    pub(in crate::selector) by_tag: HashMap<String, Vec<u32>>,
    pub(in crate::selector) unkeyed: Vec<u32>,
    pub(in crate::selector) quirks: bool,
    pub(in crate::selector) has_part_rules: bool,
    /// Rule-scoped invalidation tables (see [`RuleDeps`]): lowercased
    /// class/id/attribute-name keys to the rules that read them, plus the
    /// structural, state, wild, and zone-unsafe rule lists.
    pub(super) deps: RuleDepTables,
}
