//! Direct `&DomTreeInner` structural-pseudo / simple-negation evaluation,
//! O(1) tag-set matching, and [`FastListPlan::eval_fast`] dispatch.
//!
//! Split from `fast_match.rs` to keep both files well under the 1,500-line
//! god-file cap.

use diting_html5ever::{LocalName, QualName, local_name, ns};
use rustc_hash::FxHashSet;

use super::super::invalidation::{AncBlooms, Bloom128, FastAncestorBloom};
use super::{FastListPlan, FastRuleAttr, class_val_contains, matches_rule_attr};
use crate::tree::{Attribute, DomTree, DomTreeInner, NodeData, NodeId};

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

pub(super) const INTER_FOCUS: u16 = 1 << 0;
pub(super) const INTER_NOT_FOCUS: u16 = 1 << 1;
pub(super) const INTER_FOCUS_VIS: u16 = 1 << 2;
pub(super) const INTER_NOT_FOCUS_VIS: u16 = 1 << 3;
pub(super) const INTER_FOCUS_WITHIN: u16 = 1 << 4;
pub(super) const INTER_NOT_FOCUS_WITHIN: u16 = 1 << 5;
pub(super) const INTER_HOVER: u16 = 1 << 6;
pub(super) const INTER_NOT_HOVER: u16 = 1 << 7;
pub(super) const INTER_ACTIVE: u16 = 1 << 8;
pub(super) const INTER_NOT_ACTIVE: u16 = 1 << 9;
pub(super) const INTER_READ_WRITE: u16 = 1 << 10;
pub(super) const INTER_READ_ONLY: u16 = 1 << 11;
/// Mask of 1-cycle live-state checks (evaluated BEFORE tag/id/classes/attrs).
pub(super) const INTER_LIVE_MASK: u16 = INTER_FOCUS
    | INTER_NOT_FOCUS
    | INTER_FOCUS_VIS
    | INTER_NOT_FOCUS_VIS
    | INTER_FOCUS_WITHIN
    | INTER_NOT_FOCUS_WITHIN
    | INTER_HOVER
    | INTER_NOT_HOVER
    | INTER_ACTIVE
    | INTER_NOT_ACTIVE;

#[inline(always)]
fn live_node_bloom_bit(id: NodeId) -> u64 {
    let h = id.raw().wrapping_mul(0x9e37_79b1);
    (1u64 << (h & 63)) | (1u64 << ((h >> 10) & 63))
}

fn collect_live_chain(tree: &DomTree, start: NodeId, chain: &mut Vec<NodeId>, bloom: &mut u64) {
    let mut cur = Some(start);
    let mut steps = 0usize;
    while let Some(id) = cur {
        steps += 1;
        if steps > 4096 {
            break;
        }
        chain.push(id);
        *bloom |= live_node_bloom_bit(id);
        if tree.is_modal_dialog(id) || tree.is_popover_open(id) {
            break;
        }
        cur = tree
            .with_node(id, |n| n.parent)
            .flatten()
            .or_else(|| tree.shadow_host(id));
    }
}

/// Pass-scoped snapshot of live interaction chains (`:focus`, `:focus-visible`,
/// `:focus-within`, `:hover`, `:active`) populated ONCE per probe pass before
/// `borrow_inner()`, enabling zero-`RefCell` 2-cycle evaluation inside
/// [`FastListPlan::eval_fast`].
#[derive(Default)]
pub(in crate::selector::match_index) struct ProbeLiveState {
    focused: Option<NodeId>,
    focus_visible: Option<NodeId>,
    focus_within_bloom: u64,
    focus_within_chain: Vec<NodeId>,
    hover_bloom: u64,
    hover_chain: Vec<NodeId>,
    active_bloom: u64,
    active_chain: Vec<NodeId>,
}

impl ProbeLiveState {
    pub(in crate::selector::match_index) fn clear(&mut self) {
        self.focused = None;
        self.focus_visible = None;
        self.focus_within_bloom = 0;
        self.focus_within_chain.clear();
        self.hover_bloom = 0;
        self.hover_chain.clear();
        self.active_bloom = 0;
        self.active_chain.clear();
    }

