//! Single-compound direct `&Node` rule matcher and interaction-state
//! fast-rejection masks for [`super::probe`].
//!
//! Kept in its own submodule of `match_index` so `probe.rs` stays well below
//! the 1,500-line god-file cap.

use diting_html5ever::{LocalName, QualName, local_name, ns};
use diting_selectors::attr::{AttrSelectorOperator, ParsedCaseSensitivity};
use diting_selectors::parser::{
    AnPlusB, Combinator, Component, NthSelectorData, NthType, Selector, SelectorList,
};
use rustc_hash::FxHashSet;

use super::super::rule_compile::selector_crosses_shadow;
use super::super::{DitingSelector, PseudoClass};
use super::invalidation::{Bloom128, SelectorBloomFilter};
use crate::tree::{Attribute, DomTree, DomTreeInner, Node, NodeData, NodeId};

#[path = "buckets.rs"]
mod buckets;
#[path = "fast_eval.rs"]
mod fast_eval;

pub(in crate::selector) use buckets::RuleBuckets;
pub(crate) use buckets::WithinWideCache;
pub(super) use buckets::{
    PrecomputedBucketKey, bucket_compiled_rule_recording, insert_precomputed_rule_keys,
    rule_gate_masks,
};
use fast_eval::{
    CHILD_FIRST, CHILD_LAST, CHILD_NOT_FIRST, CHILD_NOT_LAST, CHILD_NOT_ONLY, FastCompoundExtra,
    FastTagSet, ST_CHECKED, ST_DISABLED, ST_EMPTY, ST_ENABLED, ST_NOT_CHECKED, ST_NOT_DISABLED,
    ST_NOT_EMPTY, ST_NOT_ENABLED, matches_extra,
};
pub(super) use fast_eval::{FastEvalOutcome, elem_is_disabled_inner};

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

fn compound_own_bloom128(comp: &FastCompoundRule) -> Bloom128 {
    let mut m = Bloom128::ZERO;
    match comp {
        FastCompoundRule::Always | FastCompoundRule::Root | FastCompoundRule::NotRoot => {}
        FastCompoundRule::Class(c) | FastCompoundRule::ClassNotRoot(c) => m.insert_key(b'c', c),
        FastCompoundRule::Class2(c1, c2) => {
            m.insert_key(b'c', c1);
            m.insert_key(b'c', c2);
        }
        FastCompoundRule::Tag { lower, .. } => m.insert_key(b't', lower.as_ref()),
        FastCompoundRule::TagClass { lower, class, .. } => {
            m.insert_key(b't', lower.as_ref());
            m.insert_key(b'c', class);
        }
        FastCompoundRule::Id(i) => m.insert_key(b'#', i),
        FastCompoundRule::Attr(FastRuleAttr::Exists { lower, .. })
        | FastCompoundRule::Attr(FastRuleAttr::Exact { lower, .. }) => {
            m.insert_key(b'[', lower.as_ref());
        }
        FastCompoundRule::Multi {
            tag,
            id,
            classes,
            attr,
            ..
        } => {
            if let Some((lower, _)) = tag {
                m.insert_key(b't', lower.as_ref());
            }
            if let Some(i) = id {
                m.insert_key(b'#', i);
            }
            for c in classes.iter() {
                m.insert_key(b'c', c);
            }
            if let Some(FastRuleAttr::Exists { lower, .. } | FastRuleAttr::Exact { lower, .. }) =
                attr
            {
                m.insert_key(b'[', lower.as_ref());
            }
        }
    }
    m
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
        ) {
            return false;
        }
        if self.ancestors.is_empty() {
            return true;
        }
        match_chain_combinators(inner, node_id, anc_stack, &self.ancestors, is_xml, quirks)
    }
}

#[inline]
fn node_matches_ancestor(
    comp: &FastCompoundRule,
    inner: &DomTreeInner,
    node_id: NodeId,
    node: &Node,
    is_xml: bool,
    quirks: bool,
) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    let is_html_in_html = !is_xml && name.ns == ns!(html);
    comp.matches_ancestor_direct(inner, node_id, name, attrs, is_html_in_html, quirks)
}

