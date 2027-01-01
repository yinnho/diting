//! Single-compound direct `&Node` rule matcher and interaction-state
//! fast-rejection masks for [`super::probe`].
//!
//! Kept in its own submodule of `match_index` so `probe.rs` stays well below
//! the 1,500-line god-file cap.

use diting_html5ever::{LocalName, QualName, local_name, ns};
use diting_selectors::attr::ParsedCaseSensitivity;
use diting_selectors::parser::{Component, Selector};

use super::super::rule_compile::selector_crosses_shadow;
use super::super::{DitingSelector, PseudoClass};
use super::invalidation::Bloom128;
use crate::tree::{Attribute, DomTree, DomTreeInner, Node, NodeData, NodeId};

#[path = "buckets.rs"]
mod buckets;
#[path = "fast_compile.rs"]
mod fast_compile;
#[path = "fast_eval.rs"]
mod fast_eval;

pub(in crate::selector) use buckets::RuleBuckets;
pub(crate) use buckets::WithinWideCache;
pub(super) use buckets::{
    PrecomputedBucketKey, bucket_compiled_rule_recording, insert_precomputed_rule_keys,
    rule_gate_masks,
};
use fast_eval::{FastCompoundExtra, FastTagSet, INTER_LIVE_MASK, matches_extra};
pub(super) use fast_eval::{
    FastEvalOutcome, ProbeLangCache, ProbeLiveState, elem_is_disabled_inner,
};

pub(super) const STATE_HOVER: u8 = 1 << 0;
pub(super) const STATE_ACTIVE: u8 = 1 << 1;
pub(super) const STATE_FOCUS: u8 = 1 << 2;
/// Subject-compound `:focus` / `:focus-visible`: can match ONLY when
/// `tree.focused_node() == Some(desc_id)` (never masked into tree-wide
/// `rule_req_state` or `unkeyed_gated`).
pub(super) const STATE_SUBJ_FOCUS: u8 = 1 << 3;
pub(super) const TREE_STATE_MASK: u8 = STATE_HOVER | STATE_ACTIVE | STATE_FOCUS;

/// Snapshot of which tree-wide live interaction states are currently active.
/// If a selector requires a state bit that is 0 here (e.g. `:hover` when
/// `hovered_node()` is `None`), it is guaranteed to match zero elements.
#[inline(always)]
pub(super) fn active_tree_state_inner(inner: &DomTreeInner) -> u8 {
    let mut bits = 0u8;
    if inner.hovered_node.is_some() {
        bits |= STATE_HOVER;
    }
    if inner.active_node.is_some() || inner.active_control.is_some() {
        bits |= STATE_ACTIVE;
    }
    if inner.focused_node.is_some() {
        bits |= STATE_FOCUS;
    }
    bits
}

#[inline]
pub(super) fn active_tree_state(tree: &DomTree) -> u8 {
    active_tree_state_inner(&tree.borrow_inner())
}

/// Compute top-level required interaction-state bits for one sub-selector.
///
/// Soundness invariant: inspects ONLY top-level components in
/// `selector.iter_raw_match_order()` (never descends into `:not()`, `:is()`,
/// `:where()`, or `:has()`). Every top-level component in a selector chain must
/// hold on some element in the tree for the selector to match, so if the tree
/// has no hovered/active/focused node at all, the selector cannot match.
pub(super) fn selector_required_state_mask(selector: &Selector<DitingSelector>) -> u8 {
    if selector_crosses_shadow(selector) {
        return 0;
    }
    let mut mask = 0u8;
    for comp in selector.iter() {
        if let Component::NonTSPseudoClass(PseudoClass::Focus | PseudoClass::FocusVisible) = comp {
            mask |= STATE_FOCUS | STATE_SUBJ_FOCUS;
        }
    }
    for comp in selector.iter_raw_match_order() {
        if let Component::NonTSPseudoClass(pc) = comp {
            match pc {
                PseudoClass::Hover => mask |= STATE_HOVER,
                PseudoClass::Active => mask |= STATE_ACTIVE,
                PseudoClass::Focus | PseudoClass::FocusVisible | PseudoClass::FocusWithin => {
                    mask |= STATE_FOCUS;
                }
                _ => {}
            }
        }
    }
    mask
}

pub(super) enum FastRuleAttr {
    Exists {
        lower: LocalName,
        exact: LocalName,
    },
    Exact {
        lower: LocalName,
        value: Box<str>,
        case_sensitivity: ParsedCaseSensitivity,
    },
}

