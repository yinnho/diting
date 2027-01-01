//! High-throughput shadow-root batch selector probing & dirty-subset reprobe.
//!
//! Provides:
//! 1. A dedicated 64-entry thread-local `SHADOW_RULE_INDEX_CACHE` keyed by
//!    `(css_key, quirks, rules_len, first_hash, last_hash)` storing the
//!    compiled [`RuleIndex`], pre-classified `:host` / `:host(...) ...` /
//!    `::slotted` rule lists, pre-built [`SubBuckets`] for `host_desc_rules`,
//!    and safety flags (eliminating `RULE_INDEX_LRU` thrashing on pages with
//!    25+ custom-element stylesheets like Speedometer 3.1 `Perf-Dashboard`).
//! 2. Bucketed `host_desc_rules` evaluation (skipping non-matching tags/classes
//!    and gated `:focus` rules with zero `RefCell` churn).
//! 3. An 8-slot per-batch cross-ShadowRoot descendant template cache so 100
//!    structurally identical `<todo-item>` shadow roots (`TodoMVC-Lit-Complex`,
//!    `TodoMVC-WebComponents`) evaluate non-`:host` descendant rules once and
//!    replay hits directly for roots #2..#100 with exact attribute/state parity.
//! 4. Element-scoped dirty-subset shadow reprobe (`try_probe_shadow_root_dirty_subset`)
//!    so nested-shadow mutations skip clean ancestor shadow roots in O(depth)
//!    and single-element mutations inside large shadow roots only re-probe the
//!    dirty subtree.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash as _, Hasher as _};

use diting_html5ever::{LocalName, Namespace, ns};
use diting_selectors::context::{QuirksMode, SelectorCaches};
use diting_selectors::matching::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags,
};
use diting_selectors::parser::SelectorList;
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};

use super::super::super::bloom::AncestorBloom;
use super::super::super::rule_compile::selector_has_slotted;
use super::super::super::rule_deps::RuleDepTables;
use super::super::super::{DitingSelector, DomElement};
use super::super::fast_match::active_tree_state_inner;
use super::super::matched_selector_specificity;
use super::{RuleIndex, SubBuckets};
use crate::tree::{
    DIRTY_MATCH_DESCENDANT, DIRTY_MATCH_SELF, DIRTY_STYLE_DESCENDANT, DIRTY_STYLE_SELF,
    DIRTY_STYLE_SUBTREE, DomTree, DomTreeInner, NodeData, NodeId,
};

#[path = "shadow_batch_meta.rs"]
mod meta;
use meta::{ShadowRuleMeta, get_or_compile_shadow_index};

const BATCH_TEMPLATE_CAP: usize = 8;
const MAX_TEMPLATE_DESC_ELEMS: usize = 64;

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

