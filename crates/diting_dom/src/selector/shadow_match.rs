//! Shadow-tree scoped rule matching (`:host`, `:host(...)`, `:host-context(...)`,
//! `::slotted(...)`, and tree-scoped shadow descendants), W3C CSS Scoping L1 §3.1.

use std::collections::{HashMap, HashSet};

use diting_selectors::matching::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags,
};
use diting_selectors::parser::{Component, Selector, SelectorList};

use super::bloom::AncestorBloom;
use super::match_index::{
    RuleIndex, RuleMatchSets, collect_within_probe_ids_scoped_inner, get_or_compile_rule_index,
    matched_selector_specificity, selectors_fingerprint,
};
use super::rule_compile::{CompiledRule, selector_has_slotted};
use super::{DitingSelector, DomElement, PseudoClass};
use crate::tree::{DomTree, DomTreeInner, NodeId};

fn contains_ascii_ci(haystack: &str, needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle_lower.len())
        .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

fn component_has_host(comp: &Component<DitingSelector>, in_negation: bool) -> (bool, bool) {
    match comp {
        Component::Host(_)
        | Component::NonTSPseudoClass(PseudoClass::HostContext(_) | PseudoClass::HostHas(_)) => {
            (true, in_negation)
        }
        Component::Negation(list) => list_has_host(list, true),
        Component::Is(list) | Component::Where(list) => list_has_host(list, in_negation),
        Component::Has(rel) => {
            let (mut any, mut neg) = (false, false);
            for r in rel.iter() {
                let (a, n) = selector_has_host_any(&r.selector, in_negation);
                any |= a;
                neg |= n;
            }
            (any, neg)
        }
        _ => (false, false),
    }
}

fn list_has_host(list: &SelectorList<DitingSelector>, in_negation: bool) -> (bool, bool) {
    let (mut any, mut neg) = (false, false);
    for s in list.slice() {
        let (a, n) = selector_has_host_any(s, in_negation);
        any |= a;
        neg |= n;
    }
    (any, neg)
}

fn selector_has_host_any(sel: &Selector<DitingSelector>, in_negation: bool) -> (bool, bool) {
    let (mut any, mut neg) = (false, false);
    for c in sel.iter_raw_match_order() {
        let (a, n) = component_has_host(c, in_negation);
        any |= a;
        neg |= n;
    }
    (any, neg)
}

/// Inspect a compiled rule to determine whether any of its selectors contains
/// `:host` / `:host-context` / `:host-has` in a non-subject compound (after a
/// combinator, so it can match shadow descendants differently with
/// `with_shadow_host`), and whether any such occurrence sits inside `:not(...)`.
fn rule_host_desc_flags(rule: &CompiledRule) -> (bool, bool) {
    let mut has_desc_host = false;
    let mut has_neg_desc_host = false;
    rule.for_each_selector_list(|list| {
        for sel in list.slice() {
            let mut past_subject = false;
            for comp in sel.iter_raw_match_order() {
                if matches!(comp, Component::Combinator(_)) {
                    past_subject = true;
                    continue;
                }
                if past_subject {
                    let (a, n) = component_has_host(comp, false);
                    has_desc_host |= a;
                    has_neg_desc_host |= n;
                }
            }
        }
    });
    (has_desc_host, has_neg_desc_host)
}

fn collect_shadow_desc_elems_inner(inner: &DomTreeInner, sr: NodeId, out: &mut Vec<NodeId>) {
    out.clear();
    let Some(Some(root_node)) = inner.nodes.get(sr.index()) else {
        return;
    };
    let mut stack: Vec<NodeId> = Vec::with_capacity(32);
    let mut c = root_node.last_child;
    while let Some(cid) = c {
        stack.push(cid);
        c = inner
            .nodes
            .get(cid.index())
            .and_then(Option::as_ref)
            .and_then(|n| n.prev_sibling);
    }
    while let Some(id) = stack.pop() {
        let Some(Some(n)) = inner.nodes.get(id.index()) else {
            continue;
        };
        if n.is_element() {
            out.push(id);
        }
        let mut child = n.last_child;
        while let Some(cid) = child {
            stack.push(cid);
            child = inner
                .nodes
                .get(cid.index())
                .and_then(Option::as_ref)
                .and_then(|cn| cn.prev_sibling);
        }
    }
}