fn match_chain_combinators(
    inner: &DomTreeInner,
    cur_id: NodeId,
    anc_stack: &[(NodeId, Bloom128, Bloom128)],
    rest: &[(FastCompoundRule, FastComb, Bloom128)],
    is_xml: bool,
    quirks: bool,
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
            if !node_matches_ancestor(comp, inner, parent_id, node, is_xml, quirks) {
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
                if node_matches_ancestor(comp, inner, anc_id, node, is_xml, quirks) {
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
                    if !node_matches_ancestor(comp, inner, sid, sn, is_xml, quirks) {
                        return false;
                    }
                    if tail.is_empty() {
                        return true;
                    }
                    return match_chain_combinators(inner, sid, anc_stack, tail, is_xml, quirks);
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
                    && node_matches_ancestor(comp, inner, sid, sn, is_xml, quirks)
                    && (tail.is_empty()
                        || match_chain_combinators(inner, sid, anc_stack, tail, is_xml, quirks))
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
    /// Comma-separated list of pure simple compounds sorted descending by
    /// specificity so the first matching branch immediately yields the exact
    /// winning specificity.
    MultiSimple(Box<[(FastCompoundRule, u32)]>),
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
    #[inline]
    pub(super) fn common_state_mask(&self) -> u8 {
        match self {
            Self::General {
                common_state_mask, ..
            } => *common_state_mask,
            _ => 0,
        }
    }

    pub(super) fn reduce_by_single_bucket_key(
        &mut self,
        key_class: Option<&str>,
        key_id: Option<&str>,
    ) {
        match self {
            Self::SingleSimple(comp, _) => comp.reduce_by_single_bucket_key(key_class, key_id),
            Self::SingleChain(ch) => ch.subject.reduce_by_single_bucket_key(key_class, key_id),
            _ => {}
        }
    }

    pub(super) fn build(
        list: Option<&SelectorList<DitingSelector>>,
        blooms: &[SelectorBloomFilter],
    ) -> Self {
        let Some(list) = list else {
            return Self::Never;
        };
        let slice = list.slice();
        if slice.is_empty() {
            return Self::Never;
        }
        if slice.len() == 1 {
            let sel = &slice[0];
            if let Some(simple) = classify_single_compound(sel) {
                return Self::SingleSimple(simple, sel.specificity());
            }
            if let Some(b) = blooms.first()
                && let Some(chain) = classify_chain(sel, b)
            {
                return Self::SingleChain(Box::new(chain));
            }
        } else {
            // Pure tag-name lists of ANY length (e.g. Eric Meyer's 81-tag reset)
            // collapse into a single O(1) `FxHashSet<LocalName>` lookup.
            let first_spec = slice[0].specificity();
            let mut all_pure_tags = true;
            let mut any_diff_case = false;
            let mut tag_pairs: Vec<(LocalName, LocalName)> = Vec::new();
            if slice.len() >= 4 {
                tag_pairs.reserve(slice.len());
                for sel in slice {
                    if sel.specificity() != first_spec {
                        all_pure_tags = false;
                        break;
                    }
                    if let Some(FastCompoundRule::Tag { lower, exact }) =
                        classify_single_compound(sel)
                    {
                        if lower != exact {
                            any_diff_case = true;
                        }
                        tag_pairs.push((lower, exact));
                    } else {
                        all_pure_tags = false;
                        break;
                    }
                }
                if all_pure_tags {
                    let mut lower_set =
                        FxHashSet::with_capacity_and_hasher(tag_pairs.len(), Default::default());
                    let mut exact_set = any_diff_case.then(|| {
                        FxHashSet::with_capacity_and_hasher(tag_pairs.len(), Default::default())
                    });
                    for (lo, ex) in tag_pairs {
                        lower_set.insert(lo);
                        if let Some(ref mut es) = exact_set {
                            es.insert(ex);
                        }
                    }
                    return Self::TagSet(Box::new(FastTagSet {
                        lower: lower_set,
                        exact: exact_set,
                        specificity: first_spec,
                    }));
                }
            }
            if slice.len() <= 32 {
                let mut items: Vec<(FastCompoundRule, u32)> = Vec::with_capacity(slice.len());
                let mut all_simple = true;
                for sel in slice {
                    if let Some(simple) = classify_single_compound(sel) {
                        items.push((simple, sel.specificity()));
                    } else {
                        all_simple = false;
                        break;
                    }
                }
                if all_simple {
                    // Sort descending by specificity so the first hit wins.
                    items.sort_by_key(|a| std::cmp::Reverse(a.1));
                    return Self::MultiSimple(items.into_boxed_slice());
                }
                if blooms.len() == slice.len() {
                    let mut chains: Vec<FastChainRule> = Vec::with_capacity(slice.len());
                    let mut all_chain = true;
                    for (sel, b) in slice.iter().zip(blooms.iter()) {
                        if let Some(ch) = classify_chain(sel, b) {
                            chains.push(ch);
                        } else {
                            all_chain = false;
                            break;
                        }
                    }
                    if all_chain {
                        chains.sort_by_key(|c| std::cmp::Reverse(c.specificity));
                        return Self::MultiChain(chains.into_boxed_slice());
                    }
                }
            }
        }
        let needs_servo_bloom = blooms
            .iter()
            .any(|b| b.ancestor.packed_hashes != [0, 0, 0] || !b.any_anc_hashes.is_empty());
        let common_state_mask = match blooms.first() {
            None => 0,
            Some(first) => {
                let mut acc = first.req_state_mask;
                for b in &blooms[1..] {
                    acc &= b.req_state_mask;
                    if acc == 0 {
                        break;
                    }
                }
                acc
            }
        };
        Self::General {
            needs_servo_bloom,
            common_state_mask,
        }
    }
}

#[derive(Default)]
struct CompoundAcc {
    tag: Option<(LocalName, LocalName)>,
    id: Option<Box<str>>,
    classes: Vec<Box<str>>,
    attr: Option<FastRuleAttr>,
    not_root: bool,
    require_root: bool,
    child_flags: u8,
    state_flags: u8,
    nth_child_exact: u16,
    not_classes: Vec<Box<str>>,
    not_attrs: Vec<FastRuleAttr>,
}

impl CompoundAcc {
    fn push_nth(&mut self, nth_data: &NthSelectorData) -> bool {
        if nth_data.ty.is_of_type() {
            return false;
        }
        match (nth_data.ty, nth_data.an_plus_b) {
            (NthType::Child, AnPlusB(0, 1)) => {
                self.child_flags |= CHILD_FIRST;
                true
            }
            (NthType::LastChild, AnPlusB(0, 1)) => {
                self.child_flags |= CHILD_LAST;
                true
            }
            (NthType::OnlyChild, _) => {
                self.child_flags |= CHILD_FIRST | CHILD_LAST;
                true
            }
            (NthType::Child, AnPlusB(0, b)) if (2..=i32::from(u16::MAX)).contains(&b) => {
                let b_u16 = b as u16;
                if self.nth_child_exact == 0 || self.nth_child_exact == b_u16 {
                    self.nth_child_exact = b_u16;
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn push_negated_single(&mut self, comp: &Component<DitingSelector>, allow_root: bool) -> bool {
        match comp {
            Component::Root | Component::NonTSPseudoClass(PseudoClass::Root) if allow_root => {
                self.not_root = true;
                true
            }
            Component::Class(ident) => {
                if self.not_classes.len() >= 4 {
                    return false;
                }
                self.not_classes.push(ident.0.as_str().into());
                true
            }
            Component::AttributeInNoNamespaceExists {
                local_name,
                local_name_lower,
            } => {
                if self.not_attrs.len() >= 2 {
                    return false;
                }
                self.not_attrs.push(FastRuleAttr::Exists {
                    lower: local_name_lower.0.clone(),
                    exact: local_name.0.clone(),
                });
                true
            }
            Component::AttributeInNoNamespace {
                local_name,
                operator: AttrSelectorOperator::Equal,
                value,
                case_sensitivity,
            } => {
                if self.not_attrs.len() >= 2 {
                    return false;
                }
                self.not_attrs.push(FastRuleAttr::Exact {
                    lower: local_name.0.clone(),
                    value: value.0.as_str().into(),
                    case_sensitivity: *case_sensitivity,
                });
                true
            }
            Component::Nth(nth_data) if !nth_data.ty.is_of_type() => {
                match (nth_data.ty, nth_data.an_plus_b) {
                    (NthType::Child, AnPlusB(0, 1)) => {
                        self.child_flags |= CHILD_NOT_FIRST;
                        true
                    }
                    (NthType::LastChild, AnPlusB(0, 1)) => {
                        self.child_flags |= CHILD_NOT_LAST;
                        true
                    }
                    (NthType::OnlyChild, _) => {
                        self.child_flags |= CHILD_NOT_ONLY;
                        true
                    }
                    _ => false,
                }
            }
            Component::Empty => {
                self.state_flags |= ST_NOT_EMPTY;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::Checked) => {
                self.state_flags |= ST_NOT_CHECKED;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::Disabled) => {
                self.state_flags |= ST_NOT_DISABLED;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::Enabled) => {
                self.state_flags |= ST_NOT_ENABLED;
                true
            }
            _ => false,
        }
    }

    fn push_component(&mut self, comp: &Component<DitingSelector>, allow_root: bool) -> bool {
        match comp {
            Component::ExplicitUniversalType | Component::ExplicitAnyNamespace => true,
            Component::Root | Component::NonTSPseudoClass(PseudoClass::Root) if allow_root => {
                self.require_root = true;
                true
            }
            Component::Empty => {
                self.state_flags |= ST_EMPTY;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::Checked) => {
                self.state_flags |= ST_CHECKED;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::Disabled) => {
                self.state_flags |= ST_DISABLED;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::Enabled) => {
                self.state_flags |= ST_ENABLED;
                true
            }
            Component::LocalName(ln) => {
                if self.tag.is_some() {
                    return false;
                }
                self.tag = Some((ln.lower_name.0.clone(), ln.name.0.clone()));
                true
            }
            Component::ID(ident) => {
                if self.id.is_some() {
                    return false;
                }
                self.id = Some(ident.0.as_str().into());
                true
            }
            Component::Class(ident) => {
                if self.classes.len() >= 4 {
                    return false;
                }
                self.classes.push(ident.0.as_str().into());
                true
            }
            Component::AttributeInNoNamespaceExists {
                local_name,
                local_name_lower,
            } => {
                if self.attr.is_some() {
                    return false;
                }
                self.attr = Some(FastRuleAttr::Exists {
                    lower: local_name_lower.0.clone(),
                    exact: local_name.0.clone(),
                });
                true
            }
            Component::AttributeInNoNamespace {
                local_name,
                operator: AttrSelectorOperator::Equal,
                value,
                case_sensitivity,
            } => {
                if self.attr.is_some() {
                    return false;
                }
                self.attr = Some(FastRuleAttr::Exact {
                    lower: local_name.0.clone(),
                    value: value.0.as_str().into(),
                    case_sensitivity: *case_sensitivity,
                });
                true
            }
            Component::Nth(nth_data) => self.push_nth(nth_data),
            Component::Negation(list) if !list.slice().is_empty() && list.slice().len() <= 4 => {
                // `:not(S1, S2, ...)` equals `(!S1) && (!S2) && ...`. Accept when
                // every argument is a single supported simple component.
                for sub in list.slice() {
                    let mut iter = sub.iter_raw_match_order();
                    let Some(first) = iter.next() else {
                        return false;
                    };
                    if iter.next().is_some() || !self.push_negated_single(first, allow_root) {
                        return false;
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn finish(mut self) -> FastCompoundRule {
        let extra = if self.child_flags != 0
            || self.state_flags != 0
            || self.nth_child_exact != 0
            || !self.not_classes.is_empty()
            || !self.not_attrs.is_empty()
        {
            Some(Box::new(FastCompoundExtra {
                child_flags: self.child_flags,
                state_flags: self.state_flags,
                nth_child_exact: self.nth_child_exact,
                not_classes: self.not_classes.into_boxed_slice(),
                not_attrs: self.not_attrs.into_boxed_slice(),
            }))
        } else {
            None
        };
        if extra.is_some() {
            return FastCompoundRule::Multi {
                tag: self.tag,
                id: self.id,
                classes: self.classes.into_boxed_slice(),
                attr: self.attr,
                not_root: self.not_root,
                require_root: self.require_root,
                extra,
            };
        }
        match (
            self.tag,
            self.id,
            self.classes.len(),
            self.attr,
            self.not_root,
            self.require_root,
        ) {
            (None, None, 0, None, false, false) => FastCompoundRule::Always,
            (None, None, 0, None, false, true) => FastCompoundRule::Root,
            (None, None, 0, None, true, false) => FastCompoundRule::NotRoot,
            (None, None, 1, None, false, false) => {
                FastCompoundRule::Class(self.classes.pop().expect("len == 1"))
            }
            (None, None, 1, None, true, false) => {
                FastCompoundRule::ClassNotRoot(self.classes.pop().expect("len == 1"))
            }
            (None, None, 2, None, false, false) => {
                let c2 = self.classes.pop().expect("len == 2");
                let c1 = self.classes.pop().expect("len == 1");
                FastCompoundRule::Class2(c1, c2)
            }
            (Some((lower, exact)), None, 0, None, false, false) => {
                FastCompoundRule::Tag { lower, exact }
            }
            (Some((lower, exact)), None, 1, None, false, false) => FastCompoundRule::TagClass {
                lower,
                exact,
                class: self.classes.pop().expect("len == 1"),
            },
            (None, Some(i), 0, None, false, false) => FastCompoundRule::Id(i),
            (None, None, 0, Some(a), false, false) => FastCompoundRule::Attr(a),
            (tag, id, _, attr, not_root, require_root) => FastCompoundRule::Multi {
                tag,
                id,
                classes: self.classes.into_boxed_slice(),
                attr,
                not_root,
                require_root,
                extra: None,
            },
        }
    }
}

fn classify_single_compound(sel: &Selector<DitingSelector>) -> Option<FastCompoundRule> {
    let mut acc = CompoundAcc::default();
    for comp in sel.iter_raw_match_order() {
        if !acc.push_component(comp, true) {
            return None;
        }
    }
    Some(acc.finish())
}

fn classify_chain(
    sel: &Selector<DitingSelector>,
    bloom: &SelectorBloomFilter,
) -> Option<FastChainRule> {
    if selector_crosses_shadow(sel) {
        return None;
    }
    let mut subject: Option<FastCompoundRule> = None;
    let mut ancestors: Vec<(FastCompoundRule, FastComb, Bloom128)> = Vec::new();
    let mut pending_comb = FastComb::Descendant;
    let mut cur = CompoundAcc::default();
    let mut is_subject = true;

    for comp in sel.iter_raw_match_order() {
        match comp {
            Component::Combinator(
                c @ (Combinator::Child
                | Combinator::Descendant
                | Combinator::NextSibling
                | Combinator::LaterSibling),
            ) => {
                let finished = std::mem::take(&mut cur).finish();
                if is_subject {
                    subject = Some(finished);
                    is_subject = false;
                } else {
                    let b = if matches!(pending_comb, FastComb::Child | FastComb::Descendant) {
                        compound_own_bloom128(&finished)
                    } else {
                        Bloom128::ZERO
                    };
                    ancestors.push((finished, pending_comb, b));
                }
                if ancestors.len() >= 7 {
                    return None;
                }
                pending_comb = match c {
                    Combinator::Child => FastComb::Child,
                    Combinator::Descendant => FastComb::Descendant,
                    Combinator::NextSibling => FastComb::NextSibling,
                    Combinator::LaterSibling => FastComb::LaterSibling,
                    _ => unreachable!(),
                };
            }
            Component::Combinator(_) => return None,
            _ => {
                if !cur.push_component(comp, is_subject) {
                    return None;
                }
            }
        }
    }
    let last = cur.finish();
    if is_subject {
        subject = Some(last);
    } else {
        let b = if matches!(pending_comb, FastComb::Child | FastComb::Descendant) {
            compound_own_bloom128(&last)
        } else {
            Bloom128::ZERO
        };
        ancestors.push((last, pending_comb, b));
    }
    Some(FastChainRule {
        subject: subject?,
        ancestors: ancestors.into_boxed_slice(),
        cum_mask: bloom.fast_mask,
        parent_mask: bloom.parent_mask,
        gp_mask: bloom.gp_mask,
        specificity: sel.specificity(),
    })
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
        // Zero-setup byte-slice HTML-ASCII-whitespace token scan (avoids
        // constructing a Two-Way `StrSearcher` per selector probe). Every
        // scanned token `[start..i)` is guaranteed whitespace-free, so a byte
        // match implies `want` contains no HTML ASCII whitespace.
        let mut i = 0usize;
        let w0 = wb[0];
        let wlast = wb[wlen - 1];
        while i < vlen {
            while i < vlen && is_html_ascii_ws(vb[i]) {
                i += 1;
            }
            let start = i;
            if start + wlen > vlen {
                return false;
            }
            while i < vlen && !is_html_ascii_ws(vb[i]) {
                i += 1;
            }
            if i - start == wlen && vb[start] == w0 && vb[i - 1] == wlast && &vb[start..i] == wb {
                return true;
            }
        }
        false
    } else {
        let mut i = 0usize;
        let w0 = wb[0].to_ascii_lowercase();
        let wlast = wb[wlen - 1].to_ascii_lowercase();
        while i < vlen {
            while i < vlen && is_html_ascii_ws(vb[i]) {
                i += 1;
            }
            let start = i;
            if start + wlen > vlen {
                return false;
            }
            while i < vlen && !is_html_ascii_ws(vb[i]) {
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
    /// (and testing `tag` first for `TagClass`/`Multi`).
    #[inline]
    fn matches_ancestor_direct(
        &self,
        inner: &DomTreeInner,
        node_id: NodeId,
        name: &QualName,
        attrs: &[Attribute],
        is_html_in_html: bool,
        quirks: bool,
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
}