    pub(in crate::selector::match_index) fn populate(&mut self, tree: &DomTree) {
        self.clear();
        let (focused, hovered, active, active_control) = {
            let inner = tree.borrow_inner();
            (
                inner.focused_node,
                inner.hovered_node,
                inner.active_node,
                inner.active_control,
            )
        };
        if focused.is_none() && hovered.is_none() && active.is_none() && active_control.is_none() {
            return;
        }
        if let Some(f) = focused {
            self.focused = Some(f);
            if tree.is_focus_visible(f) {
                self.focus_visible = Some(f);
            }
            collect_live_chain(
                tree,
                f,
                &mut self.focus_within_chain,
                &mut self.focus_within_bloom,
            );
        }
        if let Some(h) = hovered {
            collect_live_chain(tree, h, &mut self.hover_chain, &mut self.hover_bloom);
        }
        if active.is_some() || active_control.is_some() {
            if tree.active_self_only() {
                if let Some(a) = active {
                    self.active_chain.push(a);
                    self.active_bloom |= live_node_bloom_bit(a);
                }
            } else {
                if let Some(a) = active {
                    collect_live_chain(tree, a, &mut self.active_chain, &mut self.active_bloom);
                }
                if let Some(ac) = active_control
                    && !self.active_chain.contains(&ac)
                {
                    self.active_chain.push(ac);
                    self.active_bloom |= live_node_bloom_bit(ac);
                }
            }
        }
    }

    #[inline(always)]
    fn chain_has(bloom: u64, chain: &[NodeId], id: NodeId) -> bool {
        let bit = live_node_bloom_bit(id);
        (bloom & bit) == bit && chain.contains(&id)
    }

    #[inline(always)]
    pub(super) fn matches_live_flags(&self, flags: u16, id: NodeId) -> bool {
        if (flags & (INTER_FOCUS | INTER_NOT_FOCUS)) != 0 {
            let f = self.focused == Some(id);
            if ((flags & INTER_FOCUS) != 0 && !f) || ((flags & INTER_NOT_FOCUS) != 0 && f) {
                return false;
            }
        }
        if (flags & (INTER_FOCUS_VIS | INTER_NOT_FOCUS_VIS)) != 0 {
            let fv = self.focus_visible == Some(id);
            if ((flags & INTER_FOCUS_VIS) != 0 && !fv) || ((flags & INTER_NOT_FOCUS_VIS) != 0 && fv)
            {
                return false;
            }
        }
        if (flags & (INTER_HOVER | INTER_NOT_HOVER)) != 0 {
            let h = Self::chain_has(self.hover_bloom, &self.hover_chain, id);
            if ((flags & INTER_HOVER) != 0 && !h) || ((flags & INTER_NOT_HOVER) != 0 && h) {
                return false;
            }
        }
        if (flags & (INTER_ACTIVE | INTER_NOT_ACTIVE)) != 0 {
            let a = Self::chain_has(self.active_bloom, &self.active_chain, id);
            if ((flags & INTER_ACTIVE) != 0 && !a) || ((flags & INTER_NOT_ACTIVE) != 0 && a) {
                return false;
            }
        }
        if (flags & (INTER_FOCUS_WITHIN | INTER_NOT_FOCUS_WITHIN)) != 0 {
            let fw = Self::chain_has(self.focus_within_bloom, &self.focus_within_chain, id);
            if ((flags & INTER_FOCUS_WITHIN) != 0 && !fw)
                || ((flags & INTER_NOT_FOCUS_WITHIN) != 0 && fw)
            {
                return false;
            }
        }
        true
    }
}

const LANG_CACHE_SIZE: usize = 64;
const LANG_CACHE_MASK: usize = LANG_CACHE_SIZE - 1;
const LANG_SRC_NONE: u32 = u32::MAX;
const LANG_SRC_META: u32 = u32::MAX - 1;

#[derive(Clone, Copy, Default)]
struct LangCacheSlot {
    epoch: u32,
    node_slot: u32,
    src_slot: u32,
}

/// Pass-scoped direct-mapped cache for HTML §3.2.6.2 inherited language
/// resolution + lazy `<meta http-equiv="Content-Language">` lookup, avoiding
/// repeated ancestor walks and `String` allocations on `:lang(...)` rules.
pub(in crate::selector::match_index) struct ProbeLangCache {
    epoch: u32,
    slots: [LangCacheSlot; LANG_CACHE_SIZE],
    meta_lang: Option<Option<Box<str>>>,
}

impl Default for ProbeLangCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ProbeLangCache {
    pub(in crate::selector::match_index) fn new() -> Self {
        Self {
            epoch: 0,
            slots: [LangCacheSlot::default(); LANG_CACHE_SIZE],
            meta_lang: None,
        }
    }