#[allow(clippy::too_many_arguments)]
fn probe_shadow_rules_list(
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

/// Evaluate `host_desc_rules` over `elems` using pre-built `SubBuckets`,
/// filtering non-matching tags/classes/attrs and gated `:focus` rules under a
/// single `DomTreeInner` borrow before creating any `DomElement` or bloom.
#[allow(clippy::too_many_arguments)]
fn probe_host_desc_bucketed(
    tree: &DomTree,
    index: &RuleIndex,
    sub: &SubBuckets,
    host_el: DomElement<'_>,
    elems: &[NodeId],
    quirks_mode: QuirksMode,
    caches: &mut SelectorCaches,
    hits: &mut HashMap<usize, Vec<(usize, u32)>>,
    pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
) {
    let mut work: Vec<(NodeId, Option<NodeId>, usize, usize)> = Vec::new();
    let mut cand_pool: Vec<u32> = Vec::new();
    let mut elem_cands: Vec<u32> = Vec::new();
    {
        let inner = tree.borrow_inner();
        let active_state = active_tree_state_inner(&inner);
        let focused_node = inner.focused_node;
        let has_gated = !sub.buckets.unkeyed_gated.is_empty();
        for &desc_id in elems {
            let Some(Some(n)) = inner.nodes.get(desc_id.index()) else {
                continue;
            };
            let NodeData::Element { name, attrs, .. } = &n.data else {
                continue;
            };
            elem_cands.clear();
            if has_gated {
                for g in &sub.buckets.unkeyed_gated {
                    let focus_ok = !g.subj_focus_only || focused_node == Some(desc_id);
                    if focus_ok && (g.req_state & !active_state) == 0 {
                        elem_cands.push(g.ri);
                    }
                }
            }
            let (need_sort, _, _) = sub.buckets.probe_element_with_attrs(
                &name.local,
                attrs,
                index.quirks,
                false,
                &mut elem_cands,
            );
            if elem_cands.is_empty() {
                continue;
            }
            if need_sort || has_gated {
                elem_cands.sort_unstable();
                elem_cands.dedup();
            }
            let parent_elem = n.parent.filter(|&p| {
                inner
                    .nodes
                    .get(p.index())
                    .and_then(Option::as_ref)
                    .is_some_and(|pn| pn.is_element())
            });
            let start = cand_pool.len();
            cand_pool.extend_from_slice(&elem_cands);
            work.push((desc_id, parent_elem, start, cand_pool.len()));
        }
    }

    if work.is_empty() {
        return;
    }

    let mut anc_bloom = AncestorBloom::new();
    for (desc_id, parent_elem, start, end) in work {
        let bloom_opt = if parent_elem.is_some() {
            anc_bloom.sync_to_parent(tree, parent_elem);
            Some(anc_bloom.filter())
        } else {
            None
        };
        let mut ctx = MatchingContext::new(
            MatchingMode::Normal,
            bloom_opt,
            caches,
            quirks_mode,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        let element = DomElement::new(tree, desc_id);
        ctx.with_shadow_host(Some(host_el), |ctx| {
            for &rep_u32 in &cand_pool[start..end] {
                let rep = rep_u32 as usize;
                let rule = &index.rules[rep];
                if let Some(list) = rule.plain.as_ref()
                    && let Some(spec) = matched_shadow_specificity(list, element, ctx, false)
                {
                    if let Some(targets) = sub.sub_targets.get(&rep) {
                        for &t in targets.iter() {
                            record_hit(hits.entry(t).or_default(), desc_id.index(), spec);
                        }
                    } else {
                        record_hit(hits.entry(rep).or_default(), desc_id.index(), spec);
                    }
                }
                if let Some(routing) = rule.routing.as_ref() {
                    for (slot, list_opt) in [routing.before.as_ref(), routing.after.as_ref()]
                        .into_iter()
                        .enumerate()
                    {
                        if let Some(list) = list_opt
                            && let Some(spec) =
                                matched_shadow_specificity(list, element, ctx, false)
                        {
                            if let Some(targets) = sub.sub_targets.get(&rep) {
                                for &t in targets.iter() {
                                    record_hit(
                                        &mut pseudo_hits.entry(t).or_default()[slot],
                                        desc_id.index(),
                                        spec,
                                    );
                                }
                            } else {
                                record_hit(
                                    &mut pseudo_hits.entry(rep).or_default()[slot],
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

#[derive(PartialEq, Eq)]
struct ElemTemplateSig {
    parent_pos: i32,
    ns: Namespace,
    local: LocalName,
    live_flags: u8,
    attrs: Vec<(Namespace, LocalName, String)>,
}

type TemplateRuleHits = (usize, Vec<(u16, u32)>);
type TemplatePseudoHits = (usize, [Vec<(u16, u32)>; 2]);

struct ShadowDescTemplate {
    sig_hash: u64,
    elems: Vec<ElemTemplateSig>,
    normal_hits: Vec<TemplateRuleHits>,
    pseudo_hits: Vec<TemplatePseudoHits>,
}

#[inline]
fn is_selector_state_html_attr(local: &str) -> bool {
    matches!(
        local,
        "type"
            | "checked"
            | "disabled"
            | "readonly"
            | "required"
            | "selected"
            | "multiple"
            | "open"
            | "href"
            | "hidden"
            | "placeholder"
            | "dir"
            | "lang"
            | "xml:lang"
            | "tabindex"
            | "contenteditable"
            | "inert"
            | "popover"
            | "is"
            | "slot"
    )
}

#[inline]
fn attr_referenced_by_deps(deps: &RuleDepTables, attr_local: &str) -> bool {
    let len_bit = 1u64 << attr_local.len().min(63);
    if (deps.all_attr_len_mask & len_bit) == 0 {
        return false;
    }
    if attr_local.bytes().all(|b| !b.is_ascii_uppercase()) {
        if (deps.all_attr_bloom & RuleDepTables::attr_bloom_bit(attr_local)) == 0 {
            return false;
        }
        deps.dep_attr.contains_key(attr_local)
            || deps.dep_attr_desc.contains_key(attr_local)
            || deps.dep_attr_sib.contains_key(attr_local)
    } else {
        let lower = attr_local.to_ascii_lowercase();
        if (deps.all_attr_bloom & RuleDepTables::attr_bloom_bit(&lower)) == 0 {
            return false;
        }
        deps.dep_attr.contains_key(lower.as_str())
            || deps.dep_attr_desc.contains_key(lower.as_str())
            || deps.dep_attr_sib.contains_key(lower.as_str())
    }
}

#[inline]
fn node_is_css_empty_inner(inner: &DomTreeInner, id: NodeId) -> bool {
    let Some(Some(n)) = inner.nodes.get(id.index()) else {
        return true;
    };
    let mut cur = n.first_child;
    while let Some(cid) = cur {
        let Some(Some(cn)) = inner.nodes.get(cid.index()) else {
            break;
        };
        match &cn.data {
            NodeData::Element { .. } => return false,
            NodeData::Text { contents } if !contents.is_empty() => return false,
            _ => {}
        }
        cur = cn.next_sibling;
    }
    true
}

/// Collect shadow-tree element descendants in pre-order DFS along with each
/// element's parent index in `desc_buf` (`-1` for direct children of `sr`).
fn collect_shadow_desc_with_parents(
    inner: &DomTreeInner,
    sr: NodeId,
    desc_buf: &mut Vec<NodeId>,
    parent_pos_buf: &mut Vec<i32>,
) {
    desc_buf.clear();
    parent_pos_buf.clear();
    let Some(Some(root_node)) = inner.nodes.get(sr.index()) else {
        return;
    };
    let mut stack: Vec<(NodeId, i32)> = Vec::with_capacity(32);
    let mut c = root_node.last_child;
    while let Some(cid) = c {
        stack.push((cid, -1));
        c = inner
            .nodes
            .get(cid.index())
            .and_then(Option::as_ref)
            .and_then(|n| n.prev_sibling);
    }
    while let Some((id, ppos)) = stack.pop() {
        let Some(Some(n)) = inner.nodes.get(id.index()) else {
            continue;
        };
        let next_ppos = if n.is_element() {
            let my_pos = desc_buf.len() as i32;
            desc_buf.push(id);
            parent_pos_buf.push(ppos);
            my_pos
        } else {
            ppos
        };
        let mut child = n.last_child;
        while let Some(cid) = child {
            stack.push((cid, next_ppos));
            child = inner
                .nodes
                .get(cid.index())
                .and_then(Option::as_ref)
                .and_then(|cn| cn.prev_sibling);
        }
    }
}

fn collect_active_interaction_chain(inner: &DomTreeInner) -> FxHashSet<NodeId> {
    let mut set = FxHashSet::default();
    let seeds = [
        inner.focused_node,
        inner.hovered_node,
        inner.active_node,
        inner.active_control,
    ];
    let cap = inner.nodes.len().saturating_add(16);
    for seed in seeds.into_iter().flatten() {
        let mut cur = Some(seed);
        for _ in 0..cap {
            let Some(id) = cur else { break };
            if !set.insert(id) {
                break;
            }
            cur = inner
                .nodes
                .get(id.index())
                .and_then(Option::as_ref)
                .and_then(|n| n.parent)
                .or_else(|| inner.shadow_roots.get(&id).map(|sr| sr.host));
        }
    }
    set
}

fn build_shadow_desc_sig(
    inner: &DomTreeInner,
    index: &RuleIndex,
    meta: &ShadowRuleMeta,
    desc_buf: &[NodeId],
    parent_pos_buf: &[i32],
    active_chain: &FxHashSet<NodeId>,
) -> Option<(u64, Vec<ElemTemplateSig>)> {
    if desc_buf.is_empty() || desc_buf.len() > MAX_TEMPLATE_DESC_ELEMS {
        return None;
    }
    let has_active = !active_chain.is_empty();
    let has_shadows = !inner.shadow_roots_by_host.is_empty();
    let mut hasher = FxHasher::with_seed(0x5348_4454_504c_3131usize);
    desc_buf.len().hash(&mut hasher);
    let mut elems = Vec::with_capacity(desc_buf.len());
    for (i, &id) in desc_buf.iter().enumerate() {
        if has_active && active_chain.contains(&id) {
            return None;
        }
        if has_shadows && inner.shadow_roots_by_host.contains_key(&id) {
            return None;
        }
        let Some(Some(n)) = inner.nodes.get(id.index()) else {
            return None;
        };
        let NodeData::Element {
            name,
            attrs,
            live_value,
            live_checked,
            live_indeterminate,
            ..
        } = &n.data
        else {
            return None;
        };
        let parent_pos = parent_pos_buf[i];
        let mut live_flags = match live_checked {
            None => 0u8,
            Some(false) => 1u8,
            Some(true) => 2u8,
        };
        if *live_indeterminate {
            live_flags |= 1 << 2;
        }
        if meta.reads_placeholder_shown {
            let val_empty = match live_value.as_deref() {
                Some(v) => v.is_empty(),
                None => attrs
                    .iter()
                    .find(|a| a.name.ns.is_empty() && a.name.local.as_str() == "value")
                    .is_none_or(|a| a.value.is_empty()),
            };
            if val_empty {
                live_flags |= 1 << 3;
            }
        }
        if meta.reads_empty && node_is_css_empty_inner(inner, id) {
            live_flags |= 1 << 4;
        }
        parent_pos.hash(&mut hasher);
        name.ns.hash(&mut hasher);
        name.local.hash(&mut hasher);
        live_flags.hash(&mut hasher);

        let is_html = name.ns == ns!(html);
        let mut sig_attrs = Vec::new();
        for a in attrs {
            let loc = a.name.local.as_str();
            let keep = match loc {
                "class" => true,
                "id" => meta.reads_id,
                "style" => index.any_rule_reads_style_attr,
                "value" => {
                    meta.reads_placeholder_shown || attr_referenced_by_deps(&index.deps, loc)
                }
                _ => {
                    (is_html && a.name.ns.is_empty() && is_selector_state_html_attr(loc))
                        || (!is_html && loc == "href")
                        || attr_referenced_by_deps(&index.deps, loc)
                }
            };
            if keep {
                a.name.ns.hash(&mut hasher);
                a.name.local.hash(&mut hasher);
                a.value.as_str().hash(&mut hasher);
                sig_attrs.push((a.name.ns.clone(), a.name.local.clone(), a.value.to_string()));
            }
        }
        sig_attrs.len().hash(&mut hasher);
        elems.push(ElemTemplateSig {
            parent_pos,
            ns: name.ns.clone(),
            local: name.local.clone(),
            live_flags,
            attrs: sig_attrs,
        });
    }
    Some((hasher.finish(), elems))
}

fn replay_template(
    tpl: &ShadowDescTemplate,
    desc_buf: &[NodeId],
    hits: &mut HashMap<usize, Vec<(usize, u32)>>,
    pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
) {
    for (ri, list) in &tpl.normal_hits {
        let out = hits.entry(*ri).or_default();
        out.reserve(list.len());
        for &(pos, spec) in list {
            out.push((desc_buf[pos as usize].index(), spec));
        }
    }
    for (ri, [b_list, a_list]) in &tpl.pseudo_hits {
        let out = pseudo_hits.entry(*ri).or_default();
        if !b_list.is_empty() {
            out[0].reserve(b_list.len());
            for &(pos, spec) in b_list {
                out[0].push((desc_buf[pos as usize].index(), spec));
            }
        }
        if !a_list.is_empty() {
            out[1].reserve(a_list.len());
            for &(pos, spec) in a_list {
                out[1].push((desc_buf[pos as usize].index(), spec));
            }
        }
    }
}

fn capture_template(
    sig_hash: u64,
    elems: Vec<ElemTemplateSig>,
    desc_buf: &[NodeId],
    hits: &HashMap<usize, Vec<(usize, u32)>>,
    pseudo_hits: &HashMap<usize, [Vec<(usize, u32)>; 2]>,
) -> ShadowDescTemplate {
    let mut slot_to_pos: FxHashMap<usize, u16> =
        FxHashMap::with_capacity_and_hasher(desc_buf.len(), Default::default());
    for (pos, &id) in desc_buf.iter().enumerate() {
        slot_to_pos.insert(id.index(), pos as u16);
    }
    let mut normal_hits = Vec::with_capacity(hits.len());
    for (&ri, list) in hits {
        let mut mapped = Vec::with_capacity(list.len());
        for &(slot, spec) in list {
            if let Some(&pos) = slot_to_pos.get(&slot) {
                mapped.push((pos, spec));
            }
        }
        if !mapped.is_empty() {
            normal_hits.push((ri, mapped));
        }
    }
    let mut p_hits = Vec::with_capacity(pseudo_hits.len());
    for (&ri, [b, a]) in pseudo_hits {
        let mut mb = Vec::with_capacity(b.len());
        for &(slot, spec) in b {
            if let Some(&pos) = slot_to_pos.get(&slot) {
                mb.push((pos, spec));
            }
        }
        let mut ma = Vec::with_capacity(a.len());
        for &(slot, spec) in a {
            if let Some(&pos) = slot_to_pos.get(&slot) {
                ma.push((pos, spec));
            }
        }
        if !mb.is_empty() || !ma.is_empty() {
            p_hits.push((ri, [mb, ma]));
        }
    }
    ShadowDescTemplate {
        sig_hash,
        elems,
        normal_hits,
        pseudo_hits: p_hits,
    }
}

fn sort_dedup_hit_maps(
    hits: &mut HashMap<usize, Vec<(usize, u32)>>,
    pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
) {
    for rule_hits in hits.values_mut().chain(
        pseudo_hits
            .values_mut()
            .flat_map(|rule_slots| rule_slots.iter_mut()),
    ) {
        rule_hits.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
        rule_hits.dedup_by_key(|(i, _)| *i);
    }
}

impl DomTree {
    /// High-throughput shadow-root batch probe backed by a 64-entry dedicated
    /// `SHADOW_RULE_INDEX_CACHE`, bucketed `host_desc_rules`, and an 8-slot
    /// per-batch cross-ShadowRoot descendant template cache.
    ///
    /// Produces bit-for-bit identical `(sr, host_id, hits, pseudo_hits)` to
    /// [`DomTree::probe_shadow_roots_batch`].
    #[allow(clippy::too_many_arguments)]
    pub fn probe_shadow_roots_batch_fast<'a>(
        &self,
        shadow_roots: &[NodeId],
        css_key: u64,
        rules_len: usize,
        first_sel: &str,
        last_sel: &str,
        build_sels: impl FnOnce() -> Vec<&'a str>,
        mut on_root: impl FnMut(
            NodeId,
            NodeId,
            &HashMap<usize, Vec<(usize, u32)>>,
            &HashMap<usize, [Vec<(usize, u32)>; 2]>,
        ),
    ) {
        if shadow_roots.is_empty() || rules_len == 0 {
            return;
        }
        let cached =
            get_or_compile_shadow_index(self, css_key, rules_len, first_sel, last_sel, build_sels);
        let index = &cached.index;
        let meta = &cached.meta;
        let quirks_mode = self.selector_quirks_mode();
        let mut caches = SelectorCaches::default();
        let mut desc_buf: Vec<NodeId> = Vec::new();
        let mut parent_pos_buf: Vec<i32> = Vec::new();
        let mut hits: HashMap<usize, Vec<(usize, u32)>> = HashMap::new();
        let mut pseudo_hits: HashMap<usize, [Vec<(usize, u32)>; 2]> = HashMap::new();

        let use_templates = shadow_roots.len() >= 2
            && !meta.any_neg_host_desc
            && !meta.reads_tree_external_or_exact_live;
        let active_chain = if use_templates {
            let inner = self.borrow_inner();
            collect_active_interaction_chain(&inner)
        } else {
            FxHashSet::default()
        };
        let mut templates: Vec<ShadowDescTemplate> = Vec::new();
        let mut desc_only_hits: HashMap<usize, Vec<(usize, u32)>> = HashMap::new();
        let mut desc_only_pseudo: HashMap<usize, [Vec<(usize, u32)>; 2]> = HashMap::new();

        for &sr in shadow_roots {
            hits.clear();
            pseudo_hits.clear();
            let Some(host_id) = self.shadow_host(sr) else {
                continue;
            };
            let host_el = DomElement::new(self, host_id);

            // 1. Featureless host probe (`:host`, `:host(...)`, `:host-context(...)`).
            if !meta.host_rules.is_empty()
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
                        probe_shadow_rules_list(
                            index,
                            &meta.host_rules,
                            host_id,
                            host_el,
                            ctx,
                            false,
                            &mut hits,
                            &mut pseudo_hits,
                        );
                    });
                });
            }

            // 2. Shadow tree descendants probe.
            let mut template_sig: Option<(u64, Vec<ElemTemplateSig>)> = None;
            {
                let inner = self.borrow_inner();
                collect_shadow_desc_with_parents(&inner, sr, &mut desc_buf, &mut parent_pos_buf);
                if use_templates && !desc_buf.is_empty() {
                    template_sig = build_shadow_desc_sig(
                        &inner,
                        index,
                        meta,
                        &desc_buf,
                        &parent_pos_buf,
                        &active_chain,
                    );
                }
            }

            if !desc_buf.is_empty() {
                if !meta.any_neg_host_desc {
                    if let Some((sig_hash, elems_sig)) = template_sig {
                        if let Some(tpl) = templates
                            .iter()
                            .find(|t| t.sig_hash == sig_hash && t.elems == elems_sig)
                        {
                            replay_template(tpl, &desc_buf, &mut hits, &mut pseudo_hits);
                        } else if hits.is_empty() && pseudo_hits.is_empty() {
                            self.probe_elements_into_scoped(
                                index,
                                desc_buf.iter().copied(),
                                false,
                                &mut hits,
                                &mut pseudo_hits,
                            );
                            if templates.len() >= BATCH_TEMPLATE_CAP {
                                templates.remove(0);
                            }
                            templates.push(capture_template(
                                sig_hash,
                                elems_sig,
                                &desc_buf,
                                &hits,
                                &pseudo_hits,
                            ));
                        } else {
                            desc_only_hits.clear();
                            desc_only_pseudo.clear();
                            self.probe_elements_into_scoped(
                                index,
                                desc_buf.iter().copied(),
                                false,
                                &mut desc_only_hits,
                                &mut desc_only_pseudo,
                            );
                            let tpl = capture_template(
                                sig_hash,
                                elems_sig,
                                &desc_buf,
                                &desc_only_hits,
                                &desc_only_pseudo,
                            );
                            for (ri, list) in desc_only_hits.drain() {
                                hits.entry(ri).or_default().extend(list);
                            }
                            for (ri, [b, a]) in desc_only_pseudo.drain() {
                                let dst = pseudo_hits.entry(ri).or_default();
                                dst[0].extend(b);
                                dst[1].extend(a);
                            }
                            if templates.len() >= BATCH_TEMPLATE_CAP {
                                templates.remove(0);
                            }
                            templates.push(tpl);
                        }
                    } else {
                        self.probe_elements_into_scoped(
                            index,
                            desc_buf.iter().copied(),
                            false,
                            &mut hits,
                            &mut pseudo_hits,
                        );
                    }
                    if let Some(ref sub) = meta.host_desc_sub {
                        probe_host_desc_bucketed(
                            self,
                            index,
                            sub,
                            host_el,
                            &desc_buf,
                            quirks_mode,
                            &mut caches,
                            &mut hits,
                            &mut pseudo_hits,
                        );
                    }
                } else {
                    self.probe_shadow_desc_with_neg_host(
                        index,
                        host_el,
                        &desc_buf,
                        quirks_mode,
                        &mut caches,
                        &mut hits,
                        &mut pseudo_hits,
                    );
                }
            }

            // 3. Slotted light-tree elements assigned to `<slot>`s inside `sr`.
            if !meta.slotted_rules.is_empty() {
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
                        &mut caches,
                        quirks_mode,
                        NeedsSelectorFlags::No,
                        MatchingForInvalidation::No,
                    );
                    ctx.with_shadow_host(Some(host_el), |ctx| {
                        probe_shadow_rules_list(
                            index,
                            &meta.slotted_rules,
                            sl_id,
                            sl_el,
                            ctx,
                            true,
                            &mut hits,
                            &mut pseudo_hits,
                        );
                    });
                }
            }

            sort_dedup_hit_maps(&mut hits, &mut pseudo_hits);
            on_root(sr, host_id, &hits, &pseudo_hits);
        }
    }

    /// Attempt an element-scoped incremental reprobe of an existing `ShadowRoot`
    /// `sr` whose host, interaction state, and `<slot>`/`:host-context` inputs
    /// are unchanged.
    ///
    /// Returns `true` (and invokes `on_subset(host_id, &probed_slots, &hits, &pseudo_hits)`)
    /// when:
    /// - Zero nodes inside `sr` itself carry `self_bits` (dirty bit propagated
    ///   solely from a nested shadow root -> `probed_slots` is empty, 0 work!), OR
    /// - `!structural_change` and the shadow stylesheet has no sibling/`:has`/
    ///   form-ancestor/negated-host rules, so only dirty elements + their
    ///   descendants inside `sr` need purging and re-probing.
    ///
    /// Returns `false` when a full `sr` reprobe is required.
    #[allow(clippy::too_many_arguments)]
    pub fn try_probe_shadow_root_dirty_subset<'a>(
        &self,
        sr: NodeId,
        css_key: u64,
        rules_len: usize,
        first_sel: &str,
        last_sel: &str,
        build_sels: impl FnOnce() -> Vec<&'a str>,
        structural_change: bool,
        has_style_attr_sel: bool,
        on_subset: impl FnOnce(
            NodeId,
            &[usize],
            &HashMap<usize, Vec<(usize, u32)>>,
            &HashMap<usize, [Vec<(usize, u32)>; 2]>,
        ),
    ) -> bool {
        if rules_len == 0 {
            return false;
        }
        let cached =
            get_or_compile_shadow_index(self, css_key, rules_len, first_sel, last_sel, build_sels);
        let index = &cached.index;
        let meta = &cached.meta;
        if index.has_part_rules || !meta.slotted_rules.is_empty() {
            return false;
        }
        let Some(host_id) = self.shadow_host(sr) else {
            return false;
        };

        let self_bits = if has_style_attr_sel {
            DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE | DIRTY_MATCH_SELF
        } else {
            DIRTY_MATCH_SELF
        };
        let desc_bits = if has_style_attr_sel {
            DIRTY_STYLE_DESCENDANT | DIRTY_MATCH_DESCENDANT
        } else {
            DIRTY_MATCH_DESCENDANT
        };
        let check_mask = self_bits | desc_bits;

        let mut dirty_elems: Vec<NodeId> = Vec::new();
        {
            let inner = self.borrow_inner();
            let host_bits = inner.dirty_bits.get(host_id.index()).copied().unwrap_or(0);
            if (host_bits & self_bits) != 0
                || (meta.has_host_has && (host_bits & check_mask) != 0)
                || (structural_change && meta.host_rule_is_structural)
            {
                return false;
            }
            let sr_bits = inner.dirty_bits.get(sr.index()).copied().unwrap_or(0);
            if (sr_bits & self_bits) != 0 {
                return false;
            }
            if (sr_bits & desc_bits) != 0 {
                let Some(Some(root_node)) = inner.nodes.get(sr.index()) else {
                    return false;
                };
                let mut stack: Vec<(NodeId, bool)> = Vec::with_capacity(32);
                let mut c = root_node.last_child;
                while let Some(cid) = c {
                    stack.push((cid, false));
                    c = inner
                        .nodes
                        .get(cid.index())
                        .and_then(Option::as_ref)
                        .and_then(|n| n.prev_sibling);
                }
                while let Some((id, in_dirty_sub)) = stack.pop() {
                    let Some(Some(n)) = inner.nodes.get(id.index()) else {
                        continue;
                    };
                    if in_dirty_sub {
                        if n.is_element() {
                            dirty_elems.push(id);
                        }
                        let mut child = n.last_child;
                        while let Some(cid) = child {
                            stack.push((cid, true));
                            child = inner
                                .nodes
                                .get(cid.index())
                                .and_then(Option::as_ref)
                                .and_then(|cn| cn.prev_sibling);
                        }
                        continue;
                    }
                    let bits = inner.dirty_bits.get(id.index()).copied().unwrap_or(0);
                    if (bits & check_mask) == 0 {
                        continue;
                    }
                    if (bits & self_bits) != 0 {
                        if structural_change
                            || meta.any_neg_host_desc
                            || meta.has_sibling_or_has_or_form_anc
                        {
                            return false;
                        }
                        if n.is_element() {
                            dirty_elems.push(id);
                        }
                        let mut child = n.last_child;
                        while let Some(cid) = child {
                            stack.push((cid, true));
                            child = inner
                                .nodes
                                .get(cid.index())
                                .and_then(Option::as_ref)
                                .and_then(|cn| cn.prev_sibling);
                        }
                    } else if (bits & desc_bits) != 0 {
                        // Do NOT cross into nested shadow roots: nested shadow
                        // roots are tracked independently in `ShadowIncState`.
                        let mut child = n.last_child;
                        while let Some(cid) = child {
                            stack.push((cid, false));
                            child = inner
                                .nodes
                                .get(cid.index())
                                .and_then(Option::as_ref)
                                .and_then(|cn| cn.prev_sibling);
                        }
                    }
                }
            }
        }

        let mut hits: HashMap<usize, Vec<(usize, u32)>> = HashMap::new();
        let mut pseudo_hits: HashMap<usize, [Vec<(usize, u32)>; 2]> = HashMap::new();
        if dirty_elems.is_empty() {
            on_subset(host_id, &[], &hits, &pseudo_hits);
            return true;
        }

        self.probe_elements_into_scoped(
            index,
            dirty_elems.iter().copied(),
            false,
            &mut hits,
            &mut pseudo_hits,
        );
        if let Some(ref sub) = meta.host_desc_sub {
            let host_el = DomElement::new(self, host_id);
            let quirks_mode = self.selector_quirks_mode();
            let mut caches = SelectorCaches::default();
            probe_host_desc_bucketed(
                self,
                index,
                sub,
                host_el,
                &dirty_elems,
                quirks_mode,
                &mut caches,
                &mut hits,
                &mut pseudo_hits,
            );
        }
        sort_dedup_hit_maps(&mut hits, &mut pseudo_hits);
        let mut probed_slots: Vec<usize> = dirty_elems.iter().map(|n| n.index()).collect();
        probed_slots.sort_unstable();
        probed_slots.dedup();
        on_subset(host_id, &probed_slots, &hits, &pseudo_hits);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn probe_shadow_desc_with_neg_host(
        &self,
        index: &RuleIndex,
        host_el: DomElement<'_>,
        desc_buf: &[NodeId],
        quirks_mode: QuirksMode,
        caches: &mut SelectorCaches,
        hits: &mut HashMap<usize, Vec<(usize, u32)>>,
        pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
    ) {
        let mut anc_bloom = AncestorBloom::new();
        let mut candidates: Vec<usize> = Vec::new();
        for &desc_id in desc_buf {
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
            let parent_elem =
                raw_parent.filter(|&p| self.with_node(p, |pn| pn.is_element()).unwrap_or(false));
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
                        && let Some(spec) =
                            matched_selector_specificity(list, &rh.plain, element, ctx, false)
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
                                && let Some(spec) =
                                    matched_selector_specificity(list, hashes, element, ctx, false)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ShadowRootMode, parse_html};
    use diting_html5ever::QualName;

    fn make_el(dom: &DomTree, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let id = dom.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from(tag)),
            attrs: Vec::new(),
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        for &(k, v) in attrs {
            dom.set_attribute_noted(id, k, v);
        }
        id
    }

    #[test]
    fn shadow_batch_fast_matches_reference_across_templates_host_desc_and_dirty_subset() {
        let dom = parse_html("<!DOCTYPE html><html><body><div id='list'></div></body></html>");
        dom.enable_dirty_tracking();
        let list = dom.get_element_by_id("list").unwrap();

        let mut srs = Vec::new();
        let mut labels = Vec::new();
        let mut toggles = Vec::new();
        for i in 0..12 {
            let host = make_el(
                &dom,
                "todo-item",
                &[
                    ("dir", "ltr"),
                    ("data-priority", if i % 3 == 0 { "0" } else { "1" }),
                    ("data-item-id", &format!("item-{i}")),
                ],
            );
            if i % 4 == 0 {
                dom.set_attribute_noted(host, "completed", "true");
            }
            dom.append_child(list, host);
            let sr = dom.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
            let li = make_el(&dom, "li", &[("class", "todo-item")]);
            let view = make_el(&dom, "div", &[("class", "view")]);
            let chk = make_el(
                &dom,
                "input",
                &[
                    ("id", &format!("chk-{i}")),
                    ("class", "toggle"),
                    ("type", "checkbox"),
                ],
            );
            if i % 4 == 0 {
                dom.with_node_mut(chk, |n| n.set_live_checked(true));
            }
            let lbl = make_el(&dom, "label", &[("for", &format!("chk-{i}"))]);
            dom.append_text(lbl, &format!("Task {i}"));
            let btn = make_el(
                &dom,
                "button",
                &[("class", "destroy"), ("aria-label", &format!("Del {i}"))],
            );
            dom.append_child(view, chk);
            dom.append_child(view, lbl);
            dom.append_child(view, btn);
            dom.append_child(li, view);
            dom.append_child(sr, li);
            srs.push(sr);
            labels.push(lbl);
            toggles.push(chk);
        }

        let sels = [
            ":host",
            ":host([data-priority=\"0\"]) > li",
            ":host([data-priority=\"1\"]) > li",
            ":host([completed=\"true\"]) > .todo-item label",
            ":host([completed=\"true\"]) > .todo-item > div > :focus",
            "li.todo-item",
            ".toggle:checked + label",
            ".toggle:checked + label::before",
            ".destroy::after",
            "button",
        ];

        type ProbeSnapMap = HashMap<
            NodeId,
            (
                NodeId,
                HashMap<usize, Vec<(usize, u32)>>,
                HashMap<usize, [Vec<(usize, u32)>; 2]>,
            ),
        >;
        let mut expected: ProbeSnapMap = HashMap::new();
        dom.probe_shadow_roots_batch(&srs, &sels, |sr, host, h, p| {
            expected.insert(sr, (host, h.clone(), p.clone()));
        });

        let mut actual: ProbeSnapMap = HashMap::new();
        dom.probe_shadow_roots_batch_fast(
            &srs,
            0xfeed_face,
            sels.len(),
            sels[0],
            sels[sels.len() - 1],
            || sels.to_vec(),
            |sr, host, h, p| {
                actual.insert(sr, (host, h.clone(), p.clone()));
            },
        );
        assert_eq!(
            actual, expected,
            "batch_fast must match reference bit-for-bit"
        );

        // Now test nested-shadow skip & single-element dirty_subset on a
        // Perf-Dashboard-like component stylesheet (no sibling combinators).
        let outer_host = make_el(&dom, "dash-shell", &[]);
        dom.append_child(list, outer_host);
        let outer_sr = dom
            .attach_shadow_root(outer_host, ShadowRootMode::Open)
            .unwrap();
        let panel = make_el(&dom, "div", &[("class", "panel")]);
        let badge = make_el(&dom, "span", &[("class", "badge")]);
        let inner_host = make_el(&dom, "chart-card", &[]);
        dom.append_child(panel, badge);
        dom.append_child(panel, inner_host);
        dom.append_child(outer_sr, panel);
        let inner_sr = dom
            .attach_shadow_root(inner_host, ShadowRootMode::Open)
            .unwrap();
        let inner_span = make_el(&dom, "span", &[("class", "val")]);
        dom.append_child(inner_sr, inner_span);

        let dash_sels = [":host", ".panel", ".badge", ".badge.hot", ".panel .badge"];
        dom.clear_dirty_subtree(dom.document(), crate::tree::DIRTY_STYLE_MASK);

        // 1. Mutating strictly inside nested `inner_sr` leaves `outer_sr` with
        //    ZERO locally-dirty elements -> dirty_subset returns true with empty slice!
        dom.set_attribute_noted(inner_span, "class", "val updated");
        let mut subset_called = false;
        let mut probed_count = usize::MAX;
        let ok = dom.try_probe_shadow_root_dirty_subset(
            outer_sr,
            0xdead_beef,
            dash_sels.len(),
            dash_sels[0],
            dash_sels[dash_sels.len() - 1],
            || dash_sels.to_vec(),
            true,
            false,
            |_host, slots, hits, pseudo| {
                subset_called = true;
                probed_count = slots.len();
                assert!(hits.is_empty());
                assert!(pseudo.is_empty());
            },
        );
        assert!(ok && subset_called && probed_count == 0);

        // 2. Mutating `badge` inside `outer_sr` probes ONLY `badge` (1 slot, not `panel`!).
        dom.clear_dirty_subtree(dom.document(), crate::tree::DIRTY_STYLE_MASK);
        dom.set_attribute_noted(badge, "class", "badge hot");
        let mut probed_slots = Vec::new();
        let mut matched_rules = Vec::new();
        let ok2 = dom.try_probe_shadow_root_dirty_subset(
            outer_sr,
            0xdead_beef,
            dash_sels.len(),
            dash_sels[0],
            dash_sels[dash_sels.len() - 1],
            || dash_sels.to_vec(),
            false,
            false,
            |_host, slots, hits, _pseudo| {
                probed_slots.extend_from_slice(slots);
                matched_rules.extend(hits.keys().copied());
                matched_rules.sort_unstable();
            },
        );
        assert!(ok2);
        assert_eq!(probed_slots, vec![badge.index()]);
        assert_eq!(matched_rules, vec![2, 3, 4]);

        // 3. Rules reading `#id` must never alias distinct IDs across shadow templates.
        let h_a = make_el(&dom, "x-id", &[]);
        let h_b = make_el(&dom, "x-id", &[]);
        dom.append_child(list, h_a);
        dom.append_child(list, h_b);
        let sr_a = dom.attach_shadow_root(h_a, ShadowRootMode::Open).unwrap();
        let sr_b = dom.attach_shadow_root(h_b, ShadowRootMode::Open).unwrap();
        let el_a = make_el(&dom, "div", &[("id", "hit")]);
        let el_b = make_el(&dom, "div", &[("id", "miss")]);
        dom.append_child(sr_a, el_a);
        dom.append_child(sr_b, el_b);
        let id_sels = ["#hit", "div"];
        let mut ref_id = HashMap::new();
        dom.probe_shadow_roots_batch(&[sr_a, sr_b], &id_sels, |sr, host, h, p| {
            ref_id.insert(sr, (host, h.clone(), p.clone()));
        });
        let mut fast_id = HashMap::new();
        dom.probe_shadow_roots_batch_fast(
            &[sr_a, sr_b],
            0x1d_ca5e,
            id_sels.len(),
            id_sels[0],
            id_sels[1],
            || id_sels.to_vec(),
            |sr, host, h, p| {
                fast_id.insert(sr, (host, h.clone(), p.clone()));
            },
        );
        assert_eq!(fast_id, ref_id);
        assert_eq!(fast_id[&sr_a].1.get(&0).map(|v| v.len()), Some(1));
        assert!(!fast_id[&sr_b].1.contains_key(&0));
    }
}