fn classify_shadow_rules(
    index: &RuleIndex,
    rule_selectors: &[&str],
) -> (Vec<usize>, Vec<usize>, bool, Vec<usize>) {
    let mut host_rules = Vec::new();
    let mut host_desc_rules = Vec::new();
    let mut any_neg_host_desc = false;
    let mut slotted_rules = Vec::new();
    for (ri, sel) in rule_selectors.iter().enumerate() {
        if contains_ascii_ci(sel, b":host") {
            host_rules.push(ri);
            let (hd, nhd) = rule_host_desc_flags(&index.rules[ri]);
            if hd {
                host_desc_rules.push(ri);
            }
            any_neg_host_desc |= nhd;
        }
        if contains_ascii_ci(sel, b"::slotted") {
            slotted_rules.push(ri);
        }
    }
    (
        host_rules,
        host_desc_rules,
        any_neg_host_desc,
        slotted_rules,
    )
}

impl DomTree {
    /// Outer-document stylesheet matching (W3C CSS Scoping Module Level 1 §3.1):
    /// blocks non-`::part(...)` rules from matching inside shadow trees while
    /// preserving light-tree matching and `::part(...)` / `exportparts` matching.
    pub fn rule_match_sets_outer_document(&self, rule_selectors: &[&str]) -> RuleMatchSets {
        let index = self.compile_rule_index(rule_selectors);
        let probe_ids = if index.has_part_rules {
            self.match_probe_all_ids()
        } else {
            self.descendants(self.document())
        };
        let mut hits: HashMap<usize, Vec<(usize, u32)>> = HashMap::new();
        let mut pseudo_hits: HashMap<usize, [Vec<(usize, u32)>; 2]> = HashMap::new();
        self.probe_elements_into_scoped(&index, probe_ids, true, &mut hits, &mut pseudo_hits);
        RuleMatchSets {
            hits,
            specificity: index.specificity,
            pseudo_hits,
        }
    }

    /// Outer-document stylesheet matching scoped to a detached iframe subtree
    /// `root` (W3C CSS Scoping L1 §3.1): blocks non-`::part(...)` rules from
    /// matching inside shadow trees under `root` while preserving light-tree
    /// matching and `::part(...)` / `exportparts` matching.
    pub fn rule_match_sets_outer_within(
        &self,
        root: NodeId,
        rule_selectors: &[&str],
    ) -> RuleMatchSets {
        let (index, _) = get_or_compile_rule_index(
            self,
            rule_selectors,
            selectors_fingerprint(rule_selectors),
            self.is_quirks(),
        );
        let mut probe_ids = Vec::new();
        {
            let inner = self.borrow_inner();
            collect_within_probe_ids_scoped_inner(
                &inner,
                root,
                index.has_part_rules,
                &mut probe_ids,
                None,
            );
        }
        let mut hits: HashMap<usize, Vec<(usize, u32)>> = HashMap::new();
        let mut pseudo_hits: HashMap<usize, [Vec<(usize, u32)>; 2]> = HashMap::new();
        self.probe_elements_into_scoped(&index, probe_ids, true, &mut hits, &mut pseudo_hits);
        RuleMatchSets {
            hits,
            specificity: index.specificity.clone(),
            pseudo_hits,
        }
    }

