//! Compile-time classification of parsed Servo `SelectorList`s into
//! [`super::FastListPlan`] variants (`SingleSimple`, `TagSet`, `MultiSimple`,
//! `SingleChain`, `MultiChain`, or `General`).
//!
//! Split out of `fast_match.rs` to keep both files well under the 1,500-line
//! god-file cap (ARCHITECTURE.md §6 P2).

use diting_html5ever::LocalName;
use diting_selectors::attr::AttrSelectorOperator;
use diting_selectors::parser::{
    AnPlusB, Combinator, Component, NthSelectorData, NthType, Selector, SelectorList,
};
use rustc_hash::FxHashSet;

use super::super::super::rule_compile::selector_crosses_shadow;
use super::super::super::{DitingSelector, PseudoClass};
use super::super::invalidation::{Bloom128, SelectorBloomFilter};
use super::fast_eval::{
    CHILD_FIRST, CHILD_LAST, CHILD_NOT_FIRST, CHILD_NOT_LAST, CHILD_NOT_ONLY, FastCompoundExtra,
    FastTagSet, INTER_ACTIVE, INTER_FOCUS, INTER_FOCUS_VIS, INTER_FOCUS_WITHIN, INTER_HOVER,
    INTER_NOT_ACTIVE, INTER_NOT_FOCUS, INTER_NOT_FOCUS_VIS, INTER_NOT_FOCUS_WITHIN,
    INTER_NOT_HOVER, INTER_READ_ONLY, INTER_READ_WRITE, ST_CHECKED, ST_DISABLED, ST_EMPTY,
    ST_ENABLED, ST_NOT_CHECKED, ST_NOT_DISABLED, ST_NOT_EMPTY, ST_NOT_ENABLED,
};
use super::{FastChainRule, FastComb, FastCompoundRule, FastListPlan, FastRuleAttr};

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

impl FastListPlan {
    pub(in crate::selector::match_index) fn build(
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
                let mut items: Vec<(FastCompoundRule, u32, u8)> = Vec::with_capacity(slice.len());
                let mut all_simple = true;
                for (i, sel) in slice.iter().enumerate() {
                    if let Some(simple) = classify_single_compound(sel) {
                        let req_st = blooms.get(i).map_or(0, |b| b.req_state_mask);
                        items.push((simple, sel.specificity(), req_st));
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
    interact_flags: u16,
    nth_child_exact: u16,
    not_classes: Vec<Box<str>>,
    not_attrs: Vec<FastRuleAttr>,
    lang_groups: Vec<Box<[Box<str>]>>,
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
            Component::NonTSPseudoClass(PseudoClass::Focus) => {
                self.interact_flags |= INTER_NOT_FOCUS;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::FocusVisible) => {
                self.interact_flags |= INTER_NOT_FOCUS_VIS;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::FocusWithin) => {
                self.interact_flags |= INTER_NOT_FOCUS_WITHIN;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::Hover) => {
                self.interact_flags |= INTER_NOT_HOVER;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::Active) => {
                self.interact_flags |= INTER_NOT_ACTIVE;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::ReadOnly) => {
                self.interact_flags |= INTER_READ_WRITE;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::ReadWrite) => {
                self.interact_flags |= INTER_READ_ONLY;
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
            Component::NonTSPseudoClass(PseudoClass::Focus) => {
                self.interact_flags |= INTER_FOCUS;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::FocusVisible) => {
                self.interact_flags |= INTER_FOCUS_VIS;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::FocusWithin) => {
                self.interact_flags |= INTER_FOCUS_WITHIN;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::Hover) => {
                self.interact_flags |= INTER_HOVER;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::Active) => {
                self.interact_flags |= INTER_ACTIVE;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::ReadWrite) => {
                self.interact_flags |= INTER_READ_WRITE;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::ReadOnly) => {
                self.interact_flags |= INTER_READ_ONLY;
                true
            }
            Component::NonTSPseudoClass(PseudoClass::Lang(ranges)) => {
                if self.lang_groups.len() >= 2 {
                    return false;
                }
                let boxed: Box<[Box<str>]> = ranges
                    .iter()
                    .map(|r| r.as_str().into())
                    .collect::<Vec<_>>()
                    .into_boxed_slice();
                self.lang_groups.push(boxed);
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
            || self.interact_flags != 0
            || self.nth_child_exact != 0
            || !self.not_classes.is_empty()
            || !self.not_attrs.is_empty()
            || !self.lang_groups.is_empty()
        {
            Some(Box::new(FastCompoundExtra {
                child_flags: self.child_flags,
                state_flags: self.state_flags,
                interact_flags: self.interact_flags,
                nth_child_exact: self.nth_child_exact,
                not_classes: self.not_classes.into_boxed_slice(),
                not_attrs: self.not_attrs.into_boxed_slice(),
                lang_groups: self.lang_groups.into_boxed_slice(),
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
        req_state_mask: bloom.req_state_mask,
    })
}