    #[inline]
    pub(in crate::selector::match_index) fn begin_pass(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            for s in &mut self.slots {
                s.epoch = 0;
            }
            self.epoch = 1;
        }
        self.meta_lang = None;
    }

    #[inline]
    pub(in crate::selector::match_index) fn clear_on_drop(&mut self) {
        self.meta_lang = None;
    }

    fn get_or_compute_meta_lang(&mut self, inner: &DomTreeInner) -> Option<&str> {
        if self.meta_lang.is_none() {
            self.meta_lang = Some(compute_meta_content_language_inner(inner));
        }
        self.meta_lang.as_ref().and_then(|o| o.as_deref())
    }

    fn resolve_inherited_src(&mut self, inner: &DomTreeInner, start: NodeId) -> u32 {
        let ep = self.epoch;
        let idx = start.index() as u32;
        let slot_i = (idx as usize) & LANG_CACHE_MASK;
        let entry = self.slots[slot_i];
        if entry.epoch == ep && entry.node_slot == idx {
            return entry.src_slot;
        }
        let doc = inner.document;
        let nodes = inner.nodes.as_slice();
        let has_shadows = !inner.shadow_roots.is_empty();
        let mut trail = [0u32; 32];
        let mut trail_len = 0usize;
        let mut cur = Some(start);
        let mut hops = 0usize;
        let mut resolved = LANG_SRC_NONE;
        while let Some(id) = cur {
            if hops > 4096 {
                break;
            }
            hops += 1;
            if id == doc {
                resolved = LANG_SRC_META;
                break;
            }
            let cidx = id.index() as u32;
            let cslot = self.slots[(cidx as usize) & LANG_CACHE_MASK];
            if cslot.epoch == ep && cslot.node_slot == cidx {
                resolved = cslot.src_slot;
                break;
            }
            let Some(n) = nodes.get(cidx as usize).and_then(Option::as_ref) else {
                break;
            };
            if let NodeData::Element { name, attrs, .. } = &n.data
                && let Some(val) = own_lang_attr_inner(name, attrs)
            {
                resolved = if val.is_empty() { LANG_SRC_NONE } else { cidx };
                if trail_len < trail.len() {
                    trail[trail_len] = cidx;
                    trail_len += 1;
                }
                break;
            }
            if trail_len < trail.len() {
                trail[trail_len] = cidx;
                trail_len += 1;
            }
            cur = n.parent.or_else(|| {
                has_shadows
                    .then(|| inner.shadow_roots.get(&id).map(|sr| sr.host))
                    .flatten()
            });
        }
        for &tidx in &trail[..trail_len] {
            self.slots[(tidx as usize) & LANG_CACHE_MASK] = LangCacheSlot {
                epoch: ep,
                node_slot: tidx,
                src_slot: resolved,
            };
        }
        resolved
    }

    #[inline]
    fn matches_lang_groups(
        &mut self,
        inner: &DomTreeInner,
        node_id: NodeId,
        name: &QualName,
        attrs: &[Attribute],
        groups: &[Box<[Box<str>]>],
    ) -> bool {
        if let Some(own) = own_lang_attr_inner(name, attrs) {
            if own.is_empty() {
                return false;
            }
            return groups
                .iter()
                .all(|g| g.iter().any(|r| rfc4647_extended_match_fast(own, r)));
        }
        let parent_next = inner
            .nodes
            .get(node_id.index())
            .and_then(Option::as_ref)
            .and_then(|n| n.parent)
            .or_else(|| {
                (!inner.shadow_roots.is_empty())
                    .then(|| inner.shadow_roots.get(&node_id).map(|sr| sr.host))
                    .flatten()
            });
        let Some(p) = parent_next else {
            return false;
        };
        let src = self.resolve_inherited_src(inner, p);
        if src == LANG_SRC_NONE {
            return false;
        }
        if src == LANG_SRC_META {
            let Some(ml) = self.get_or_compute_meta_lang(inner) else {
                return false;
            };
            return groups
                .iter()
                .all(|g| g.iter().any(|r| rfc4647_extended_match_fast(ml, r)));
        }
        let Some(src_node) = inner.nodes.get(src as usize).and_then(Option::as_ref) else {
            return false;
        };
        let NodeData::Element {
            name: s_name,
            attrs: s_attrs,
            ..
        } = &src_node.data
        else {
            return false;
        };
        let Some(lang) = own_lang_attr_inner(s_name, s_attrs) else {
            return false;
        };
        if lang.is_empty() {
            return false;
        }
        groups
            .iter()
            .all(|g| g.iter().any(|r| rfc4647_extended_match_fast(lang, r)))
    }
}

