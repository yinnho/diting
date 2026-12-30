//! Single-compound direct `&Node` rule matcher and interaction-state
//! fast-rejection masks for [`super::probe`].
//!
//! Kept in its own submodule of `match_index` so `probe.rs` stays well below
//! the 1,500-line god-file cap.

use diting_html5ever::{LocalName, QualName, local_name, ns};
use diting_selectors::attr::{AttrSelectorOperator, ParsedCaseSensitivity};
use diting_selectors::parser::{Combinator, Component, Selector, SelectorList};
use rustc_hash::FxHashMap;

use super::super::rule_compile::selector_crosses_shadow;
use super::super::{DitingSelector, PseudoClass};
use super::invalidation::{Bloom128, RuleAncestorHashes, SelectorBloomFilter};
use crate::tree::{Attribute, DomTree, DomTreeInner, Node, NodeData, NodeId};

pub(super) const STATE_HOVER: u8 = 1 << 0;
pub(super) const STATE_ACTIVE: u8 = 1 << 1;
pub(super) const STATE_FOCUS: u8 = 1 << 2;

/// Snapshot of which tree-wide live interaction states are currently active.
/// If a selector requires a state bit that is 0 here (e.g. `:hover` when
/// `hovered_node()` is `None`), it is guaranteed to match zero elements.
#[inline]
pub(super) fn active_tree_state(tree: &DomTree) -> u8 {
    let mut bits = 0u8;
    if tree.hovered_node().is_some() {
        bits |= STATE_HOVER;
    }
    if tree.active_node().is_some() || tree.active_control().is_some() {
        bits |= STATE_ACTIVE;
    }
    if tree.focused_node().is_some() {
        bits |= STATE_FOCUS;
    }
    bits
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

/// Pure single-compound selector (no combinators, no pseudos except optional
/// `:not(:root)`, no namespaces, no `:is`/`:where`/`:has`/`:host`/`::part`/
/// `::slotted`) evaluated directly against `&Node` with zero `RefCell` borrow,
/// zero `AncestorBloom`, and zero `MatchingContext`.
pub(super) enum FastCompoundRule {
    Always,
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
    },
}

/// Pure ancestor/child chain (`A B`, `A > B`, `A B > C`, up to 4 compounds)
/// evaluated directly against `&DomTreeInner` with zero `RefCell` borrows,
/// zero 8 KB Servo `AncestorBloom` sync, and zero `MatchingContext`.
pub(super) struct FastChainRule {
    pub(super) subject: FastCompoundRule,
    /// `(ancestor_compound, direct_child_only)` in right-to-left match order.
    /// Empty when this branch is a single compound inside a `MultiChain` list.
    pub(super) ancestors: Box<[(FastCompoundRule, bool)]>,
    pub(super) cum_mask: Bloom128,
    pub(super) parent_mask: Bloom128,
    pub(super) gp_mask: Bloom128,
    pub(super) specificity: u32,
}

impl FastChainRule {
    /// Evaluate subject + ancestor chain after caller already verified
    /// `anc_blooms.matches(self.cum_mask, self.parent_mask, self.gp_mask)`.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn matches_after_bloom(
        &self,
        inner: &DomTreeInner,
        parent_elem: Option<NodeId>,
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
        match_chain_ancestors(
            inner,
            parent_elem,
            &self.ancestors,
            is_xml,
            quirks,
            inner.nodes.len(),
        )
    }
}

#[inline]
fn parent_elem_inner(inner: &DomTreeInner, node: &Node) -> Option<NodeId> {
    node.parent.filter(|&p| {
        inner.generations.get(p.index()).copied() == Some(p.generation())
            && inner
                .nodes
                .get(p.index())
                .and_then(Option::as_ref)
                .is_some_and(Node::is_element)
    })
}

#[inline]
fn node_matches_ancestor(comp: &FastCompoundRule, node: &Node, is_xml: bool, quirks: bool) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    let is_html_in_html = !is_xml && name.ns == ns!(html);
    comp.matches_ancestor_direct(name, attrs, is_html_in_html, quirks)
}

