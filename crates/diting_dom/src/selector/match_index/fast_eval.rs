//! Direct `&DomTreeInner` structural-pseudo / simple-negation evaluation,
//! O(1) tag-set matching, and [`FastListPlan::eval_fast`] dispatch.
//!
//! Split from `fast_match.rs` to keep both files well under the 1,500-line
//! god-file cap.

use diting_html5ever::{LocalName, QualName, local_name, ns};
use rustc_hash::FxHashSet;

use super::super::invalidation::{AncBlooms, Bloom128, FastAncestorBloom};
use super::{FastListPlan, FastRuleAttr, class_val_contains, matches_rule_attr};
use crate::tree::{Attribute, DomTreeInner, NodeData, NodeId};

pub(super) const CHILD_FIRST: u8 = 1 << 0;
pub(super) const CHILD_LAST: u8 = 1 << 1;
pub(super) const CHILD_NOT_FIRST: u8 = 1 << 2;
pub(super) const CHILD_NOT_LAST: u8 = 1 << 3;
pub(super) const CHILD_NOT_ONLY: u8 = 1 << 4;

pub(super) const ST_CHECKED: u8 = 1 << 0;
pub(super) const ST_NOT_CHECKED: u8 = 1 << 1;
pub(super) const ST_DISABLED: u8 = 1 << 2;
pub(super) const ST_NOT_DISABLED: u8 = 1 << 3;
pub(super) const ST_ENABLED: u8 = 1 << 4;
pub(super) const ST_NOT_ENABLED: u8 = 1 << 5;
pub(super) const ST_EMPTY: u8 = 1 << 6;
pub(super) const ST_NOT_EMPTY: u8 = 1 << 7;

/// Optional tree-structural, form-state, and simple-negation predicates on a
/// [`super::FastCompoundRule::Multi`] evaluated directly against
/// `&DomTreeInner` without `RefCell` borrows, `MatchingContext`, or Servo.
pub(in crate::selector::match_index) struct FastCompoundExtra {
    pub(super) child_flags: u8,
    pub(super) state_flags: u8,
    /// Exact 1-based `:nth-child(b)` (`a == 0, b >= 2`), or `0` if absent.
    pub(super) nth_child_exact: u16,
    pub(super) not_classes: Box<[Box<str>]>,
    pub(super) not_attrs: Box<[FastRuleAttr]>,
}

/// Pure tag-name set (`a,abbr,acronym,...,video`) of arbitrary length (e.g.
/// Eric Meyer's 81-tag reset in NewsSite-Next/Nuxt/CSS) evaluated via O(1)
/// interned `LocalName` hash lookup.
pub(in crate::selector::match_index) struct FastTagSet {
    pub(super) lower: FxHashSet<LocalName>,
    pub(super) exact: Option<FxHashSet<LocalName>>,
    pub(super) specificity: u32,
}

impl FastTagSet {
    #[inline]
    pub(super) fn matches(&self, name: &QualName, is_html_in_html: bool) -> bool {
        if is_html_in_html {
            self.lower.contains(&name.local)
        } else if let Some(ref exact) = self.exact {
            exact.contains(&name.local)
        } else {
            self.lower.contains(&name.local)
        }
    }
}

/// Outcome of evaluating a [`FastListPlan`] directly against `&DomTreeInner`.
pub(in crate::selector::match_index) enum FastEvalOutcome {
    Hit(u32),
    Miss,
    FallbackGeneral {
        needs_servo_bloom: bool,
        common_state_mask: u8,
    },
}

#[inline]
fn has_prev_sibling_element(inner: &DomTreeInner, id: NodeId) -> bool {
    let nodes = inner.nodes.as_slice();
    let mut cur = nodes
        .get(id.index())
        .and_then(Option::as_ref)
        .and_then(|n| n.prev_sibling);
    while let Some(sib) = cur {
        let Some(sn) = nodes.get(sib.index()).and_then(Option::as_ref) else {
            break;
        };
        if matches!(sn.data, NodeData::Element { .. }) {
            return true;
        }
        cur = sn.prev_sibling;
    }
    false
}