#[inline]
fn own_lang_attr_inner<'a>(name: &QualName, attrs: &'a [Attribute]) -> Option<&'a str> {
    let mut html_lang: Option<&'a str> = None;
    let is_html = name.ns == ns!(html);
    for a in attrs {
        if a.name.local == local_name!("lang") {
            if a.name.ns == ns!(xml) {
                return Some(a.value.as_str());
            }
            if is_html && html_lang.is_none() && a.name.ns.is_empty() {
                html_lang = Some(a.value.as_str());
            }
        }
    }
    html_lang
}

#[cold]
#[inline(never)]
fn compute_meta_content_language_inner(inner: &DomTreeInner) -> Option<Box<str>> {
    let doc = inner.document;
    let nodes = inner.nodes.as_slice();
    let max_steps = nodes.len().saturating_add(16);
    let mut stack: Vec<NodeId> = Vec::with_capacity(32);
    let push_children = |pid: NodeId, st: &mut Vec<NodeId>| {
        let mut c = nodes
            .get(pid.index())
            .and_then(Option::as_ref)
            .and_then(|n| n.last_child);
        let mut k = 0usize;
        while let Some(cid) = c {
            k += 1;
            if k > max_steps {
                break;
            }
            st.push(cid);
            c = nodes
                .get(cid.index())
                .and_then(Option::as_ref)
                .and_then(|n| n.prev_sibling);
        }
    };
    push_children(doc, &mut stack);
    let mut steps = 0usize;
    while let Some(nid) = stack.pop() {
        steps += 1;
        if steps > max_steps {
            break;
        }
        let Some(n) = nodes.get(nid.index()).and_then(Option::as_ref) else {
            continue;
        };
        if let NodeData::Element { name, attrs, .. } = &n.data
            && name.ns == ns!(html)
            && name.local == local_name!("meta")
        {
            let is_cl = attrs.iter().any(|a| {
                a.name.ns.is_empty()
                    && a.name.local == local_name!("http-equiv")
                    && a.value.eq_ignore_ascii_case("content-language")
            });
            if is_cl
                && let Some(content) = attrs
                    .iter()
                    .find(|a| a.name.ns.is_empty() && a.name.local == local_name!("content"))
                    .map(|a| a.value.as_str())
                && !content.contains(',')
            {
                let trimmed = content.trim_start_matches(['\t', '\n', '\x0C', '\r', ' ']);
                let end = trimmed
                    .find(['\t', '\n', '\x0C', '\r', ' '])
                    .unwrap_or(trimmed.len());
                if end > 0 {
                    return Some(trimmed[..end].into());
                }
            }
        }
        if n.last_child.is_some() {
            push_children(nid, &mut stack);
        }
    }
    None
}

/// Zero-allocation RFC 4647 §3.3.2 extended language range matching, matching
/// `selector_lang::rfc4647_extended_match` bit-for-bit.
#[inline]
pub(super) fn rfc4647_extended_match_fast(elem_lang: &str, range: &str) -> bool {
    if elem_lang.is_empty() || range.is_empty() {
        return false;
    }
    if !range.as_bytes().contains(&b'-') && range != "*" {
        let first_l = match elem_lang.as_bytes().iter().position(|&b| b == b'-') {
            Some(pos) => &elem_lang[..pos],
            None => elem_lang,
        };
        if first_l.is_empty() || first_l.len() > 8 || !first_l.eq_ignore_ascii_case(range) {
            return false;
        }
        return elem_lang.split('-').all(|s| !s.is_empty() && s.len() <= 8);
    }
    if range.split('-').any(str::is_empty)
        || elem_lang.split('-').any(|s| s.is_empty() || s.len() > 8)
    {
        return false;
    }
    let mut r_it = range.split('-');
    let mut l_it = elem_lang.split('-');
    let Some(r0) = r_it.next() else {
        return false;
    };
    let Some(l0) = l_it.next() else {
        return false;
    };
    if r0 != "*" && !r0.eq_ignore_ascii_case(l0) {
        return false;
    }
    let mut cur_l = l_it.next();
    for r_sub in r_it {
        if r_sub == "*" {
            continue;
        }
        loop {
            let Some(l_sub) = cur_l else {
                return false;
            };
            if r_sub.eq_ignore_ascii_case(l_sub) {
                cur_l = l_it.next();
                break;
            }
            if l_sub.len() == 1 {
                return false;
            }
            cur_l = l_it.next();
        }
    }
    true
}

