//! Dedicated 64-entry thread-local `SHADOW_RULE_INDEX_CACHE` and shadow
//! selector classification / safety analysis for [`super::DomTree::probe_shadow_roots_batch_fast`].

use std::cell::RefCell;
use std::hash::{Hash as _, Hasher as _};
use std::sync::Arc;

use diting_selectors::parser::{Combinator, Component, Selector, SelectorList};
use rustc_hash::FxHasher;

use super::super::super::super::rule_compile::CompiledRule;
use super::super::super::super::{DitingSelector, PseudoClass};
use super::super::super::{get_or_compile_rule_index, selectors_fingerprint};
use super::super::{RuleIndex, SubBuckets};
use crate::tree::DomTree;

const SHADOW_RULE_INDEX_CACHE_CAP: usize = 64;

#[inline]
fn hash_str_pair(s: &str) -> (u64, u64) {
    let mut h1 = FxHasher::default();
    s.as_bytes().hash(&mut h1);
    let mut h2 = FxHasher::with_seed(0x9e37_79b9_7f4a_7c15usize);
    s.len().hash(&mut h2);
    s.as_bytes().hash(&mut h2);
    (h1.finish(), h2.finish())
}

#[inline]
fn contains_ascii_ci(haystack: &str, needle_lower: &[u8]) -> bool {
    !needle_lower.is_empty()
        && haystack
            .as_bytes()
            .windows(needle_lower.len())
            .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

pub(super) struct ShadowRuleMeta {
    pub(super) host_rules: Box<[usize]>,
    pub(super) host_desc_sub: Option<SubBuckets>,
    pub(super) any_neg_host_desc: bool,
    pub(super) slotted_rules: Box<[usize]>,
    pub(super) reads_id: bool,
    pub(super) reads_empty: bool,
    pub(super) reads_placeholder_shown: bool,
    pub(super) reads_tree_external_or_exact_live: bool,
    pub(super) has_sibling_or_has_or_form_anc: bool,
    pub(super) has_host_has: bool,
    pub(super) host_rule_is_structural: bool,
}

pub(super) struct CachedShadowIndex {
    css_key: u64,
    quirks: bool,
    rules_len: usize,
    first_hash: (u64, u64),
    last_hash: (u64, u64),
    pub(super) index: Arc<RuleIndex>,
    pub(super) meta: ShadowRuleMeta,
}

thread_local! {
    static SHADOW_RULE_INDEX_CACHE: RefCell<Vec<Arc<CachedShadowIndex>>> =
        const { RefCell::new(Vec::new()) };
}

fn component_host_desc_flags(
    comp: &Component<DitingSelector>,
    past_subject: bool,
    in_negation: bool,
) -> (bool, bool) {
    match comp {
        Component::Host(_)
        | Component::NonTSPseudoClass(PseudoClass::HostContext(_) | PseudoClass::HostHas(_)) => {
            if past_subject {
                (true, in_negation)
            } else {
                (false, false)
            }
        }
        Component::Negation(list) => list_host_desc_flags(list, past_subject, true),
        Component::Is(list) | Component::Where(list) => {
            list_host_desc_flags(list, past_subject, in_negation)
        }
        Component::Has(rel) => {
            let (mut any, mut neg) = (false, false);
            for r in rel.iter() {
                let (a, n) = selector_host_desc_flags(&r.selector, true, in_negation);
                any |= a;
                neg |= n;
            }
            (any, neg)
        }
        _ => (false, false),
    }
}

fn list_host_desc_flags(
    list: &SelectorList<DitingSelector>,
    past_subject: bool,
    in_negation: bool,
) -> (bool, bool) {
    let (mut any, mut neg) = (false, false);
    for s in list.slice() {
        let (a, n) = selector_host_desc_flags(s, past_subject, in_negation);
        any |= a;
        neg |= n;
    }
    (any, neg)
}

fn selector_host_desc_flags(
    sel: &Selector<DitingSelector>,
    mut past_subject: bool,
    in_negation: bool,
) -> (bool, bool) {
    let (mut any, mut neg) = (false, false);
    for comp in sel.iter_raw_match_order() {
        if matches!(comp, Component::Combinator(_)) {
            past_subject = true;
            continue;
        }
        let (a, n) = component_host_desc_flags(comp, past_subject, in_negation);
        any |= a;
        neg |= n;
    }
    (any, neg)
}

fn rule_host_desc_flags(rule: &CompiledRule) -> (bool, bool) {
    let mut has_desc_host = false;
    let mut has_neg_desc_host = false;
    rule.for_each_selector_list(|list| {
        let (a, n) = list_host_desc_flags(list, false, false);
        has_desc_host |= a;
        has_neg_desc_host |= n;
    });
    (has_desc_host, has_neg_desc_host)
}

#[derive(Default)]
struct ShadowSafetyFlags {
    reads_empty: bool,
    reads_placeholder_shown: bool,
    reads_tree_external_or_exact_live: bool,
    has_sibling_or_has_or_form_anc: bool,
    has_host_has: bool,
    reads_target: bool,
}

fn scan_component_safety(comp: &Component<DitingSelector>, flags: &mut ShadowSafetyFlags) {
    match comp {
        Component::Empty => {
            flags.reads_empty = true;
            flags.has_sibling_or_has_or_form_anc = true;
        }
        Component::Combinator(Combinator::NextSibling | Combinator::LaterSibling)
        | Component::Nth(_) => {
            flags.has_sibling_or_has_or_form_anc = true;
        }
        Component::NthOf(nth) => {
            flags.has_sibling_or_has_or_form_anc = true;
            for sel in nth.selectors() {
                for c in sel.iter_raw_match_order() {
                    scan_component_safety(c, flags);
                }
            }
        }
        Component::Has(rel) => {
            flags.has_sibling_or_has_or_form_anc = true;
            for r in rel.iter() {
                for c in r.selector.iter_raw_match_order() {
                    scan_component_safety(c, flags);
                }
            }
        }
        Component::Negation(list) | Component::Is(list) | Component::Where(list) => {
            for sel in list.slice() {
                for c in sel.iter_raw_match_order() {
                    scan_component_safety(c, flags);
                }
            }
        }
        Component::Host(Some(sel)) => {
            for c in sel.iter_raw_match_order() {
                if matches!(c, Component::Has(_)) {
                    flags.has_host_has = true;
                }
                scan_component_safety(c, flags);
            }
        }
        Component::Scope
        | Component::ImplicitScope
        | Component::ParentSelector
        | Component::Part(_)
        | Component::Invalid(_) => {
            flags.reads_tree_external_or_exact_live = true;
        }
        Component::NonTSPseudoClass(pc) => match pc {
            PseudoClass::PlaceholderShown => {
                flags.reads_placeholder_shown = true;
            }
            PseudoClass::HostHas(_) => {
                flags.has_host_has = true;
            }
            PseudoClass::Target => {
                flags.reads_target = true;
                flags.reads_tree_external_or_exact_live = true;
            }
            PseudoClass::Valid
            | PseudoClass::Invalid
            | PseudoClass::UserValid
            | PseudoClass::UserInvalid
            | PseudoClass::InRange
            | PseudoClass::OutOfRange
            | PseudoClass::Dir(_)
            | PseudoClass::Lang(_)
            | PseudoClass::Heading(_)
            | PseudoClass::Enabled
            | PseudoClass::Disabled
            | PseudoClass::ReadOnly
            | PseudoClass::ReadWrite
            | PseudoClass::Optional
            | PseudoClass::Required
            | PseudoClass::Default => {
                flags.reads_tree_external_or_exact_live = true;
                flags.has_sibling_or_has_or_form_anc = true;
            }
            PseudoClass::Autofill
            | PseudoClass::PopoverOpen
            | PseudoClass::Modal
            | PseudoClass::ToolFormActive
            | PseudoClass::ToolSubmitActive
            | PseudoClass::Defined
            | PseudoClass::State(_)
            | PseudoClass::Fullscreen
            | PseudoClass::PictureInPicture
            | PseudoClass::Playing
            | PseudoClass::Paused
            | PseudoClass::Seeking
            | PseudoClass::Buffering
            | PseudoClass::Stalled
            | PseudoClass::Muted
            | PseudoClass::VolumeLocked
            | PseudoClass::Open => {
                flags.reads_tree_external_or_exact_live = true;
            }
            PseudoClass::Hover
            | PseudoClass::Active
            | PseudoClass::Focus
            | PseudoClass::FocusVisible
            | PseudoClass::FocusWithin
            | PseudoClass::Checked
            | PseudoClass::Indeterminate
            | PseudoClass::Link
            | PseudoClass::Visited
            | PseudoClass::Root
            | PseudoClass::HostContext(_) => {}
        },
        _ => {}
    }
}

fn analyze_shadow_rule_meta(index: &RuleIndex, rule_selectors: &[&str]) -> ShadowRuleMeta {
    let mut host_rules = Vec::new();
    let mut host_desc_rules = Vec::new();
    let mut any_neg_host_desc = false;
    let mut slotted_rules = Vec::new();
    let mut host_rule_is_structural = false;
    let mut safety = ShadowSafetyFlags::default();

    for (ri, sel) in rule_selectors.iter().enumerate() {
        let rule = &index.rules[ri];
        if contains_ascii_ci(sel, b":host") {
            host_rules.push(ri);
            host_rule_is_structural |= rule.dep_flags.structural();
            let (hd, nhd) = rule_host_desc_flags(rule);
            if hd {
                host_desc_rules.push(ri);
            }
            any_neg_host_desc |= nhd;
        }
        if contains_ascii_ci(sel, b"::slotted") {
            slotted_rules.push(ri);
        }
        rule.for_each_selector_list(|list| {
            for s in list.slice() {
                for comp in s.iter_raw_match_order() {
                    scan_component_safety(comp, &mut safety);
                }
            }
        });
    }

    let reads_id = safety.reads_target
        || !index.deps.dep_id.is_empty()
        || !index.deps.dep_id_desc.is_empty()
        || !index.deps.dep_id_sib.is_empty()
        || index.deps.dep_attr.contains_key("id")
        || index.deps.dep_attr_desc.contains_key("id")
        || index.deps.dep_attr_sib.contains_key("id");

    let host_desc_sub = if !host_desc_rules.is_empty() && !any_neg_host_desc {
        Some(SubBuckets::build(index, &host_desc_rules))
    } else {
        None
    };

    ShadowRuleMeta {
        host_rules: host_rules.into_boxed_slice(),
        host_desc_sub,
        any_neg_host_desc,
        slotted_rules: slotted_rules.into_boxed_slice(),
        reads_id,
        reads_empty: safety.reads_empty,
        reads_placeholder_shown: safety.reads_placeholder_shown,
        reads_tree_external_or_exact_live: safety.reads_tree_external_or_exact_live,
        has_sibling_or_has_or_form_anc: safety.has_sibling_or_has_or_form_anc,
        has_host_has: safety.has_host_has,
        host_rule_is_structural,
    }
}

pub(super) fn get_or_compile_shadow_index<'a>(
    tree: &DomTree,
    css_key: u64,
    rules_len: usize,
    first_sel: &str,
    last_sel: &str,
    build_sels: impl FnOnce() -> Vec<&'a str>,
) -> Arc<CachedShadowIndex> {
    let quirks = tree.is_quirks();
    let first_hash = hash_str_pair(first_sel);
    let last_hash = hash_str_pair(last_sel);
    if css_key != 0
        && let Some(hit) = SHADOW_RULE_INDEX_CACHE.with(|c| {
            let mut v = c.borrow_mut();
            v.iter()
                .position(|e| {
                    e.css_key == css_key
                        && e.quirks == quirks
                        && e.rules_len == rules_len
                        && e.first_hash == first_hash
                        && e.last_hash == last_hash
                })
                .map(|pos| {
                    let entry = v.remove(pos);
                    let out = Arc::clone(&entry);
                    v.push(entry);
                    out
                })
        })
    {
        return hit;
    }

    let sels = build_sels();
    let fp = selectors_fingerprint(&sels);
    let eff_key = if css_key != 0 {
        css_key
    } else {
        fp.1 ^ fp.2.rotate_left(17)
    };
    if css_key == 0
        && let Some(hit) = SHADOW_RULE_INDEX_CACHE.with(|c| {
            let mut v = c.borrow_mut();
            v.iter()
                .position(|e| {
                    e.css_key == eff_key
                        && e.quirks == quirks
                        && e.rules_len == sels.len()
                        && e.first_hash == first_hash
                        && e.last_hash == last_hash
                })
                .map(|pos| {
                    let entry = v.remove(pos);
                    let out = Arc::clone(&entry);
                    v.push(entry);
                    out
                })
        })
    {
        return hit;
    }

    let (index, _) = get_or_compile_rule_index(tree, &sels, fp, quirks);
    let meta = analyze_shadow_rule_meta(&index, &sels);
    let entry = Arc::new(CachedShadowIndex {
        css_key: eff_key,
        quirks,
        rules_len: sels.len(),
        first_hash,
        last_hash,
        index,
        meta,
    });
    SHADOW_RULE_INDEX_CACHE.with(|c| {
        let mut v = c.borrow_mut();
        if v.len() >= SHADOW_RULE_INDEX_CACHE_CAP {
            v.remove(0);
        }
        v.push(Arc::clone(&entry));
    });
    entry
}