#[inline]
fn has_next_sibling_element(inner: &DomTreeInner, id: NodeId) -> bool {
    let nodes = inner.nodes.as_slice();
    let mut cur = nodes
        .get(id.index())
        .and_then(Option::as_ref)
        .and_then(|n| n.next_sibling);
    while let Some(sib) = cur {
        let Some(sn) = nodes.get(sib.index()).and_then(Option::as_ref) else {
            break;
        };
        if matches!(sn.data, NodeData::Element { .. }) {
            return true;
        }
        cur = sn.next_sibling;
    }
    false
}

#[inline]
fn nth_child_is_exact(inner: &DomTreeInner, id: NodeId, want_one_based: u16) -> bool {
    let target_prev = usize::from(want_one_based - 1);
    let nodes = inner.nodes.as_slice();
    let mut count = 0usize;
    let mut cur = nodes
        .get(id.index())
        .and_then(Option::as_ref)
        .and_then(|n| n.prev_sibling);
    while let Some(sib) = cur {
        let Some(sn) = nodes.get(sib.index()).and_then(Option::as_ref) else {
            break;
        };
        if matches!(sn.data, NodeData::Element { .. }) {
            count += 1;
            if count > target_prev {
                return false;
            }
        }
        cur = sn.prev_sibling;
    }
    count == target_prev
}

#[inline]
fn elem_is_empty_inner(inner: &DomTreeInner, node_id: NodeId) -> bool {
    let nodes = inner.nodes.as_slice();
    let Some(node) = nodes.get(node_id.index()).and_then(Option::as_ref) else {
        return true;
    };
    let mut child = node.first_child;
    while let Some(cid) = child {
        let Some(cn) = nodes.get(cid.index()).and_then(Option::as_ref) else {
            break;
        };
        match &cn.data {
            NodeData::Element { .. } => return false,
            NodeData::Text { contents } if !contents.is_empty() => return false,
            _ => {}
        }
        child = cn.next_sibling;
    }
    true
}

#[inline]
fn elem_is_checked_inner(
    inner: &DomTreeInner,
    node_id: NodeId,
    name: &QualName,
    attrs: &[Attribute],
) -> bool {
    if name.ns != ns!(html) {
        return false;
    }
    let is_opt = name.local == local_name!("option");
    let is_in = !is_opt && name.local == local_name!("input");
    if !is_opt && !is_in {
        return false;
    }
    let Some(node) = inner.nodes.get(node_id.index()).and_then(Option::as_ref) else {
        return false;
    };
    if is_in {
        let is_check_radio = attrs
            .iter()
            .find(|a| a.qualified_name_eq("type"))
            .is_some_and(|a| {
                a.value.eq_ignore_ascii_case("checkbox") || a.value.eq_ignore_ascii_case("radio")
            });
        if !is_check_radio {
            return false;
        }
    }
    if let Some(live) = node.live_checked() {
        return live;
    }
    let attr_want = if is_opt { "selected" } else { "checked" };
    attrs.iter().any(|a| a.qualified_name_eq(attr_want))
}

#[inline]
fn elem_is_form_control_inner(inner: &DomTreeInner, node_id: NodeId, name: &QualName) -> bool {
    matches!(
        name.local.as_str(),
        "input" | "button" | "select" | "textarea" | "optgroup" | "option" | "fieldset"
    ) || (!inner.form_associated_elements.is_empty()
        && inner.form_associated_elements.contains(&node_id))
}