#[inline]
fn elem_is_read_write_inner(
    inner: &DomTreeInner,
    node_id: NodeId,
    name: &QualName,
    attrs: &[Attribute],
) -> bool {
    let loc = name.local.as_str();
    let editable_control = if loc.eq_ignore_ascii_case("textarea") {
        true
    } else if loc.eq_ignore_ascii_case("input") {
        let t = attrs
            .iter()
            .find(|a| a.qualified_name_eq("type"))
            .map_or("text", |a| a.value.as_str());
        !(t.eq_ignore_ascii_case("button")
            || t.eq_ignore_ascii_case("submit")
            || t.eq_ignore_ascii_case("reset")
            || t.eq_ignore_ascii_case("image")
            || t.eq_ignore_ascii_case("checkbox")
            || t.eq_ignore_ascii_case("radio")
            || t.eq_ignore_ascii_case("file")
            || t.eq_ignore_ascii_case("hidden")
            || t.eq_ignore_ascii_case("range")
            || t.eq_ignore_ascii_case("color"))
    } else {
        false
    };
    if editable_control
        && !attrs.iter().any(|a| a.qualified_name_eq("readonly"))
        && !is_control_disabled_inner(inner, node_id)
    {
        return true;
    }
    let nodes = inner.nodes.as_slice();
    let mut cur = Some(node_id);
    let max_steps = nodes.len().saturating_add(16);
    let mut steps = 0usize;
    while let Some(id) = cur {
        steps += 1;
        if steps > max_steps {
            break;
        }
        let Some(n) = nodes.get(id.index()).and_then(Option::as_ref) else {
            break;
        };
        if let Some(v) = n.get_attribute("contenteditable") {
            let trimmed = v.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("plaintext-only")
            {
                return true;
            }
            if trimmed.eq_ignore_ascii_case("false") {
                return false;
            }
        }
        cur = n.parent;
    }
    false
}

/// Optional tree-structural, form-state, live-interaction, `:lang()`, and
/// simple-negation predicates on a [`super::FastCompoundRule::Multi`] evaluated
/// directly against `&DomTreeInner` without `RefCell` borrows or Servo.
pub(in crate::selector::match_index) struct FastCompoundExtra {
    pub(super) child_flags: u8,
    pub(super) state_flags: u8,
    pub(super) interact_flags: u16,
    /// Exact 1-based `:nth-child(b)` (`a == 0, b >= 2`), or `0` if absent.
    pub(super) nth_child_exact: u16,
    pub(super) not_classes: Box<[Box<str>]>,
    pub(super) not_attrs: Box<[FastRuleAttr]>,
    pub(super) lang_groups: Box<[Box<[Box<str>]>]>,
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
    lang_cache: &mut ProbeLangCache,
) -> bool {
    if (extra.interact_flags & (INTER_READ_WRITE | INTER_READ_ONLY)) != 0 {
        let rw = elem_is_read_write_inner(inner, node_id, name, attrs);
        if ((extra.interact_flags & INTER_READ_WRITE) != 0 && !rw)
            || ((extra.interact_flags & INTER_READ_ONLY) != 0 && rw)
        {
            return false;
        }
    }
    if !extra.lang_groups.is_empty()
        && !lang_cache.matches_lang_groups(inner, node_id, name, attrs, &extra.lang_groups)
    {
        return false;
    }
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
        elem_state: u8,
        common_state_mask: u8,
        live_state: &ProbeLiveState,
        lang_cache: &mut ProbeLangCache,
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
                if (common_state_mask & !elem_state) != 0 {
                    return FastEvalOutcome::Miss;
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
                    live_state,
                    lang_cache,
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
                if (common_state_mask & !elem_state) != 0 {
                    return FastEvalOutcome::Miss;
                }
                for (comp, spec, req_st) in items.iter() {
                    if (req_st & !elem_state) != 0 {
                        continue;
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
                        live_state,
                        lang_cache,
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
                if !recording && (common_state_mask & !elem_state) != 0 {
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
                    if (ch.req_state_mask & !elem_state) != 0 {
                        return FastEvalOutcome::Miss;
                    }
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
                    live_state,
                    lang_cache,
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
                if !recording && (common_state_mask & !elem_state) != 0 {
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
                    if (ch.req_state_mask & !elem_state) != 0 {
                        continue;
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
                        live_state,
                        lang_cache,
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
