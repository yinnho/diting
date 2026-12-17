//! Shadow-tree scoped rule matching (`:host`, `:host(...)`, `:host-context(...)`,
//! `::slotted(...)`, and tree-scoped shadow descendants), W3C CSS Scoping L1 §3.1.

use std::collections::HashMap;

use diting_selectors::matching::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags,
};
use diting_selectors::parser::SelectorList;

use super::bloom::AncestorBloom;
use super::match_index::{matched_selector_specificity, RuleMatchSets};
use super::rule_compile::selector_has_slotted;
use super::{DitingSelector, DomElement};
use crate::tree::{DomTree, NodeId};

fn contains_ascii_ci(haystack: &str, needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle_lower.len())
        .any(|w| w.eq_ignore_ascii_case(needle_lower))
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
        let index = self.compile_rule_index(rule_selectors);
        let host_rules: Vec<usize> = rule_selectors
            .iter()
            .enumerate()
            .filter_map(|(ri, sel)| contains_ascii_ci(sel, b":host").then_some(ri))
            .collect();
        let slotted_rules: Vec<usize> = rule_selectors
            .iter()
            .enumerate()
            .filter_map(|(ri, sel)| contains_ascii_ci(sel, b"::slotted").then_some(ri))
            .collect();
        let quirks_mode = self.selector_quirks_mode();
        let mut caches = diting_selectors::context::SelectorCaches::default();
        let mut hits: HashMap<usize, Vec<(usize, u32)>> = HashMap::new();
        let mut pseudo_hits: HashMap<usize, [Vec<(usize, u32)>; 2]> = HashMap::new();

        for &sr in shadow_roots {
            let Some(host_id) = self.shadow_host(sr) else {
                continue;
            };
            let host_el = DomElement::new(self, host_id);
            // 1. Featureless host probe (`:host`, `:host(...)`, `:host-context(...)`).
            if !host_rules.is_empty()
                && self.with_node(host_id, |n| n.is_element()).unwrap_or(false)
            {
                let mut ctx = MatchingContext::new(
                    MatchingMode::Normal,
                    None,
                    &mut caches,
                    quirks_mode,
                    NeedsSelectorFlags::No,
                    MatchingForInvalidation::No,
                );
                ctx.with_shadow_host(Some(host_el), |ctx| {
                    ctx.with_featureless(true, |ctx| {
                        for &ri in &host_rules {
                            let rule = &index.rules[ri];
                            if let Some(list) = rule.plain.as_ref() {
                                if let Some(spec) =
                                    matched_shadow_specificity(list, host_el, ctx, false)
                                {
                                    record_hit(hits.entry(ri).or_default(), host_id.index(), spec);
                                }
                            }
                            if let Some(routing) = rule.routing.as_ref() {
                                for (slot, list_opt) in
                                    [routing.before.as_ref(), routing.after.as_ref()]
                                        .into_iter()
                                        .enumerate()
                                {
                                    if let Some(list) = list_opt {
                                        if let Some(spec) =
                                            matched_shadow_specificity(list, host_el, ctx, false)
                                        {
                                            record_hit(
                                                &mut pseudo_hits.entry(ri).or_default()[slot],
                                                host_id.index(),
                                                spec,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    });
                });
            }

            // 2. Shadow tree descendants probe.
            let mut anc_bloom = AncestorBloom::new();
            let mut candidates: Vec<usize> = Vec::new();
            for desc_id in self.descendants(sr) {
                candidates.clear();
                let raw_parent = self.with_node(desc_id, |n| {
                    let name = n.as_element()?;
                    candidates.extend(index.unkeyed.iter().map(|&r| r as usize));
                    let mut probe = |bucket: &HashMap<String, Vec<u32>>, key: &str| {
                        if let Some(rules) = bucket.get(key) {
                            candidates.extend(rules.iter().map(|&r| r as usize));
                        }
                    };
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
                candidates.sort_unstable();
                candidates.dedup();
                let parent_elem = raw_parent
                    .filter(|&p| self.with_node(p, |pn| pn.is_element()).unwrap_or(false));
                anc_bloom.sync_to_parent(self, parent_elem);
                let mut ctx = MatchingContext::new(
                    MatchingMode::Normal,
                    Some(anc_bloom.filter()),
                    &mut caches,
                    quirks_mode,
                    NeedsSelectorFlags::No,
                    MatchingForInvalidation::No,
                );
                let element = DomElement::new(self, desc_id);
                ctx.with_shadow_host(Some(host_el), |ctx| {
                    for &ri in &candidates {
                        let rh = &index.rule_hashes[ri];
                        if let Some(list) = index.rules[ri].plain.as_ref() {
                            if let Some(spec) =
                                matched_selector_specificity(list, &rh.plain, element, ctx, false)
                            {
                                record_hit(hits.entry(ri).or_default(), desc_id.index(), spec);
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
                                        list, hashes, element, ctx, false,
                                    ) {
                                        record_hit(
                                            &mut pseudo_hits.entry(ri).or_default()[slot],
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

            // 3. Slotted light-tree elements assigned to `<slot>`s inside `sr`
            //    (`::slotted(...)` selectors only).
            if slotted_rules.is_empty() {
                continue;
            }
            let mut slotted_els: Vec<NodeId> = Vec::new();
            for slot_id in self.slots_in_shadow_root(sr) {
                if let Some(assigned) = self.assigned_nodes(slot_id) {
                    for n in assigned {
                        if self.with_node(n, |nd| nd.is_element()).unwrap_or(false)
                            && !slotted_els.contains(&n)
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
                    &mut caches,
                    quirks_mode,
                    NeedsSelectorFlags::No,
                    MatchingForInvalidation::No,
                );
                ctx.with_shadow_host(Some(host_el), |ctx| {
                    for &ri in &slotted_rules {
                        let rule = &index.rules[ri];
                        if let Some(list) = rule.plain.as_ref() {
                            if let Some(spec) = matched_shadow_specificity(list, sl_el, ctx, true) {
                                record_hit(hits.entry(ri).or_default(), sl_id.index(), spec);
                            }
                        }
                        if let Some(routing) = rule.routing.as_ref() {
                            for (slot, list_opt) in
                                [routing.before.as_ref(), routing.after.as_ref()]
                                    .into_iter()
                                    .enumerate()
                            {
                                if let Some(list) = list_opt {
                                    if let Some(spec) =
                                        matched_shadow_specificity(list, sl_el, ctx, true)
                                    {
                                        record_hit(
                                            &mut pseudo_hits.entry(ri).or_default()[slot],
                                            sl_id.index(),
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

        for rule_hits in hits.values_mut().chain(
            pseudo_hits
                .values_mut()
                .flat_map(|rule_slots| rule_slots.iter_mut()),
        ) {
            rule_hits.sort_unstable_by_key(|&(i, _)| i);
        }
        RuleMatchSets {
            hits,
            specificity: index.specificity,
            pseudo_hits,
        }
    }
}

fn record_hit(vec: &mut Vec<(usize, u32)>, idx: usize, spec: u32) {
    if let Some((_, existing)) = vec.iter_mut().find(|(i, _)| *i == idx) {
        if spec > *existing {
            *existing = spec;
        }
    } else {
        vec.push((idx, spec));
    }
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
    use crate::{parse_html, ShadowRootMode};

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