fn is_disabled_by_fieldset_inner(inner: &DomTreeInner, id: NodeId) -> bool {
    let nodes = inner.nodes.as_slice();
    let node_at = |nid: NodeId| nodes.get(nid.index()).and_then(Option::as_ref);
    let mut child_on_path = id;
    let mut cur = node_at(id).and_then(|n| n.parent);
    let max_steps = nodes.len().saturating_add(16);
    let mut steps = 0usize;
    while let Some(pid) = cur {
        steps += 1;
        if steps > max_steps {
            break;
        }
        let Some(pnode) = node_at(pid) else {
            break;
        };
        if pnode
            .as_element()
            .is_some_and(|e| e.local.as_str() == "fieldset")
            && pnode.get_attribute("disabled").is_some()
        {
            let mut first_legend = None;
            let mut c = pnode.first_child;
            let mut sib_steps = 0usize;
            while let Some(cid) = c {
                sib_steps += 1;
                if sib_steps > max_steps {
                    break;
                }
                let Some(cn) = node_at(cid) else {
                    break;
                };
                if cn
                    .as_element()
                    .is_some_and(|e| e.local.as_str() == "legend")
                {
                    first_legend = Some(cid);
                    break;
                }
                c = cn.next_sibling;
            }
            if first_legend != Some(child_on_path) {
                return true;
            }
        }
        child_on_path = pid;
        cur = pnode.parent;
    }
    false
}

fn is_control_disabled_inner(inner: &DomTreeInner, id: NodeId) -> bool {
    let nodes = inner.nodes.as_slice();
    let node_at = |nid: NodeId| nodes.get(nid.index()).and_then(Option::as_ref);
    let Some(node) = node_at(id) else {
        return false;
    };
    if node.get_attribute("disabled").is_some() {
        return true;
    }
    let Some(el) = node.as_element() else {
        return false;
    };
    if el.local.as_str().eq_ignore_ascii_case("option") {
        let mut cur = node.parent;
        let mut saw_optgroup = false;
        while let Some(pid) = cur {
            let Some(pn) = node_at(pid) else {
                break;
            };
            if let Some(pel) = pn.as_element() {
                let loc = pel.local.as_str();
                if loc.eq_ignore_ascii_case("option")
                    || loc.eq_ignore_ascii_case("hr")
                    || loc.eq_ignore_ascii_case("datalist")
                    || loc.eq_ignore_ascii_case("select")
                {
                    return false;
                }
                if loc.eq_ignore_ascii_case("optgroup") {
                    if saw_optgroup {
                        return false;
                    }
                    saw_optgroup = true;
                    if pn.get_attribute("disabled").is_some() {
                        return true;
                    }
                }
            }
            cur = pn.parent;
        }
        return false;
    }
    let is_submittable_or_fs = matches!(
        el.local.as_str(),
        "input" | "button" | "select" | "textarea" | "fieldset"
    ) || (!inner.form_associated_elements.is_empty()
        && inner.form_associated_elements.contains(&id));
    is_submittable_or_fs && is_disabled_by_fieldset_inner(inner, id)
}