    /// Tree-scoped matching for shadow `<style>` and `shadowRoot.adoptedStyleSheets`
    /// rules (W3C CSS Scoping Module Level 1 §3.1):
    /// - Sets `MatchingContext::with_shadow_host(Some(host))` per shadow root.
    /// - Probes `host` with `with_featureless(true)` so only `:host`, `:host(...)`,
    ///   and `:host-context(...)` match the shadow host (`div` / `*` do not).
    /// - Probes each shadow root's own descendants normally (supporting `:host(...) .inner`).
    /// - Probes light-tree elements assigned to `<slot>`s inside each shadow root
    ///   solely against `::slotted(...)` selectors.
    pub fn rule_match_sets_for_shadow_roots(
        &self,
        shadow_roots: &[NodeId],
        rule_selectors: &[&str],
    ) -> RuleMatchSets {
        let (index, _) = get_or_compile_rule_index(
            self,
            rule_selectors,
            selectors_fingerprint(rule_selectors),
            self.is_quirks(),
        );
        let (host_rules, host_desc_rules, any_neg_host_desc, slotted_rules) =
            classify_shadow_rules(&index, rule_selectors);
        let quirks_mode = self.selector_quirks_mode();
        let mut caches = diting_selectors::context::SelectorCaches::default();
        let mut desc_buf = Vec::new();
        let mut hits: HashMap<usize, Vec<(usize, u32)>> = HashMap::new();
        let mut pseudo_hits: HashMap<usize, [Vec<(usize, u32)>; 2]> = HashMap::new();

        for &sr in shadow_roots {
            self.probe_single_shadow_root_into(
                &index,
                &host_rules,
                &host_desc_rules,
                any_neg_host_desc,
                &slotted_rules,
                sr,
                quirks_mode,
                &mut caches,
                &mut desc_buf,
                &mut hits,
                &mut pseudo_hits,
            );
        }

        for rule_hits in hits.values_mut().chain(
            pseudo_hits
                .values_mut()
                .flat_map(|rule_slots| rule_slots.iter_mut()),
        ) {
            rule_hits.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
            rule_hits.dedup_by_key(|(i, _)| *i);
        }
        RuleMatchSets {
            hits,
            specificity: index.specificity.clone(),
            pseudo_hits,
        }
    }