fn match_chain_ancestors(
    inner: &DomTreeInner,
    first_parent: Option<NodeId>,
    rest: &[(FastCompoundRule, bool)],
    is_xml: bool,
    quirks: bool,
    budget: usize,
) -> bool {
    let Some(((comp, child_only), tail)) = rest.split_first() else {
        return true;
    };
    let Some(mut cur_id) = first_parent else {
        return false;
    };
    if *child_only {
        let Some(node) = inner.nodes.get(cur_id.index()).and_then(Option::as_ref) else {
            return false;
        };
        if !node_matches_ancestor(comp, node, is_xml, quirks) {
            return false;
        }
        if tail.is_empty() {
            return true;
        }
        return match_chain_ancestors(
            inner,
            parent_elem_inner(inner, node),
            tail,
            is_xml,
            quirks,
            budget.saturating_sub(1),
        );
    }
    let tail_all_descendant = tail.iter().all(|(_, c)| !c);
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > budget {
            return false;
        }
        let Some(node) = inner.nodes.get(cur_id.index()).and_then(Option::as_ref) else {
            return false;
        };
        let next_parent = parent_elem_inner(inner, node);
        if node_matches_ancestor(comp, node, is_xml, quirks) {
            if tail.is_empty() {
                return true;
            }
            let ok = match_chain_ancestors(
                inner,
                next_parent,
                tail,
                is_xml,
                quirks,
                budget.saturating_sub(steps),
            );
            if ok || tail_all_descendant {
                return ok;
            }
        }
        let Some(np) = next_parent else {
            return false;
        };
        cur_id = np;
    }
}

/// Precompiled matching plan for one `SelectorList` (`plain`, `before`, or `after`).
#[derive(Default)]
pub(super) enum FastListPlan {
    #[default]
    Never,
    SingleSimple(FastCompoundRule, u32),
    /// Comma-separated list of pure simple compounds sorted descending by
    /// specificity so the first matching branch immediately yields the exact
    /// winning specificity.
    MultiSimple(Box<[(FastCompoundRule, u32)]>),
    /// Single pure ancestor/child chain (`A B`, `A > B`, up to 4 compounds)
    /// evaluated directly against `&DomTreeInner`.
    SingleChain(FastChainRule),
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
                return Self::SingleChain(chain);
            }
        } else if slice.len() <= 8 {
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
}