#[inline]
pub(in crate::selector::match_index) fn elem_is_disabled_inner(
    inner: &DomTreeInner,
    node_id: NodeId,
    name: &QualName,
) -> bool {
    if is_control_disabled_inner(inner, node_id) {
        return true;
    }
    if name.ns != ns!(html) {
        return false;
    }
    let is_opt = name.local.as_str().eq_ignore_ascii_case("option");
    let is_optg = !is_opt && name.local.as_str().eq_ignore_ascii_case("optgroup");
    if !is_opt && !is_optg {
        return false;
    }
    let nodes = inner.nodes.as_slice();
    let mut cur = nodes
        .get(node_id.index())
        .and_then(Option::as_ref)
        .and_then(|n| n.parent);
    let mut seen_optgroup = false;
    while let Some(aid) = cur {
        let Some(an) = nodes.get(aid.index()).and_then(Option::as_ref) else {
            break;
        };
        if let Some(ael) = an.as_element()
            && ael.ns == ns!(html)
        {
            let loc = ael.local.as_str();
            if is_opt
                && (loc.eq_ignore_ascii_case("option")
                    || loc.eq_ignore_ascii_case("hr")
                    || loc.eq_ignore_ascii_case("datalist"))
            {
                return false;
            }
            if is_opt && loc.eq_ignore_ascii_case("optgroup") {
                if seen_optgroup {
                    return false;
                }
                seen_optgroup = true;
                if an.get_attribute("disabled").is_some() {
                    return true;
                }
            }
            if loc.eq_ignore_ascii_case("select") {
                return is_control_disabled_inner(inner, aid);
            }
        }
        cur = an.parent;
    }
    false
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn matches_extra(
    extra: &FastCompoundExtra,
    inner: &DomTreeInner,
    node_id: NodeId,
    name: &QualName,
    attrs: &[Attribute],
    class_val: Option<&str>,
    is_html_in_html: bool,
    quirks: bool,
) -> bool {
    let sf = extra.state_flags;
    if sf != 0 {
        if (sf & (ST_CHECKED | ST_NOT_CHECKED)) != 0 {
            let checked = elem_is_checked_inner(inner, node_id, name, attrs);
            if ((sf & ST_CHECKED) != 0 && !checked) || ((sf & ST_NOT_CHECKED) != 0 && checked) {
                return false;
            }
        }
        if (sf & (ST_DISABLED | ST_NOT_DISABLED | ST_ENABLED | ST_NOT_ENABLED)) != 0 {
            let fc = elem_is_form_control_inner(inner, node_id, name);
            if !fc {
                if (sf & (ST_DISABLED | ST_ENABLED)) != 0 {
                    return false;
                }
            } else {
                let dis = elem_is_disabled_inner(inner, node_id, name);
                if ((sf & ST_DISABLED) != 0 && !dis)
                    || ((sf & ST_NOT_DISABLED) != 0 && dis)
                    || ((sf & ST_ENABLED) != 0 && dis)
                    || ((sf & ST_NOT_ENABLED) != 0 && !dis)
                {
                    return false;
                }
            }
        }
        if (sf & (ST_EMPTY | ST_NOT_EMPTY)) != 0 {
            let empty = elem_is_empty_inner(inner, node_id);
            if ((sf & ST_EMPTY) != 0 && !empty) || ((sf & ST_NOT_EMPTY) != 0 && empty) {
                return false;
            }
        }
    }
    if !extra.not_classes.is_empty()
        && let Some(cv) = class_val
    {
        for nc in extra.not_classes.iter() {
            if class_val_contains(cv, nc, quirks) {
                return false;
            }
        }
    }
    for na in extra.not_attrs.iter() {
        if matches_rule_attr(na, attrs, is_html_in_html) {
            return false;
        }
    }
    let cf = extra.child_flags;
    if cf != 0 {
        if (cf & CHILD_FIRST) != 0 && has_prev_sibling_element(inner, node_id) {
            return false;
        }
        if (cf & CHILD_NOT_FIRST) != 0 && !has_prev_sibling_element(inner, node_id) {
            return false;
        }
        if (cf & CHILD_LAST) != 0 && has_next_sibling_element(inner, node_id) {
            return false;
        }
        if (cf & CHILD_NOT_LAST) != 0 && !has_next_sibling_element(inner, node_id) {
            return false;
        }
        if (cf & CHILD_NOT_ONLY) != 0
            && !has_prev_sibling_element(inner, node_id)
            && !has_next_sibling_element(inner, node_id)
        {
            return false;
        }
    }
    extra.nth_child_exact == 0 || nth_child_is_exact(inner, node_id, extra.nth_child_exact)
}

impl FastListPlan {
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::selector::match_index) fn eval_fast(
        &self,
        inner: &DomTreeInner,
        desc_id: NodeId,
        name: &QualName,
        attrs: &[Attribute],
        class_val: Option<&str>,
        id_val: Option<&str>,
        is_html_in_html: bool,
        is_xml: bool,
        is_root: bool,
        quirks: bool,
        in_shadow_from_outer_doc: bool,
        recording: bool,
        elem_static_candidate: &mut bool,
        parent_elem: Option<NodeId>,
        fast_anc_bloom: &mut FastAncestorBloom,
        fast_anc_opt: &mut Option<AncBlooms>,
        common_mask: Bloom128,
        common_parent: Bloom128,
        common_gp: Bloom128,
    ) -> FastEvalOutcome {
        match self {
            Self::Never => FastEvalOutcome::Miss,
            Self::SingleSimple(comp, spec) => {
                if in_shadow_from_outer_doc {
                    return FastEvalOutcome::Miss;
                }
                if recording {
                    *elem_static_candidate = true;
                }
                if comp.matches(
                    inner,
                    desc_id,
                    name,
                    attrs,
                    class_val,
                    id_val,
                    is_html_in_html,
                    is_root,
                    quirks,
                ) {
                    FastEvalOutcome::Hit(*spec)
                } else {
                    FastEvalOutcome::Miss
                }
            }
            Self::TagSet(ts) => {
                if in_shadow_from_outer_doc {
                    return FastEvalOutcome::Miss;
                }
                if recording {
                    *elem_static_candidate = true;
                }
                if ts.matches(name, is_html_in_html) {
                    FastEvalOutcome::Hit(ts.specificity)
                } else {
                    FastEvalOutcome::Miss
                }
            }
            Self::MultiSimple(items) => {
                if in_shadow_from_outer_doc {
                    return FastEvalOutcome::Miss;
                }
                if recording {
                    *elem_static_candidate = true;
                }
                for (comp, spec) in items.iter() {
                    if comp.matches(
                        inner,
                        desc_id,
                        name,
                        attrs,
                        class_val,
                        id_val,
                        is_html_in_html,
                        is_root,
                        quirks,
                    ) {
                        return FastEvalOutcome::Hit(*spec);
                    }
                }
                FastEvalOutcome::Miss
            }
            Self::SingleChain(ch) => {
                if in_shadow_from_outer_doc {
                    return FastEvalOutcome::Miss;
                }
                let fa = match *fast_anc_opt {
                    Some(fa) => fa,
                    None => {
                        let fa = fast_anc_bloom.sync_to_parent_blooms(inner, parent_elem);
                        *fast_anc_opt = Some(fa);
                        fa
                    }
                };
                if !fa.matches(ch.cum_mask, ch.parent_mask, ch.gp_mask) {
                    return FastEvalOutcome::Miss;
                }
                if recording {
                    *elem_static_candidate = true;
                }
                if ch.matches_after_bloom(
                    inner,
                    fast_anc_bloom.stack_slice(),
                    desc_id,
                    name,
                    attrs,
                    class_val,
                    id_val,
                    is_html_in_html,
                    is_xml,
                    is_root,
                    quirks,
                ) {
                    FastEvalOutcome::Hit(ch.specificity)
                } else {
                    FastEvalOutcome::Miss
                }
            }
            Self::MultiChain(chs) => {
                if in_shadow_from_outer_doc {
                    return FastEvalOutcome::Miss;
                }
                let fa = match *fast_anc_opt {
                    Some(fa) => fa,
                    None => {
                        let fa = fast_anc_bloom.sync_to_parent_blooms(inner, parent_elem);
                        *fast_anc_opt = Some(fa);
                        fa
                    }
                };
                if !fa.matches(common_mask, common_parent, common_gp) {
                    return FastEvalOutcome::Miss;
                }
                let anc_stack = fast_anc_bloom.stack_slice();
                for ch in chs.iter() {
                    if !fa.matches(ch.cum_mask, ch.parent_mask, ch.gp_mask) {
                        continue;
                    }
                    if recording {
                        *elem_static_candidate = true;
                    }
                    if ch.matches_after_bloom(
                        inner,
                        anc_stack,
                        desc_id,
                        name,
                        attrs,
                        class_val,
                        id_val,
                        is_html_in_html,
                        is_xml,
                        is_root,
                        quirks,
                    ) {
                        return FastEvalOutcome::Hit(ch.specificity);
                    }
                }
                FastEvalOutcome::Miss
            }
            &Self::General {
                needs_servo_bloom,
                common_state_mask,
            } => FastEvalOutcome::FallbackGeneral {
                needs_servo_bloom,
                common_state_mask,
            },
        }
    }
}