    /// Batch-probe a slice of shadow roots sharing one stylesheet, reusing one
    /// cached compiled [`RuleIndex`] and `SelectorCaches` while emitting exact
    /// per-shadow-root `(sr, host_id, &hits, &pseudo_hits)` callbacks for
    /// incremental shadow-scoped style trees.
    pub fn probe_shadow_roots_batch(
        &self,
        shadow_roots: &[NodeId],
        rule_selectors: &[&str],
        mut on_root: impl FnMut(
            NodeId,
            NodeId,
            &HashMap<usize, Vec<(usize, u32)>>,
            &HashMap<usize, [Vec<(usize, u32)>; 2]>,
        ),
    ) {
        if shadow_roots.is_empty() || rule_selectors.is_empty() {
            return;
        }
        let (index, _) = get_or_compile_rule_index(
            self,
            rule_selectors,
            selectors_fingerprint(rule_selectors),
            self.is_quirks(),
        );
        let (host_rules, host_desc_rules, any_neg_host_desc, slotted_rules) =
            classify_shadow_rules(&index, rule_selectors);
        let quirks_mode = self.selector_quirks_mode();
        let mut caches = diting_selectors::context::SelectorCaches::default();
        let mut desc_buf = Vec::new();
        let mut hits: HashMap<usize, Vec<(usize, u32)>> = HashMap::new();
        let mut pseudo_hits: HashMap<usize, [Vec<(usize, u32)>; 2]> = HashMap::new();

        for &sr in shadow_roots {
            hits.clear();
            pseudo_hits.clear();
            let Some(host_id) = self.probe_single_shadow_root_into(
                &index,
                &host_rules,
                &host_desc_rules,
                any_neg_host_desc,
                &slotted_rules,
                sr,
                quirks_mode,
                &mut caches,
                &mut desc_buf,
                &mut hits,
                &mut pseudo_hits,
            ) else {
                continue;
            };
            for rule_hits in hits.values_mut().chain(
                pseudo_hits
                    .values_mut()
                    .flat_map(|rule_slots| rule_slots.iter_mut()),
            ) {
                rule_hits.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
                rule_hits.dedup_by_key(|(i, _)| *i);
            }
            on_root(sr, host_id, &hits, &pseudo_hits);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn probe_single_shadow_root_into(
        &self,
        index: &RuleIndex,
        host_rules: &[usize],
        host_desc_rules: &[usize],
        any_neg_host_desc: bool,
        slotted_rules: &[usize],
        sr: NodeId,
        quirks_mode: diting_selectors::context::QuirksMode,
        caches: &mut diting_selectors::context::SelectorCaches,
        desc_buf: &mut Vec<NodeId>,
        hits: &mut HashMap<usize, Vec<(usize, u32)>>,
        pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
    ) -> Option<NodeId> {
        let host_id = self.shadow_host(sr)?;
        let host_el = DomElement::new(self, host_id);
        // 1. Featureless host probe (`:host`, `:host(...)`, `:host-context(...)`).
        if !host_rules.is_empty() && self.with_node(host_id, |n| n.is_element()).unwrap_or(false) {
            let mut ctx = MatchingContext::new(
                MatchingMode::Normal,
                None,
                caches,
                quirks_mode,
                NeedsSelectorFlags::No,
                MatchingForInvalidation::No,
            );
            ctx.with_shadow_host(Some(host_el), |ctx| {
                ctx.with_featureless(true, |ctx| {
                    probe_shadow_rules(
                        index,
                        host_rules,
                        host_id,
                        host_el,
                        ctx,
                        false,
                        hits,
                        pseudo_hits,
                    );
                });
            });
        }

        // 2. Shadow tree descendants probe.
        {
            let inner = self.borrow_inner();
            collect_shadow_desc_elems_inner(&inner, sr, desc_buf);
        }
        if !desc_buf.is_empty() {
            if !any_neg_host_desc {
                // Fast path: run full `FastListPlan` + `FastAncestorBloom` +
                // `SiblingShareCache` across all shadow descendants (zero
                // per-node `RefCell` borrows), then evaluate only the rare
                // descendant-`:host` rules (e.g. `:host(.done) label`) under
                // `ctx.with_shadow_host(Some(host_el))`.
                self.probe_elements_into_scoped(
                    index,
                    desc_buf.iter().copied(),
                    false,
                    hits,
                    pseudo_hits,
                );
                if !host_desc_rules.is_empty() {
                    let mut anc_bloom = AncestorBloom::new();
                    for &desc_id in desc_buf.iter() {
                        let parent_elem = self
                            .with_node(desc_id, |n| n.parent)
                            .flatten()
                            .filter(|&p| self.with_node(p, |pn| pn.is_element()).unwrap_or(false));
                        anc_bloom.sync_to_parent(self, parent_elem);
                        let mut ctx = MatchingContext::new(
                            MatchingMode::Normal,
                            Some(anc_bloom.filter()),
                            caches,
                            quirks_mode,
                            NeedsSelectorFlags::No,
                            MatchingForInvalidation::No,
                        );
                        let element = DomElement::new(self, desc_id);
                        ctx.with_shadow_host(Some(host_el), |ctx| {
                            probe_shadow_rules(
                                index,
                                host_desc_rules,
                                desc_id,
                                element,
                                ctx,
                                false,
                                hits,
                                pseudo_hits,
                            );
                        });
                    }
                }
            } else {
                let mut anc_bloom = AncestorBloom::new();
                let mut candidates: Vec<usize> = Vec::new();
                for &desc_id in desc_buf.iter() {
                    candidates.clear();
                    let mut need_sort = false;
                    let raw_parent = self.with_node(desc_id, |n| {
                        let name = n.as_element()?;
                        need_sort = index.buckets.probe_element(
                            n,
                            name.local.as_str(),
                            index.quirks,
                            false,
                            &mut candidates,
                        );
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
                    let parent_elem = raw_parent
                        .filter(|&p| self.with_node(p, |pn| pn.is_element()).unwrap_or(false));
                    anc_bloom.sync_to_parent(self, parent_elem);
                    let mut ctx = MatchingContext::new(
                        MatchingMode::Normal,
                        Some(anc_bloom.filter()),
                        caches,
                        quirks_mode,
                        NeedsSelectorFlags::No,
                        MatchingForInvalidation::No,
                    );
                    let element = DomElement::new(self, desc_id);
                    ctx.with_shadow_host(Some(host_el), |ctx| {
                        for &ri in &candidates {
                            let rh = &index.rule_hashes[ri];
                            if let Some(list) = index.rules[ri].plain.as_ref()
                                && let Some(spec) = matched_selector_specificity(
                                    list, &rh.plain, element, ctx, false,
                                )
                            {
                                record_hit(hits.entry(ri).or_default(), desc_id.index(), spec);
                                for &f in index.dup_followers_of(ri) {
                                    record_hit(hits.entry(f).or_default(), desc_id.index(), spec);
                                }
                            }
                            if let Some(routing) = index.rules[ri].routing.as_ref() {
                                let slots = [
                                    (routing.before.as_ref(), rh.before.as_slice()),
                                    (routing.after.as_ref(), rh.after.as_slice()),
                                ];
                                for (slot, (list, hashes)) in slots.into_iter().enumerate() {
                                    if let Some(list) = list
                                        && let Some(spec) = matched_selector_specificity(
                                            list, hashes, element, ctx, false,
                                        )
                                    {
                                        record_hit(
                                            &mut pseudo_hits.entry(ri).or_default()[slot],
                                            desc_id.index(),
                                            spec,
                                        );
                                        for &f in index.dup_followers_of(ri) {
                                            record_hit(
                                                &mut pseudo_hits.entry(f).or_default()[slot],
                                                desc_id.index(),
                                                spec,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
            }
        }

        // 3. Slotted light-tree elements assigned to `<slot>`s inside `sr`
        //    (`::slotted(...)` selectors only).
        if !slotted_rules.is_empty() {
            let mut slotted_els: Vec<NodeId> = Vec::new();
            let mut slotted_seen: HashSet<NodeId> = HashSet::new();
            for slot_id in self.slots_in_shadow_root(sr) {
                if let Some(assigned) = self.assigned_nodes(slot_id) {
                    for n in assigned {
                        if self.with_node(n, |nd| nd.is_element()).unwrap_or(false)
                            && slotted_seen.insert(n)
                        {
                            slotted_els.push(n);
                        }
                    }
                }
            }
            for sl_id in slotted_els {
                let sl_el = DomElement::new(self, sl_id);
                let mut ctx = MatchingContext::new(
                    MatchingMode::Normal,
                    None,
                    caches,
                    quirks_mode,
                    NeedsSelectorFlags::No,
                    MatchingForInvalidation::No,
                );
                ctx.with_shadow_host(Some(host_el), |ctx| {
                    probe_shadow_rules(
                        index,
                        slotted_rules,
                        sl_id,
                        sl_el,
                        ctx,
                        true,
                        hits,
                        pseudo_hits,
                    );
                });
            }
        }
        Some(host_id)
    }
}

#[allow(clippy::too_many_arguments)]
fn probe_shadow_rules(
    index: &RuleIndex,
    rule_indices: &[usize],
    node_id: NodeId,
    element: DomElement<'_>,
    ctx: &mut MatchingContext<DitingSelector>,
    slotted_only: bool,
    hits: &mut HashMap<usize, Vec<(usize, u32)>>,
    pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
) {
    for &ri in rule_indices {
        let rule = &index.rules[ri];
        if let Some(list) = rule.plain.as_ref()
            && let Some(spec) = matched_shadow_specificity(list, element, ctx, slotted_only)
        {
            record_hit(hits.entry(ri).or_default(), node_id.index(), spec);
        }
        if let Some(routing) = rule.routing.as_ref() {
            for (slot, list_opt) in [routing.before.as_ref(), routing.after.as_ref()]
                .into_iter()
                .enumerate()
            {
                if let Some(list) = list_opt
                    && let Some(spec) = matched_shadow_specificity(list, element, ctx, slotted_only)
                {
                    record_hit(
                        &mut pseudo_hits.entry(ri).or_default()[slot],
                        node_id.index(),
                        spec,
                    );
                }
            }
        }
    }
}

#[inline]
fn record_hit(vec: &mut Vec<(usize, u32)>, idx: usize, spec: u32) {
    vec.push((idx, spec));
}

fn matched_shadow_specificity(
    selector_list: &SelectorList<DitingSelector>,
    element: DomElement<'_>,
    context: &mut MatchingContext<DitingSelector>,
    slotted_only: bool,
) -> Option<u32> {
    let mut best: Option<u32> = None;
    for selector in selector_list.slice() {
        if slotted_only && !selector_has_slotted(selector) {
            continue;
        }
        let spec = selector.specificity();
        if best.is_some_and(|b| spec <= b) {
            continue;
        }
        if diting_selectors::matching::matches_selector(selector, 0, None, element, context) {
            best = Some(spec);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use crate::{ShadowRootMode, parse_html};

    #[test]
    fn round32_outer_document_incremental_matches_full_and_shadow_filters_host_slotted() {
        let dom = parse_html(
            r#"<html><body>
                <div id="light" class="item">Light</div>
                <x-card id="host" class="active"><span slot="title" class="sl">Slotted</span></x-card>
            </body></html>"#,
        );
        let host = dom.query_selector("#host").unwrap().unwrap();
        let light = dom.query_selector("#light").unwrap().unwrap();
        let slotted = dom.query_selector("span.sl").unwrap().unwrap();
        let sr = dom.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let frag =
            parse_html(r#"<p part="label" class="item inner">Inner</p><slot name="title"></slot>"#);
        let p_src = frag.query_selector("p").unwrap().unwrap();
        let slot_src = frag.query_selector("slot").unwrap().unwrap();
        let p = dom.new_node(frag.get_node(p_src).unwrap().data);
        let slot = dom.new_node(frag.get_node(slot_src).unwrap().data);
        dom.append_child(sr, p);
        dom.append_child(sr, slot);

        // 1. Outer-document incremental without ::part rules skips shadow descendants cleanly.
        let rules_no_part = [".item", ".active", ".extra"];
        let full0 = dom.rule_match_sets_outer_document(&rules_no_part);
        let inc0 = dom.rule_match_sets_outer_document_incremental(&rules_no_part, 101);
        assert_eq!(*inc0, full0);
        assert_eq!(inc0.hits.get(&0).map(|v| v.len()), Some(1));
        assert_eq!(inc0.hits[&0][0].0, light.index());

        // Mutate light DOM and verify incremental stays bit-for-bit identical to fresh full match.
        dom.set_attribute_noted(light, "class", "item extra");
        let inc1 = dom.rule_match_sets_outer_document_incremental(&rules_no_part, 101);
        let full1 = dom.rule_match_sets_outer_document(&rules_no_part);
        assert_eq!(*inc1, full1);
        assert_eq!(inc1.hits.get(&2).map(|v| v.len()), Some(1));

        // 2. Outer-document incremental WITH ::part(...) still reaches shadow part elements.
        let rules_with_part = [".item", "x-card::part(label)"];
        let inc_part = dom.rule_match_sets_outer_document_incremental(&rules_with_part, 202);
        let full_part = dom.rule_match_sets_outer_document(&rules_with_part);
        assert_eq!(*inc_part, full_part);
        assert_eq!(inc_part.hits.get(&1).map(|v| v.len()), Some(1));
        assert_eq!(inc_part.hits[&1][0].0, p.index());

        // 3. Shadow-root matching with :host + ::slotted pre-filters matches accurately.
        let shadow_rules = [":host(.active)", ".inner", "::slotted(.sl)", ".unused"];
        let s_sets = dom.rule_match_sets_for_shadow_roots(&[sr], &shadow_rules);
        assert_eq!(s_sets.hits.get(&0).map(|v| v[0].0), Some(host.index()));
        assert_eq!(s_sets.hits.get(&1).map(|v| v[0].0), Some(p.index()));
        assert_eq!(s_sets.hits.get(&2).map(|v| v[0].0), Some(slotted.index()));
        assert!(!s_sets.hits.contains_key(&3));
    }
}