impl CompoundAcc {
    fn push_component(&mut self, comp: &Component<DitingSelector>, allow_not_root: bool) -> bool {
        match comp {
            Component::ExplicitUniversalType | Component::ExplicitAnyNamespace => true,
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
                if self.classes.len() >= 3 {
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
            Component::Negation(list) if allow_not_root && list.slice().len() == 1 => {
                let mut iter = list.slice()[0].iter_raw_match_order();
                let is_only_root = matches!(
                    iter.next(),
                    Some(Component::Root | Component::NonTSPseudoClass(PseudoClass::Root))
                ) && iter.next().is_none();
                if is_only_root {
                    self.not_root = true;
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn finish(mut self) -> FastCompoundRule {
        match (
            self.tag,
            self.id,
            self.classes.len(),
            self.attr,
            self.not_root,
        ) {
            (None, None, 0, None, false) => FastCompoundRule::Always,
            (None, None, 1, None, false) => {
                FastCompoundRule::Class(self.classes.pop().expect("len == 1"))
            }
            (None, None, 1, None, true) => {
                FastCompoundRule::ClassNotRoot(self.classes.pop().expect("len == 1"))
            }
            (None, None, 2, None, false) => {
                let c2 = self.classes.pop().expect("len == 2");
                let c1 = self.classes.pop().expect("len == 1");
                FastCompoundRule::Class2(c1, c2)
            }
            (Some((lower, exact)), None, 0, None, false) => FastCompoundRule::Tag { lower, exact },
            (Some((lower, exact)), None, 1, None, false) => FastCompoundRule::TagClass {
                lower,
                exact,
                class: self.classes.pop().expect("len == 1"),
            },
            (None, Some(i), 0, None, false) => FastCompoundRule::Id(i),
            (None, None, 0, Some(a), false) => FastCompoundRule::Attr(a),
            (tag, id, _, attr, not_root) => FastCompoundRule::Multi {
                tag,
                id,
                classes: self.classes.into_boxed_slice(),
                attr,
                not_root,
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
    let mut ancestors: Vec<(FastCompoundRule, bool)> = Vec::new();
    let mut pending_child_only = false;
    let mut cur = CompoundAcc::default();
    let mut is_subject = true;

    for comp in sel.iter_raw_match_order() {
        match comp {
            Component::Combinator(Combinator::Child | Combinator::Descendant) => {
                let finished = std::mem::take(&mut cur).finish();
                if is_subject {
                    subject = Some(finished);
                    is_subject = false;
                } else {
                    ancestors.push((finished, pending_child_only));
                }
                if ancestors.len() >= 3 {
                    return None;
                }
                pending_child_only = matches!(comp, Component::Combinator(Combinator::Child));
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
        ancestors.push((last, pending_child_only));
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
        // Boundary-checked substring search: skips non-matching bytes without
        // per-byte whitespace branching on unrelated class tokens.
        // Because any valid HTML class token contains no HTML ASCII whitespace,
        // no whole-token match can overlap a failed `[start..end)` span, so
        // jumping to `end` (always a UTF-8 char boundary) is exact.
        let mut off = 0usize;
        while let Some(rel) = class_val[off..].find(want) {
            let start = off + rel;
            let end = start + wlen;
            let left_ok = start == 0 || is_html_ascii_ws(vb[start - 1]);
            let right_ok = end == vlen || is_html_ascii_ws(vb[end]);
            if left_ok && right_ok {
                return !wb.iter().any(|&b| is_html_ascii_ws(b));
            }
            off = end;
        }
        false
    } else {
        let mut i = 0usize;
        let w0 = wb[0].to_ascii_lowercase();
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
                && vb[start..i].eq_ignore_ascii_case(wb)
            {
                return true;
            }
        }
        false
    }
}

/// Probe `bucket` with the ASCII-lowercased form of `key`, using a stack
/// buffer for keys `<= 64` bytes (zero heap allocation on camelCase SVG tags
/// and attributes like `foreignObject` / `viewBox` / `preserveAspectRatio`).
#[inline]
fn probe_ascii_lower(
    bucket: &FxHashMap<String, Vec<u32>>,
    key: &str,
    probe: &mut impl FnMut(&FxHashMap<String, Vec<u32>>, &str),
) {
    let kb = key.as_bytes();
    if !kb.iter().any(u8::is_ascii_uppercase) {
        probe(bucket, key);
        return;
    }
    if kb.len() <= 64 {
        let mut buf = [0u8; 64];
        for (dst, &src) in buf[..kb.len()].iter_mut().zip(kb) {
            *dst = src.to_ascii_lowercase();
        }
        // SAFETY: lowercasing ASCII bytes inside valid UTF-8 preserves valid UTF-8.
        let lower = unsafe { std::str::from_utf8_unchecked(&buf[..kb.len()]) };
        probe(bucket, lower);
    } else {
        probe(bucket, &key.to_ascii_lowercase());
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

/// Unkeyed rule gated by a non-empty ancestor/parent/grandparent Bloom mask
/// and/or required tree interaction state (`:hover`/`:active`/`:focus*`).
/// Evaluated once per distinct parent element during probing instead of once
/// per descendant.
#[derive(Clone, Copy)]
pub(in crate::selector) struct UnkeyedGatedEntry {
    pub(in crate::selector) ri: u32,
    pub(in crate::selector) cum: Bloom128,
    pub(in crate::selector) parent: Bloom128,
    pub(in crate::selector) gp: Bloom128,
    pub(in crate::selector) req_state: u8,
}

/// Cached static candidate elements & `SubBuckets` for repeated `wide` rule
/// reprobes in `within.rs` (e.g., repeated checkbox/focus/hover toggles with
/// unchanged DOM structure and unchanged classes/ids/attrs).
pub(super) struct WithinWideCache {
    pub(super) root: NodeId,
    pub(super) rules: Box<[usize]>,
    pub(super) sub: super::probe::SubBuckets,
    pub(super) candidate_elems: Box<[NodeId]>,
}

/// Compute the interaction-state bits required by EVERY non-empty selector list
/// (`plain`, `before`, `after`) of a rule, plus its rule-wide `(cum, parent, gp)`
/// Bloom128 gate masks for `unkeyed_gated` partitioning.
pub(super) fn rule_gate_masks(
    rh: &RuleAncestorHashes,
) -> Option<(Bloom128, Bloom128, Bloom128, u8)> {
    let mut any = false;
    let mut cum = Bloom128::ZERO;
    let mut parent = Bloom128::ZERO;
    let mut gp = Bloom128::ZERO;
    let mut req_state = 0u8;

    for (plan, c, p, g) in [
        (
            &rh.plain_plan,
            rh.plain_common_mask,
            rh.plain_parent_mask,
            rh.plain_gp_mask,
        ),
        (
            &rh.before_plan,
            rh.before_common_mask,
            rh.before_parent_mask,
            rh.before_gp_mask,
        ),
        (
            &rh.after_plan,
            rh.after_common_mask,
            rh.after_parent_mask,
            rh.after_gp_mask,
        ),
    ] {
        if matches!(plan, FastListPlan::Never) {
            continue;
        }
        let st = plan.common_state_mask();
        if !any {
            any = true;
            cum = c;
            parent = p;
            gp = g;
            req_state = st;
        } else {
            cum = cum.intersect(c);
            parent = parent.intersect(p);
            gp = gp.intersect(g);
            req_state &= st;
        }
    }
    any.then_some((cum, parent, gp, req_state))
}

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
    pub(in crate::selector) unkeyed_gated: Vec<UnkeyedGatedEntry>,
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

fn compact_buckets(map: &mut FxHashMap<String, Vec<u32>>) {
    for v in map.values_mut() {
        // Buckets are populated in non-decreasing rule order; deduplicating
        // once here guarantees strictly ascending unique entries per bucket.
        v.dedup();
        v.shrink_to_fit();
    }
    map.shrink_to_fit();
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
        self.unkeyed_gated.shrink_to_fit();
    }

    pub(super) fn partition_unkeyed(&mut self, rule_hashes: &[RuleAncestorHashes]) {
        if self.unkeyed.is_empty() {
            return;
        }
        let mut kept = Vec::new();
        for ri_u32 in self.unkeyed.drain(..) {
            let Some(rh) = rule_hashes.get(ri_u32 as usize) else {
                kept.push(ri_u32);
                continue;
            };
            let Some((cum, parent, gp, req_state)) = rule_gate_masks(rh) else {
                continue;
            };
            if !cum.is_empty() || !parent.is_empty() || !gp.is_empty() || req_state != 0 {
                self.unkeyed_gated.push(UnkeyedGatedEntry {
                    ri: ri_u32,
                    cum,
                    parent,
                    gp,
                    req_state,
                });
            } else {
                kept.push(ri_u32);
            }
        }
        kept.shrink_to_fit();
        self.unkeyed = kept;
        self.unkeyed_gated.shrink_to_fit();
    }

    /// Probe an element node against these buckets, appending candidate rule
    /// indices to `candidates`. Returns `true` if `candidates` may be unsorted
    /// or contain duplicates and therefore needs `sort_unstable` + `dedup`.
    pub(in crate::selector) fn probe_element(
        &self,
        node: &Node,
        local: &str,
        quirks: bool,
        is_root: bool,
        candidates: &mut Vec<usize>,
    ) -> bool {
        self.probe_element_with_attrs(node, local, quirks, is_root, candidates)
            .0
    }

    pub(super) fn probe_element_with_attrs<'n>(
        &self,
        node: &'n Node,
        local: &str,
        quirks: bool,
        is_root: bool,
        candidates: &mut Vec<usize>,
    ) -> (bool, Option<&'n str>, Option<&'n str>) {
        let mut need_sort = false;
        let mut class_val: Option<&'n str> = None;
        let mut id_val: Option<&'n str> = None;
        if !self.unkeyed.is_empty() {
            if let Some(&last) = candidates.last()
                && (self.unkeyed[0] as usize) <= last
            {
                need_sort = true;
            }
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
        if !self.by_tag.is_empty() {
            probe_ascii_lower(&self.by_tag, local, &mut probe);
        }
        if let Some(attrs) = node.attrs()
            && !attrs.is_empty()
        {
            let check_attr = !self.by_attr.is_empty();
            for attr in attrs {
                if check_attr {
                    probe_ascii_lower(&self.by_attr, attr.name.local.as_str(), &mut probe);
                }
                if class_val.is_none()
                    && attr.name.local == local_name!("class")
                    && attr.name.prefix.as_deref().is_none_or(str::is_empty)
                {
                    class_val = Some(attr.value.as_str());
                    if !check_attr && id_val.is_some() {
                        break;
                    }
                } else if id_val.is_none()
                    && attr.name.local == local_name!("id")
                    && attr.name.prefix.as_deref().is_none_or(str::is_empty)
                {
                    id_val = Some(attr.value.as_str());
                    if !check_attr && class_val.is_some() {
                        break;
                    }
                }
            }
            if !self.by_id.is_empty()
                && let Some(id) = id_val
            {
                probe(&self.by_id, id);
                if quirks && id.as_bytes().iter().any(u8::is_ascii_uppercase) {
                    probe_ascii_lower(&self.by_id, id, &mut probe);
                }
            }
            if !self.by_class.is_empty()
                && let Some(class) = class_val
            {
                // ASCII whitespace only, same as has_class (takumi #2400).
                let cb = class.as_bytes();
                let clen = cb.len();
                let mut i = 0usize;
                while i < clen {
                    while i < clen && is_html_ascii_ws(cb[i]) {
                        i += 1;
                    }
                    let start = i;
                    while i < clen && !is_html_ascii_ws(cb[i]) {
                        i += 1;
                    }
                    if start < i {
                        let c = &class[start..i];
                        probe(&self.by_class, c);
                        if quirks && cb[start..i].iter().any(u8::is_ascii_uppercase) {
                            probe_ascii_lower(&self.by_class, c, &mut probe);
                        }
                    }
                }
            }
        }
        (need_sort, class_val, id_val)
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
                } if id.as_deref() == Some(kid) => Self::Multi {
                    tag,
                    id: None,
                    classes,
                    attr,
                    not_root,
                },
                other => other,
            };
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn matches(
        &self,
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
            } => {
                if *not_root && is_root {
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
        name: &QualName,
        attrs: &[Attribute],
        is_html_in_html: bool,
        quirks: bool,
    ) -> bool {
        match self {
            Self::Always | Self::NotRoot => true,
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
                if !classes.is_empty() {
                    let Some(cv) = node_class_attr(attrs) else {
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
                true
            }
        }
    }
}