/// Pure single-compound selector (no combinators, no interaction pseudos, no
/// namespaces, no `:is`/`:where`/`:has`/`:host`/`::part`/`::slotted`)
/// evaluated directly against `&DomTreeInner` with zero `RefCell` borrow, zero
/// 4 KB Servo `AncestorBloom`, and zero `MatchingContext`.
pub(super) enum FastCompoundRule {
    Always,
    Root,
    NotRoot,
    Class(Box<str>),
    ClassNotRoot(Box<str>),
    Class2(Box<str>, Box<str>),
    Tag {
        lower: LocalName,
        exact: LocalName,
    },
    TagClass {
        lower: LocalName,
        exact: LocalName,
        class: Box<str>,
    },
    Id(Box<str>),
    Attr(FastRuleAttr),
    Multi {
        tag: Option<(LocalName, LocalName)>,
        id: Option<Box<str>>,
        classes: Box<[Box<str>]>,
        attr: Option<FastRuleAttr>,
        not_root: bool,
        require_root: bool,
        extra: Option<Box<FastCompoundExtra>>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FastComb {
    Descendant,
    Child,
    NextSibling,
    LaterSibling,
}

/// Pure ancestor/child/sibling chain (`A B`, `A > B`, `A + B`, `A ~ B`, up to 7
/// compounds) evaluated directly against `&DomTreeInner` + `FastAncestorBloom`
/// stack with zero `RefCell` borrows, zero 8 KB Servo `AncestorBloom` sync, and
/// zero `MatchingContext` / `NthIndexCache` allocations.
pub(super) struct FastChainRule {
    pub(super) subject: FastCompoundRule,
    /// `(compound, combinator, compound_bloom128)` in right-to-left match order.
    /// Empty when this branch is a single compound inside a `MultiChain` list.
    pub(super) ancestors: Box<[(FastCompoundRule, FastComb, Bloom128)]>,
    pub(super) cum_mask: Bloom128,
    pub(super) parent_mask: Bloom128,
    pub(super) gp_mask: Bloom128,
    pub(super) specificity: u32,
    pub(super) req_state_mask: u8,
}

impl FastChainRule {
    /// Evaluate subject + combinator chain after caller already verified
    /// `anc_blooms.matches(self.cum_mask, self.parent_mask, self.gp_mask)`.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn matches_after_bloom(
        &self,
        inner: &DomTreeInner,
        anc_stack: &[(NodeId, Bloom128, Bloom128)],
        node_id: NodeId,
        name: &QualName,
        attrs: &[Attribute],
        class_val: Option<&str>,
        id_val: Option<&str>,
        is_html_in_html: bool,
        is_xml: bool,
        is_root: bool,
        quirks: bool,
        live_state: &ProbeLiveState,
        lang_cache: &mut ProbeLangCache,
    ) -> bool {
        if !self.subject.matches(
            inner,
            node_id,
            name,
            attrs,
            class_val,
            id_val,
            is_html_in_html,
            is_root,
            quirks,
            live_state,
            lang_cache,
        ) {
            return false;
        }
        if self.ancestors.is_empty() {
            return true;
        }
        match_chain_combinators(
            inner,
            node_id,
            anc_stack,
            &self.ancestors,
            is_xml,
            quirks,
            live_state,
            lang_cache,
        )
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn node_matches_ancestor(
    comp: &FastCompoundRule,
    inner: &DomTreeInner,
    node_id: NodeId,
    node: &Node,
    is_xml: bool,
    quirks: bool,
    live_state: &ProbeLiveState,
    lang_cache: &mut ProbeLangCache,
) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    let is_html_in_html = !is_xml && name.ns == ns!(html);
    comp.matches_ancestor_direct(
        inner,
        node_id,
        name,
        attrs,
        is_html_in_html,
        quirks,
        live_state,
        lang_cache,
    )
}

#[allow(clippy::too_many_arguments)]
fn match_chain_combinators(
    inner: &DomTreeInner,
    cur_id: NodeId,
    anc_stack: &[(NodeId, Bloom128, Bloom128)],
    rest: &[(FastCompoundRule, FastComb, Bloom128)],
    is_xml: bool,
    quirks: bool,
    live_state: &ProbeLiveState,
    lang_cache: &mut ProbeLangCache,
) -> bool {
    let Some(((comp, comb, comp_bloom), tail)) = rest.split_first() else {
        return true;
    };
    match *comb {
        FastComb::Child => {
            let len = anc_stack.len();
            if len == 0 {
                return false;
            }
            let (parent_id, own_bloom, _) = anc_stack[len - 1];
            if !own_bloom.contains_all(*comp_bloom) {
                return false;
            }
            let Some(node) = inner.nodes.get(parent_id.index()).and_then(Option::as_ref) else {
                return false;
            };
            if !node_matches_ancestor(
                comp, inner, parent_id, node, is_xml, quirks, live_state, lang_cache,
            ) {
                return false;
            }
            if tail.is_empty() {
                return true;
            }
            match_chain_combinators(
                inner,
                parent_id,
                &anc_stack[..len - 1],
                tail,
                is_xml,
                quirks,
                live_state,
                lang_cache,
            )
        }
        FastComb::Descendant => {
            let len = anc_stack.len();
            if len == 0 {
                return false;
            }
            let tail_all_descendant = tail.iter().all(|(_, c, _)| *c == FastComb::Descendant);
            let mut i = len;
            while i > 0 {
                i -= 1;
                let (anc_id, own_bloom, cum_bloom) = anc_stack[i];
                if !cum_bloom.contains_all(*comp_bloom) {
                    return false;
                }
                if !own_bloom.contains_all(*comp_bloom) {
                    continue;
                }
                let Some(node) = inner.nodes.get(anc_id.index()).and_then(Option::as_ref) else {
                    continue;
                };
                if node_matches_ancestor(
                    comp, inner, anc_id, node, is_xml, quirks, live_state, lang_cache,
                ) {
                    if tail.is_empty() {
                        return true;
                    }
                    let ok = match_chain_combinators(
                        inner,
                        anc_id,
                        &anc_stack[..i],
                        tail,
                        is_xml,
                        quirks,
                        live_state,
                        lang_cache,
                    );
                    if ok || tail_all_descendant {
                        return ok;
                    }
                }
            }
            false
        }
        FastComb::NextSibling => {
            let nodes = inner.nodes.as_slice();
            let mut sib = nodes
                .get(cur_id.index())
                .and_then(Option::as_ref)
                .and_then(|n| n.prev_sibling);
            while let Some(sid) = sib {
                let Some(sn) = nodes.get(sid.index()).and_then(Option::as_ref) else {
                    return false;
                };
                if matches!(sn.data, NodeData::Element { .. }) {
                    if !node_matches_ancestor(
                        comp, inner, sid, sn, is_xml, quirks, live_state, lang_cache,
                    ) {
                        return false;
                    }
                    if tail.is_empty() {
                        return true;
                    }
                    return match_chain_combinators(
                        inner, sid, anc_stack, tail, is_xml, quirks, live_state, lang_cache,
                    );
                }
                sib = sn.prev_sibling;
            }
            false
        }
        FastComb::LaterSibling => {
            let nodes = inner.nodes.as_slice();
            let mut sib = nodes
                .get(cur_id.index())
                .and_then(Option::as_ref)
                .and_then(|n| n.prev_sibling);
            while let Some(sid) = sib {
                let Some(sn) = nodes.get(sid.index()).and_then(Option::as_ref) else {
                    return false;
                };
                if matches!(sn.data, NodeData::Element { .. })
                    && node_matches_ancestor(
                        comp, inner, sid, sn, is_xml, quirks, live_state, lang_cache,
                    )
                    && (tail.is_empty()
                        || match_chain_combinators(
                            inner, sid, anc_stack, tail, is_xml, quirks, live_state, lang_cache,
                        ))
                {
                    return true;
                }
                sib = sn.prev_sibling;
            }
            false
        }
    }
}

/// Precompiled matching plan for one `SelectorList` (`plain`, `before`, or `after`).
#[derive(Default)]
pub(super) enum FastListPlan {
    #[default]
    Never,
    SingleSimple(FastCompoundRule, u32),
    /// Pure tag-name set of arbitrary length (e.g. 81-tag reset rules).
    TagSet(Box<FastTagSet>),
    /// Comma-separated list of pure simple compounds `(comp, specificity, req_state_mask)`
    /// sorted descending by specificity so the first matching branch immediately
    /// yields the exact winning specificity.
    MultiSimple(Box<[(FastCompoundRule, u32, u8)]>),
    /// Single pure ancestor/child chain (`A B`, `A > B`, up to 7 compounds)
    /// evaluated directly against `&DomTreeInner` (boxed to keep `FastListPlan`
    /// and `RuleAncestorHashes` compact).
    SingleChain(Box<FastChainRule>),
    /// Comma-separated list of pure compounds/chains sorted descending by
    /// specificity so the first matching branch immediately wins.
    MultiChain(Box<[FastChainRule]>),
    /// General selector list requiring Servo `matches_selector`.
    General {
        /// True iff at least one sub-selector carries non-zero Servo
        /// `AncestorHashes` or disjunctive `any_anc_hashes`, so syncing the
        /// 4 KB `AncestorBloom` is actually useful.
        needs_servo_bloom: bool,
        /// Interaction-state bits required by EVERY sub-selector in the list.
        common_state_mask: u8,
    },
}

impl FastListPlan {
    pub(super) fn reduce_by_single_bucket_key(
        &mut self,
        key_class: Option<&str>,
        key_id: Option<&str>,
    ) {
        match self {
            Self::SingleSimple(comp, _) => comp.reduce_by_single_bucket_key(key_class, key_id),
            Self::MultiSimple(items) => {
                for (comp, _, _) in items.iter_mut() {
                    comp.reduce_by_single_bucket_key(key_class, key_id);
                }
            }
            Self::SingleChain(ch) => ch.subject.reduce_by_single_bucket_key(key_class, key_id),
            Self::MultiChain(chs) => {
                for ch in chs.iter_mut() {
                    ch.subject.reduce_by_single_bucket_key(key_class, key_id);
                }
            }
            _ => {}
        }
    }
}

#[inline]
pub(super) fn node_class_attr(attrs: &[Attribute]) -> Option<&str> {
    attrs.iter().find_map(|a| {
        if a.name.local == local_name!("class")
            && a.name.prefix.as_deref().is_none_or(str::is_empty)
        {
            Some(a.value.as_str())
        } else {
            None
        }
    })
}

#[inline]
pub(super) fn node_id_attr(attrs: &[Attribute]) -> Option<&str> {
    attrs.iter().find_map(|a| {
        if a.name.local == local_name!("id") && a.name.prefix.as_deref().is_none_or(str::is_empty) {
            Some(a.value.as_str())
        } else {
            None
        }
    })
}

#[inline(always)]
fn is_html_ascii_ws(b: u8) -> bool {
    b <= b' ' && matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

#[inline]
fn class_val_contains(class_val: &str, want: &str, quirks: bool) -> bool {
    let wb = want.as_bytes();
    let vb = class_val.as_bytes();
    let wlen = wb.len();
    let vlen = vb.len();
    if wlen == 0 || vlen < wlen {
        return false;
    }
    if vlen == wlen {
        let eq = if quirks {
            vb.eq_ignore_ascii_case(wb)
        } else {
            vb == wb
        };
        return eq && !wb.iter().any(|&b| is_html_ascii_ws(b));
    }
    if !quirks {
        // Zero-setup byte-slice HTML-ASCII-whitespace token scan. Checks an
        // immediate match at `start` before scanning the token end, and skips
        // non-matching tokens via a 1-compare `b > b' '` inner loop.
        let mut i = 0usize;
        let w0 = wb[0];
        let wlast = wb[wlen - 1];
        while i < vlen {
            while i < vlen && vb[i] <= b' ' && is_html_ascii_ws(vb[i]) {
                i += 1;
            }
            let start = i;
            if start + wlen > vlen {
                return false;
            }
            if vb[start] == w0
                && vb[start + wlen - 1] == wlast
                && (start + wlen == vlen || is_html_ascii_ws(vb[start + wlen]))
                && &vb[start..start + wlen] == wb
            {
                return !wb.iter().any(|&b| is_html_ascii_ws(b));
            }
            i = start + 1;
            loop {
                while i < vlen && vb[i] > b' ' {
                    i += 1;
                }
                if i >= vlen || is_html_ascii_ws(vb[i]) {
                    break;
                }
                i += 1;
            }
        }
        false
    } else {
        let mut i = 0usize;
        let w0 = wb[0].to_ascii_lowercase();
        let wlast = wb[wlen - 1].to_ascii_lowercase();
        while i < vlen {
            while i < vlen && vb[i] <= b' ' && is_html_ascii_ws(vb[i]) {
                i += 1;
            }
            let start = i;
            if start + wlen > vlen {
                return false;
            }
            loop {
                while i < vlen && vb[i] > b' ' {
                    i += 1;
                }
                if i >= vlen || is_html_ascii_ws(vb[i]) {
                    break;
                }
                i += 1;
            }
            if i - start == wlen
                && vb[start].to_ascii_lowercase() == w0
                && vb[i - 1].to_ascii_lowercase() == wlast
                && vb[start..i].eq_ignore_ascii_case(wb)
            {
                return true;
            }
        }
        false
    }
}

#[inline]
fn matches_rule_attr(attr: &FastRuleAttr, attrs: &[Attribute], is_html_in_html: bool) -> bool {
    match attr {
        FastRuleAttr::Exists { lower, exact } => {
            let want = if is_html_in_html { lower } else { exact };
            attrs
                .iter()
                .any(|a| a.name.ns.is_empty() && a.name.local == *want)
        }
        FastRuleAttr::Exact {
            lower,
            value,
            case_sensitivity,
        } => {
            let ci = match case_sensitivity {
                ParsedCaseSensitivity::AsciiCaseInsensitive => true,
                ParsedCaseSensitivity::AsciiCaseInsensitiveIfInHtmlElementInHtmlDocument => {
                    is_html_in_html
                }
                ParsedCaseSensitivity::CaseSensitive
                | ParsedCaseSensitivity::ExplicitCaseSensitive => false,
            };
            if ci {
                attrs.iter().any(|a| {
                    a.name.ns.is_empty()
                        && a.name.local == *lower
                        && a.value.eq_ignore_ascii_case(value)
                })
            } else {
                attrs.iter().any(|a| {
                    a.name.ns.is_empty() && a.name.local == *lower && a.value.as_str() == &**value
                })
            }
        }
    }
}

impl FastCompoundRule {
    /// Strip a class or id predicate already proven by exact single-bucket
    /// lookup in non-quirks mode (eliminating redundant `class_val_contains`
    /// rescans on `.cls`, `tag.cls`, `#id`, `.a .b`, `.a > .b`).
    pub(super) fn reduce_by_single_bucket_key(
        &mut self,
        key_class: Option<&str>,
        key_id: Option<&str>,
    ) {
        if let Some(kcls) = key_class.filter(|s| !s.is_empty()) {
            let cur = std::mem::replace(self, Self::Always);
            *self = match cur {
                Self::Class(c) if &*c == kcls => Self::Always,
                Self::ClassNotRoot(c) if &*c == kcls => Self::NotRoot,
                Self::Class2(c1, c2) if &*c1 == kcls => Self::Class(c2),
                Self::Class2(c1, c2) if &*c2 == kcls => Self::Class(c1),
                Self::TagClass {
                    lower,
                    exact,
                    class,
                } if &*class == kcls => Self::Tag { lower, exact },
                Self::Multi {
                    tag,
                    id,
                    classes,
                    attr,
                    not_root,
                    require_root,
                    extra,
                } => {
                    let rem: Box<[Box<str>]> = classes
                        .into_vec()
                        .into_iter()
                        .filter(|c| &**c != kcls)
                        .collect::<Vec<_>>()
                        .into_boxed_slice();
                    Self::Multi {
                        tag,
                        id,
                        classes: rem,
                        attr,
                        not_root,
                        require_root,
                        extra,
                    }
                }
                other => other,
            };
        }
        if let Some(kid) = key_id.filter(|s| !s.is_empty()) {
            let cur = std::mem::replace(self, Self::Always);
            *self = match cur {
                Self::Id(i) if &*i == kid => Self::Always,
                Self::Multi {
                    tag,
                    id,
                    classes,
                    attr,
                    not_root,
                    require_root,
                    extra,
                } if id.as_deref() == Some(kid) => Self::Multi {
                    tag,
                    id: None,
                    classes,
                    attr,
                    not_root,
                    require_root,
                    extra,
                },
                other => other,
            };
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn matches(
        &self,
        inner: &DomTreeInner,
        node_id: NodeId,
        name: &QualName,
        attrs: &[Attribute],
        class_val: Option<&str>,
        id_val: Option<&str>,
        is_html_in_html: bool,
        is_root: bool,
        quirks: bool,
        live_state: &ProbeLiveState,
        lang_cache: &mut ProbeLangCache,
    ) -> bool {
        match self {
            Self::Always => true,
            Self::Root => is_root,
            Self::NotRoot => !is_root,
            Self::Class(cls) => class_val.is_some_and(|v| class_val_contains(v, cls, quirks)),
            Self::ClassNotRoot(cls) => {
                !is_root && class_val.is_some_and(|v| class_val_contains(v, cls, quirks))
            }
            Self::Class2(c1, c2) => class_val.is_some_and(|v| {
                class_val_contains(v, c1, quirks) && class_val_contains(v, c2, quirks)
            }),
            Self::Tag { lower, exact } => {
                let want = if is_html_in_html { lower } else { exact };
                name.local == *want
            }
            Self::TagClass {
                lower,
                exact,
                class,
            } => {
                let want = if is_html_in_html { lower } else { exact };
                name.local == *want
                    && class_val.is_some_and(|v| class_val_contains(v, class, quirks))
            }
            Self::Id(want) => id_val.is_some_and(|v| {
                if quirks {
                    v.eq_ignore_ascii_case(want)
                } else {
                    v == &**want
                }
            }),
            Self::Attr(a) => matches_rule_attr(a, attrs, is_html_in_html),
            Self::Multi {
                tag,
                id,
                classes,
                attr,
                not_root,
                require_root,
                extra,
            } => {
                if let Some(ex) = extra.as_deref()
                    && (ex.interact_flags & INTER_LIVE_MASK) != 0
                    && !live_state.matches_live_flags(ex.interact_flags, node_id)
                {
                    return false;
                }
                if (*not_root && is_root) || (*require_root && !is_root) {
                    return false;
                }
                if let Some((lower, exact)) = tag {
                    let want = if is_html_in_html { lower } else { exact };
                    if name.local != *want {
                        return false;
                    }
                }
                if let Some(want) = id {
                    let ok = id_val.is_some_and(|v| {
                        if quirks {
                            v.eq_ignore_ascii_case(want)
                        } else {
                            v == &**want
                        }
                    });
                    if !ok {
                        return false;
                    }
                }
                if !classes.is_empty() {
                    let Some(cv) = class_val else {
                        return false;
                    };
                    for c in classes.iter() {
                        if !class_val_contains(cv, c, quirks) {
                            return false;
                        }
                    }
                }
                if let Some(a) = attr
                    && !matches_rule_attr(a, attrs, is_html_in_html)
                {
                    return false;
                }
                if let Some(ex) = extra.as_deref()
                    && !matches_extra(
                        ex,
                        inner,
                        node_id,
                        name,
                        attrs,
                        class_val,
                        is_html_in_html,
                        quirks,
                        lang_cache,
                    )
                {
                    return false;
                }
                true
            }
        }
    }

    /// Lazily evaluate an ancestor compound directly against `(name, attrs)`,
    /// avoiding `class`/`id` attribute scans unless required by the compound
    /// (and testing live interaction flags + `tag` first for `TagClass`/`Multi`).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn matches_ancestor_direct(
        &self,
        inner: &DomTreeInner,
        node_id: NodeId,
        name: &QualName,
        attrs: &[Attribute],
        is_html_in_html: bool,
        quirks: bool,
        live_state: &ProbeLiveState,
        lang_cache: &mut ProbeLangCache,
    ) -> bool {
        match self {
            Self::Always | Self::Root | Self::NotRoot => true,
            Self::Tag { lower, exact } => {
                let want = if is_html_in_html { lower } else { exact };
                name.local == *want
            }
            Self::Class(cls) | Self::ClassNotRoot(cls) => {
                node_class_attr(attrs).is_some_and(|v| class_val_contains(v, cls, quirks))
            }
            Self::Class2(c1, c2) => node_class_attr(attrs).is_some_and(|v| {
                class_val_contains(v, c1, quirks) && class_val_contains(v, c2, quirks)
            }),
            Self::TagClass {
                lower,
                exact,
                class,
            } => {
                let want = if is_html_in_html { lower } else { exact };
                name.local == *want
                    && node_class_attr(attrs).is_some_and(|v| class_val_contains(v, class, quirks))
            }
            Self::Id(want) => node_id_attr(attrs).is_some_and(|v| {
                if quirks {
                    v.eq_ignore_ascii_case(want)
                } else {
                    v == &**want
                }
            }),
            Self::Attr(a) => matches_rule_attr(a, attrs, is_html_in_html),
            Self::Multi {
                tag,
                id,
                classes,
                attr,
                extra,
                ..
            } => {
                if let Some(ex) = extra.as_deref()
                    && (ex.interact_flags & INTER_LIVE_MASK) != 0
                    && !live_state.matches_live_flags(ex.interact_flags, node_id)
                {
                    return false;
                }
                if let Some((lower, exact)) = tag {
                    let want = if is_html_in_html { lower } else { exact };
                    if name.local != *want {
                        return false;
                    }
                }
                if let Some(want) = id {
                    let ok = node_id_attr(attrs).is_some_and(|v| {
                        if quirks {
                            v.eq_ignore_ascii_case(want)
                        } else {
                            v == &**want
                        }
                    });
                    if !ok {
                        return false;
                    }
                }
                let need_class = !classes.is_empty()
                    || extra.as_deref().is_some_and(|e| !e.not_classes.is_empty());
                let class_val = if need_class {
                    node_class_attr(attrs)
                } else {
                    None
                };
                if !classes.is_empty() {
                    let Some(cv) = class_val else {
                        return false;
                    };
                    for c in classes.iter() {
                        if !class_val_contains(cv, c, quirks) {
                            return false;
                        }
                    }
                }
                if let Some(a) = attr
                    && !matches_rule_attr(a, attrs, is_html_in_html)
                {
                    return false;
                }
                if let Some(ex) = extra.as_deref()
                    && !matches_extra(
                        ex,
                        inner,
                        node_id,
                        name,
                        attrs,
                        class_val,
                        is_html_in_html,
                        quirks,
                        lang_cache,
                    )
                {
                    return false;
                }
                true
            }
        }
    }
}

#[cfg(test)]
mod class_val_contains_tests {
    use super::class_val_contains;

    #[test]
    fn class_val_contains_exact_and_edge_cases() {
        // Basic single and multi-token matches.
        assert!(class_val_contains("foo", "foo", false));
        assert!(!class_val_contains("foo", "FOO", false));
        assert!(class_val_contains("foo", "FOO", true));
        assert!(class_val_contains(
            "  foo\tbar\nbaz\r\x0Cqux  ",
            "foo",
            false
        ));
        assert!(class_val_contains(
            "  foo\tbar\nbaz\r\x0Cqux  ",
            "bar",
            false
        ));
        assert!(class_val_contains(
            "  foo\tbar\nbaz\r\x0Cqux  ",
            "baz",
            false
        ));
        assert!(class_val_contains(
            "  foo\tbar\nbaz\r\x0Cqux  ",
            "qux",
            false
        ));
        assert!(class_val_contains(
            "  foo\tbar\nbaz\r\x0Cqux  ",
            "QUX",
            true
        ));

        // Substring / prefix / suffix non-matches.
        assert!(!class_val_contains("foobar foo-bar barfoo", "foo", false));
        assert!(!class_val_contains("foobar foo-bar barfoo", "bar", false));
        assert!(class_val_contains("foobar foo-bar bar", "bar", false));

        // Single-byte tokens and empty inputs.
        assert!(class_val_contains("a", "a", false));
        assert!(class_val_contains("x a y", "a", false));
        assert!(class_val_contains("x A y", "a", true));
        assert!(!class_val_contains("x A y", "a", false));
        assert!(!class_val_contains("", "a", false));
        assert!(!class_val_contains("a", "", false));
        assert!(!class_val_contains("   \t\n  ", "a", false));

        // Escaped whitespace inside `want` MUST NEVER match an HTML class list.
        assert!(!class_val_contains("a b", "a b", false));
        assert!(!class_val_contains("a b", "a b", true));
        assert!(!class_val_contains("x a b y", "a b", false));
        assert!(!class_val_contains("x a b y", "a b", true));
        assert!(!class_val_contains(" ", " ", false));
        assert!(!class_val_contains("a\tb", "a\tb", false));

        // Non-HTML whitespace (e.g. vertical tab 0x0B, NBSP U+00A0) is NOT a delimiter.
        assert!(class_val_contains("a\u{000B}b", "a\u{000B}b", false));
        assert!(!class_val_contains("a\u{000B}b", "a", false));
        assert!(class_val_contains("a\u{00A0}b c", "a\u{00A0}b", false));
        assert!(!class_val_contains("a\u{00A0}b c", "a", false));
    }

    #[test]
    #[ignore = "Wave 14D Target 3 microbench: class_val_contains byte scan vs str::find"]
    fn bench_wave14d_class_val_contains() {
        fn legacy_find(class_val: &str, want: &str) -> bool {
            let wb = want.as_bytes();
            let vb = class_val.as_bytes();
            let wlen = wb.len();
            let vlen = vb.len();
            if wlen == 0 || vlen < wlen {
                return false;
            }
            if vlen == wlen {
                return vb == wb && !wb.iter().any(|&b| super::is_html_ascii_ws(b));
            }
            let mut off = 0usize;
            while let Some(rel) = class_val[off..].find(want) {
                let start = off + rel;
                let end = start + wlen;
                let left_ok = start == 0 || super::is_html_ascii_ws(vb[start - 1]);
                let right_ok = end == vlen || super::is_html_ascii_ws(vb[end]);
                if left_ok && right_ok {
                    return !wb.iter().any(|&b| super::is_html_ascii_ws(b));
                }
                off = end;
            }
            false
        }
        let samples = [
            ("todo-item completed editing", "completed"),
            ("todo-item completed editing", "selected"),
            ("btn btn-primary btn-lg active focus-ring", "focus-ring"),
            ("btn btn-primary btn-lg active focus-ring", "btn-danger"),
            ("lit-row-wrapper lit-cell-inner", "lit-cell-inner"),
            ("lit-row-wrapper lit-cell-inner", "lit-cell"),
        ];
        let mut acc1 = 0usize;
        let t1 = std::time::Instant::now();
        for _ in 0..200_000 {
            for &(cv, w) in &samples {
                acc1 += usize::from(legacy_find(
                    std::hint::black_box(cv),
                    std::hint::black_box(w),
                ));
            }
        }
        let dt_legacy = t1.elapsed();

        let mut acc2 = 0usize;
        let t2 = std::time::Instant::now();
        for _ in 0..200_000 {
            for &(cv, w) in &samples {
                acc2 += usize::from(class_val_contains(
                    std::hint::black_box(cv),
                    std::hint::black_box(w),
                    false,
                ));
            }
        }
        let dt_new = t2.elapsed();
        assert_eq!(acc1, acc2);
        eprintln!(
            "=== WAVE14D T3 CLASS_VAL_CONTAINS (1.2M probes) === legacy_str_find={:?} new_byte_scan={:?} speedup={:.2}x",
            dt_legacy,
            dt_new,
            dt_legacy.as_secs_f64() / dt_new.as_secs_f64()
        );
    }

    #[test]
    fn wave16d_tag_set_nth_not_plans_exact_parity_with_servo() {
        use super::FastListPlan;
        use crate::tree_sink::parse_html;

        let html = r#"<!DOCTYPE html><html dir="ltr"><body>
            <div class="todo-area">
              <section class="show-priority">
                <ul class="todo-list">
                  <!-- comment before first element -->
                  leading text
                  <li class="item" data-priority="3"><div><label>A</label></div></li>
                  <li class="item completed" data-priority="3"><div><label>B</label></div></li>
                  <li class="item" data-priority="4"><div><label>C</label></div></li>
                  <li class="item editing" data-priority="1"><div><label>D</label></div></li>
                </ul>
              </section>
              <div class="only-wrap">text<span>sole</span><!-- tail --></div>
              <div class="action-group compact">
                <button class="ag-item">1</button>
                <button class="ag-item">2</button>
                <button class="ag-item">3</button>
              </div>
              <div class="action-group compact quiet">
                <button class="ag-item">Q1</button>
              </div>
              <nav><ul class="nav-list">
                <li class="nav-item"><a href="\#">Home</a></li>
                <li class="nav-item"><a href="\#">World</a></li>
                <li class="nav-item"><a href="\#">Tech</a></li>
              </ul></nav>
            </div>
        </body></html>"#;
        let tree = parse_html(html);
        let rules = [
            // 81-tag Eric Meyer reset -> TagSet
            "a,abbr,acronym,address,applet,article,aside,audio,b,big,blockquote,body,canvas,caption,center,cite,code,dd,del,details,dfn,div,dl,dt,em,embed,fieldset,figcaption,figure,footer,form,h1,h2,h3,h4,h5,h6,header,hgroup,html,i,iframe,img,ins,kbd,label,legend,li,mark,menu,nav,object,ol,output,p,pre,q,ruby,s,samp,section,small,span,strike,strong,sub,summary,sup,table,tbody,td,tfoot,th,thead,time,tr,tt,u,ul,var,video",
            // :not(:last-child), :not(:first-child), :not(:only-child)
            ".nav-item:not(:last-child)",
            ".nav-item:not(:first-child)",
            ".only-wrap span:only-child",
            ".only-wrap span:not(:only-child)",
            ".ag-item:not(:only-child)",
            // :first-child, :last-child, :nth-child(N)
            ".ag-item:first-child",
            ".ag-item:last-child",
            ".ag-item:nth-child(1)",
            ".ag-item:nth-child(2)",
            ".ag-item:nth-child(3)",
            // Complex-DOM :not(.class) + :not([attr=...]) + 5-compound chain
            ".todo-area .show-priority li[data-priority=\"3\"]:not(.completed)",
            ".todo-area .show-priority li:not(.completed):not([data-priority=\"4\"])",
            ".todo-area .show-priority li:not(.completed):not([data-priority=\"4\"]) > div > label",
            ".todo-area .show-priority li.completed:not([data-priority=\"4\"]) > div > label",
            ".todo-area .todo-list li.editing:last-child",
            "[dir=ltr] .action-group.compact:not(.quiet) .ag-item:first-child",
            "[dir=ltr] .action-group.compact:not(.quiet) .ag-item:last-child",
            ".item:not(.completed, .editing)",
        ];

        let idx = tree.compile_rule_index(&rules);
        assert!(
            matches!(idx.rule_hashes[0].plain_plan, FastListPlan::TagSet(_)),
            "81-tag reset must compile to FastListPlan::TagSet"
        );
        for (ri, rh) in idx.rule_hashes.iter().enumerate() {
            assert!(
                !matches!(rh.plain_plan, FastListPlan::General { .. }),
                "rule {ri} ({}) must NOT fall back to General",
                rules[ri]
            );
        }

        let fast_sets = tree.rule_match_sets(&rules);
        for (ri, &sel) in rules.iter().enumerate() {
            let expected: Vec<usize> = tree
                .query_selector_all(sel)
                .expect("valid selector")
                .into_iter()
                .map(|id| id.index())
                .collect();
            let actual: Vec<usize> = fast_sets
                .hits
                .get(&ri)
                .map(|v| v.iter().map(|&(i, _)| i).collect())
                .unwrap_or_default();
            assert_eq!(actual, expected, "parity mismatch on rule {ri}: {sel}");
        }
    }

    #[test]
    fn wave21d_state_and_sibling_combinator_plans_exact_parity_with_servo() {
        use super::FastListPlan;
        use crate::tree_sink::parse_html;

        let html = r#"<!DOCTYPE html><html><body>
            <div class="nav">
              <input id="t1" type="checkbox" class="dropdown-toggle" checked>
              <label class="dropdown-label">
                <div><span><span>L1</span><span>L2</span><span>L3</span></span></div>
              </label>
              <input id="t2" type="checkbox" class="dropdown-toggle">
              <label class="dropdown-label">
                <div><span><span>R1</span><span>R2</span></span></div>
              </label>
            </div>
            <form>
              <input type="radio" class="r" checked>
              <input type="radio" class="r" disabled>
              <input type="text" class="tx">
              <button class="btn">Ok</button>
              <button class="btn" disabled>No</button>
              <select>
                <option value="a">A</option>
                <option value="b" selected>B</option>
                <option value="c" disabled>C</option>
              </select>
              <fieldset disabled>
                <legend><button class="in-legend">LegendBtn</button></legend>
                <button class="in-fs">FsBtn</button>
                <legend><button class="in-second-legend">SecondLegendBtn</button></legend>
              </fieldset>
            </form>
            <div class="boxes">
              <div class="e1"></div>
              <div class="e2"><!-- only comment --></div>
              <div class="e3"> </div>
              <div class="e4"><span>x</span></div>
              <p class="sib a">1</p>
              <p class="sib b">2</p>
              <p class="sib c">3</p>
            </div>
        </body></html>"#;
        let tree = parse_html(html);
        let rules = [
            ".dropdown-toggle:checked ~ .dropdown-label div span span:nth-child(2)",
            ".dropdown-toggle:not(:checked) ~ .dropdown-label div span span:nth-child(2)",
            "input:checked",
            "input:not(:checked)",
            "option:checked",
            "button:disabled",
            "button:enabled",
            "button:not(:disabled)",
            "button:not(:enabled)",
            ".in-legend:enabled",
            ".in-fs:disabled",
            ".in-second-legend:disabled",
            ".boxes > div:empty",
            ".boxes > div:not(:empty)",
            ".sib.a + .sib",
            ".sib.a ~ .sib",
            ".sib.a + .sib.b + .sib.c",
            "input:checked + .dropdown-label",
        ];

        let idx = tree.compile_rule_index(&rules);
        for (ri, rh) in idx.rule_hashes.iter().enumerate() {
            assert!(
                !matches!(rh.plain_plan, FastListPlan::General { .. }),
                "rule {ri} ({}) must NOT fall back to General",
                rules[ri]
            );
        }

        let fast_sets = tree.rule_match_sets(&rules);
        for (ri, &sel) in rules.iter().enumerate() {
            let expected: Vec<usize> = tree
                .query_selector_all(sel)
                .expect("valid selector")
                .into_iter()
                .map(|id| id.index())
                .collect();
            let actual: Vec<usize> = fast_sets
                .hits
                .get(&ri)
                .map(|v| v.iter().map(|&(i, _)| i).collect())
                .unwrap_or_default();
            assert_eq!(actual, expected, "parity mismatch on rule {ri}: {sel}");
        }
    }

    #[test]
    fn wave25_s2b_lang_fast_plan_exact_parity_with_servo() {
        use super::FastListPlan;
        use crate::tree::{Attribute, NodeData, ShadowRootMode};
        use crate::tree_sink::parse_html;
        use diting_html5ever::{LocalName, QualName, ns};

        // 1. Document with `<meta http-equiv="Content-Language">`, nested `lang`,
        //    `lang=""` reset, `xml:lang` override, RFC 4647 wildcards/singletons,
        //    and Shadow DOM host language inheritance.
        let html = r#"<!DOCTYPE html><html><head>
            <meta http-equiv="Content-Language" content="  fr-CA  ">
        </head><body>
            <div id="from-meta" class="lbl">M</div>
            <section lang="en" class="en-sec">
                <span id="en-child" class="lbl">E</span>
                <span id="reset" lang="" class="lbl">R</span>
                <span id="zh" lang="zh-Hant-HK" class="lbl">Z</span>
                <span id="sing" lang="en-x-US" class="lbl">S</span>
                <span id="bad-sub" lang="en-toolongsubtag" class="lbl">B</span>
                <div id="host" lang="ja"></div>
            </section>
            <div id="xml-ov" lang="en" class="lbl">X</div>
        </body></html>"#;
        let tree = parse_html(html);
        let xml_ov = tree.get_element_by_id("xml-ov").unwrap();
        tree.with_node_mut(xml_ov, |n| {
            if let NodeData::Element { attrs, .. } = &mut n.data {
                attrs.push(Attribute {
                    name: QualName::new(Some("xml".into()), ns!(xml), LocalName::from("lang")),
                    value: "ko-KR".to_string(),
                });
            }
        });
        let host = tree.get_element_by_id("host").unwrap();
        let sr = tree
            .attach_shadow_root(host, ShadowRootMode::Open)
            .expect("shadow root");
        let s_leaf = tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from("span")),
            attrs: vec![Attribute {
                name: QualName::new(None, ns!(), LocalName::from("class")),
                value: "lbl".to_string(),
            }],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        tree.append_child(sr, s_leaf);

        let rules = [
            ".lbl:lang(ja), .lbl:lang(ko), .lbl:lang(zh)",
            ".lbl:lang(ja, ko, zh)",
            ".lbl:lang(en)",
            ".lbl:lang(fr)",
            ".lbl:lang(fr-CA)",
            ".lbl:lang(zh-HK)",
            ".lbl:lang(\"*-HK\")",
            ".lbl:lang(en-US)",
            ".lbl:lang(\"*\")",
            ".en-sec:lang(en) .lbl:lang(zh-Hant)",
        ];
        let idx = tree.compile_rule_index(&rules);
        // Rule 0 shares `.lbl` across 3 branches -> bucket_keys must dedup to 1 key!
        assert_eq!(idx.bucket_key_spans[0].1, 1);
        for (ri, rh) in idx.rule_hashes.iter().enumerate() {
            assert!(
                !matches!(rh.plain_plan, FastListPlan::General { .. }),
                "lang rule {ri} ({}) fell back to General",
                rules[ri]
            );
        }
        let sets = tree.rule_match_sets(&rules);
        for (ri, &sel) in rules.iter().enumerate() {
            let mut expected: Vec<usize> = tree
                .query_selector_all(sel)
                .expect("valid selector")
                .into_iter()
                .map(|id| id.index())
                .collect();
            // Include shadow DOM element checked via direct `matches_selector` oracle.
            if tree
                .query_selector_all_from(sr, sel)
                .expect("valid")
                .contains(&s_leaf)
            {
                expected.push(s_leaf.index());
            }
            expected.sort_unstable();
            let actual: Vec<usize> = sets
                .hits
                .get(&ri)
                .map(|v| v.iter().map(|&(i, _)| i).collect())
                .unwrap_or_default();
            assert_eq!(actual, expected, "lang parity mismatch on rule {ri}: {sel}");
        }

        // Detached tree without any `lang` attr MUST NOT inherit `<meta>` from document.
        let det = tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from("div")),
            attrs: vec![Attribute {
                name: QualName::new(None, ns!(), LocalName::from("class")),
                value: "lbl".to_string(),
            }],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        let det_sets = tree.rule_match_sets_within(&rules, &[det]);
        assert!(det_sets.hits.is_empty());
    }

    #[test]
    fn wave25_s2b_interaction_and_read_write_fast_plan_parity_with_servo() {
        use super::FastListPlan;
        use crate::tree_sink::parse_html;

        let html = r#"<!DOCTYPE html><html><body>
            <section class="todo-area">
                <input id="new-todo" class="new-todo" type="text">
                <input id="ro" class="inp" type="text" readonly>
                <input id="cb" class="toggle" type="checkbox">
                <label id="lbl">Item</label>
                <textarea id="ta"></textarea>
                <textarea id="ta-dis" disabled></textarea>
                <div id="ce" contenteditable="true">
                    <span id="ce-child">editable</span>
                    <span id="ce-off" contenteditable="false"><b id="ce-off-b">no</b></span>
                </div>
                <dialog id="dlg" open><button id="dlg-btn">OK</button></dialog>
            </section>
        </body></html>"#;
        let tree = parse_html(html);
        let new_todo = tree.get_element_by_id("new-todo").unwrap();
        let cb = tree.get_element_by_id("cb").unwrap();
        let dlg = tree.get_element_by_id("dlg").unwrap();
        let dlg_btn = tree.get_element_by_id("dlg-btn").unwrap();
        tree.set_modal_dialog(dlg, true);

        let rules = [
            ".todo-area :focus, .todo-area .toggle:focus + label",
            ".todo-area :focus-visible",
            ".todo-area:focus-within",
            ".todo-area :not(:focus)",
            ".todo-area :hover",
            ".todo-area:hover",
            ".todo-area :active",
            ".todo-area:active",
            "input:read-only",
            "input:read-write",
            ":read-write",
            ":read-only",
            "input:not(:read-only)",
        ];
        let idx = tree.compile_rule_index(&rules);
        for (ri, rh) in idx.rule_hashes.iter().enumerate() {
            assert!(
                !matches!(rh.plain_plan, FastListPlan::General { .. }),
                "interaction/read-write rule {ri} ({}) fell back to General",
                rules[ri]
            );
        }

        let check_parity = |label: &str| {
            let fast = tree.rule_match_sets(&rules);
            for (ri, &sel) in rules.iter().enumerate() {
                let expected: Vec<usize> = tree
                    .query_selector_all(sel)
                    .expect("valid selector")
                    .into_iter()
                    .map(|id| id.index())
                    .collect();
                let actual: Vec<usize> = fast
                    .hits
                    .get(&ri)
                    .map(|v| v.iter().map(|&(i, _)| i).collect())
                    .unwrap_or_default();
                assert_eq!(actual, expected, "{label}: mismatch on rule {ri} ({sel})");
            }
        };

        check_parity("idle");

        tree.set_focused_node(Some(new_todo));
        check_parity("focused new-todo");

        tree.set_focused_node(Some(cb));
        tree.set_hovered_node(Some(cb));
        tree.set_active_node(Some(cb));
        check_parity("focus+hover+active cb");

        // Modal dialog top-layer isolation: hovering/focusing inside modal `<dialog>`
        // must NOT bubble `:hover` / `:active` / `:focus-within` to `.todo-area`!
        tree.set_focused_node(Some(dlg_btn));
        tree.set_hovered_node(Some(dlg_btn));
        tree.set_active_node(Some(dlg_btn));
        check_parity("modal dialog isolation");

        // `active_self_only` mode: only target itself matches `:active`.
        tree.set_active_node_mode(Some(cb), true);
        check_parity("active_self_only");

        // `active_control`: matches `:active` when `!active_self_only`.
        tree.set_active_node_mode(None, false);
        tree.set_active_control(Some(new_todo));
        check_parity("active_control");
    }
}
