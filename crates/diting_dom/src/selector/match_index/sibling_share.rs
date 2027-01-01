//! Pre-matching sibling & cousin selector-result sharing (Stylo / WebKit style)
//! for [`super`] (`probe.rs`).
//!
//! During a `probe_elements_into_view_recording` pass, elements sharing an
//! equivalent ancestor chain (direct siblings under the same `raw_parent`, or
//! cousins whose parents received the same structural `equiv_id`), identical
//! `(tag, ns, is_root, in_shadow_from_outer_doc, attrs)` (ignoring `style` when
//! no rule in the stylesheet reads `[style]`), and matching positional/empty
//! flags (only checked when an element's candidate rules contain `:first-child`,
//! `:last-child`, `:only-child`, or `:empty`) bypass `probe_element_with_attrs`,
//! `FastAncestorBloom`, `FastListPlan`, and Servo selector matching completely,
//! emitting the exemplar's matched `(rule_idx, specificity)` slices directly.
//!
//! Soundness invariant: an exemplar `A` is cached ONLY AFTER `A` produces its
//! exact `candidates` list and we OR `rule_hazards[ri]` across `A.candidates`.
//! Because any matching `B` produces the exact same `candidates` list, only
//! hazards present inside `A.candidates` can distinguish `B` from `A`.

use std::hash::Hasher as _;

use diting_html5ever::{LocalName, Namespace, QualName, local_name};
use diting_selectors::parser::{AnPlusB, Combinator, Component, NthType, Selector, SelectorList};
use precomputed_hash::PrecomputedHash;
use rustc_hash::FxHasher;

use super::super::super::rule_compile::CompiledRule;
use super::super::super::{DitingSelector, PseudoClass};
use super::super::fast_match::elem_is_disabled_inner;
use super::probe_scratch::{record_dense_hit_known_touched, record_dense_pseudo_hit_known_touched};
use crate::tree::{Attribute, DomTreeInner, Node, NodeData, NodeId};

#[inline(always)]
pub(super) fn is_enabled() -> bool {
    #[cfg(test)]
    {
        !tests::TEST_DISABLED.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        true
    }
}

pub(super) const HAZ_FIRST_CHILD: u8 = 1 << 0;
pub(super) const HAZ_LAST_CHILD: u8 = 1 << 1;
pub(super) const HAZ_EMPTY: u8 = 1 << 2;
pub(super) const HAZ_POS_SIBLING: u8 = 1 << 3;
pub(super) const HAZ_NEXT_SIBLING: u8 = 1 << 4;
pub(super) const HAZ_DYNAMIC_NODE: u8 = 1 << 5;
pub(super) const HAZ_ANC_NON_EQUIV: u8 = 1 << 6;
pub(super) const HAZ_DISABLED: u8 = 1 << 7;

const FLAG_FIRST_ELEM: u8 = 1 << 0;
const FLAG_LAST_ELEM: u8 = 1 << 1;
const FLAG_IS_EMPTY: u8 = 1 << 2;
const FLAG_IS_DISABLED: u8 = 1 << 3;
const FLAG_SAMPLE_HAS_STYLE: u8 = 1 << 4;
const FLAG_STRUCT_ONLY: u8 = 1 << 5;

const PREV_NONE: u32 = u32::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MatchPos {
    Subject,
    PrevSib,
    Ancestor,
}

const COUSIN_SCOPE_TAG: u64 = 1u64 << 63;
const TABLE_SIZE: usize = 2048;
const TABLE_MASK: usize = TABLE_SIZE - 1;
const EQUIV_TABLE_SIZE: usize = 4096;
const EQUIV_TABLE_MASK: usize = EQUIV_TABLE_SIZE - 1;
const PROBE_WINDOW: usize = 6;
const MAX_SHAREABLE_ATTRS: usize = 16;

#[derive(Clone, Copy, Default)]
struct EquivSlot {
    epoch: u32,
    node_idx: u32,
    equiv_id: u32,
}

/// Precompute per-rule sibling-sharing hazard bits and whether ANY rule in the
/// stylesheet inspects the `style` attribute.
pub(super) fn analyze_rule_hazards(rules: &[CompiledRule]) -> (Box<[u8]>, bool) {
    let mut hazards = Vec::with_capacity(rules.len());
    let mut reads_style = false;
    for r in rules {
        let mut h = 0u8;
        r.for_each_selector_list(|list| {
            inspect_selector_list(list, MatchPos::Subject, true, &mut h, &mut reads_style);
        });
        hazards.push(h);
    }
    (hazards.into_boxed_slice(), reads_style)
}

fn inspect_selector_list(
    list: &SelectorList<DitingSelector>,
    pos: MatchPos,
    allow_next_sib: bool,
    haz: &mut u8,
    reads_style: &mut bool,
) {
    for sel in list.slice() {
        inspect_selector(sel, pos, allow_next_sib, haz, reads_style);
    }
}

fn inspect_selector(
    sel: &Selector<DitingSelector>,
    initial_pos: MatchPos,
    allow_next_sib: bool,
    haz: &mut u8,
    reads_style: &mut bool,
) {
    let mut pos = initial_pos;
    for comp in sel.iter_raw_match_order() {
        match comp {
            Component::Combinator(comb) => match comb {
                Combinator::NextSibling => match pos {
                    MatchPos::Subject if allow_next_sib => {
                        *haz |= HAZ_NEXT_SIBLING;
                        pos = MatchPos::PrevSib;
                    }
                    MatchPos::Subject | MatchPos::PrevSib => {
                        *haz |= HAZ_POS_SIBLING;
                        pos = MatchPos::Ancestor;
                    }
                    MatchPos::Ancestor => {
                        *haz |= HAZ_ANC_NON_EQUIV;
                    }
                },
                Combinator::LaterSibling => match pos {
                    MatchPos::Subject | MatchPos::PrevSib => {
                        *haz |= HAZ_POS_SIBLING;
                        pos = MatchPos::Ancestor;
                    }
                    MatchPos::Ancestor => {
                        *haz |= HAZ_ANC_NON_EQUIV;
                    }
                },
                Combinator::SlotAssignment | Combinator::Part => {
                    *haz |= HAZ_DYNAMIC_NODE | HAZ_ANC_NON_EQUIV;
                    pos = MatchPos::Ancestor;
                }
                Combinator::Child | Combinator::Descendant | Combinator::PseudoElement => {
                    pos = MatchPos::Ancestor;
                }
            },
            other => inspect_component(other, pos, haz, reads_style),
        }
    }
}

fn inspect_component(
    comp: &Component<DitingSelector>,
    pos: MatchPos,
    haz: &mut u8,
    reads_style: &mut bool,
) {
    match comp {
        Component::LocalName(_)
        | Component::ExplicitUniversalType
        | Component::ExplicitAnyNamespace
        | Component::ExplicitNoNamespace
        | Component::DefaultNamespace(_)
        | Component::Namespace(..)
        | Component::ID(_)
        | Component::Class(_)
        | Component::Root
        | Component::PseudoElement(_)
        | Component::RelativeSelectorAnchor => {}
        Component::AttributeInNoNamespaceExists {
            local_name_lower, ..
        } => {
            if local_name_lower.0.as_str().eq_ignore_ascii_case("style") {
                *reads_style = true;
            }
        }
        Component::AttributeInNoNamespace { local_name, .. } => {
            if local_name.0.as_str().eq_ignore_ascii_case("style") {
                *reads_style = true;
            }
        }
        Component::AttributeOther(a) => {
            if a.local_name.0.as_str().eq_ignore_ascii_case("style")
                || a.local_name_lower.0.as_str().eq_ignore_ascii_case("style")
            {
                *reads_style = true;
            }
        }
        Component::Empty => {
            *haz |= match pos {
                MatchPos::Subject => HAZ_EMPTY,
                MatchPos::PrevSib => HAZ_POS_SIBLING,
                MatchPos::Ancestor => HAZ_ANC_NON_EQUIV,
            };
        }
        Component::Nth(nth_data) => match pos {
            MatchPos::Subject => {
                if !nth_data.ty.is_of_type() {
                    match (nth_data.ty, nth_data.an_plus_b) {
                        (NthType::Child, AnPlusB(0, 1)) => *haz |= HAZ_FIRST_CHILD,
                        (NthType::LastChild, AnPlusB(0, 1)) => *haz |= HAZ_LAST_CHILD,
                        (NthType::OnlyChild, _) => *haz |= HAZ_FIRST_CHILD | HAZ_LAST_CHILD,
                        _ => *haz |= HAZ_POS_SIBLING,
                    }
                } else {
                    *haz |= HAZ_POS_SIBLING;
                }
            }
            MatchPos::PrevSib => *haz |= HAZ_POS_SIBLING,
            MatchPos::Ancestor => *haz |= HAZ_ANC_NON_EQUIV,
        },
        Component::NthOf(nth) => {
            *haz |= match pos {
                MatchPos::Subject | MatchPos::PrevSib => HAZ_POS_SIBLING,
                MatchPos::Ancestor => HAZ_ANC_NON_EQUIV,
            };
            for sel in nth.selectors() {
                inspect_selector(sel, MatchPos::Ancestor, false, haz, reads_style);
            }
        }
        Component::Negation(list) | Component::Is(list) | Component::Where(list) => {
            inspect_selector_list(list, pos, false, haz, reads_style);
        }
        Component::Has(rel) => {
            *haz |= match pos {
                MatchPos::Subject | MatchPos::PrevSib => HAZ_DYNAMIC_NODE,
                MatchPos::Ancestor => HAZ_ANC_NON_EQUIV,
            };
            for r in rel.iter() {
                inspect_selector(&r.selector, MatchPos::Ancestor, false, haz, reads_style);
            }
        }
        Component::NonTSPseudoClass(pc) => match pc {
            // Sound across Subject, PrevSib, and Ancestor:
            // - Root/Link/Visited/Lang/Required/Optional depend purely on (tag, ns, attrs, ancestors).
            // - Checked depends purely on (tag, ns, attrs, live_checked), all encoded in ShareSlot.
            // - Hover/Active/Focus*/Target are strictly `false` on every eligible element, its
            //   eligible PrevSib (`prev_equiv_id != 0`), and every eligible ancestor below LCA
            //   because `interaction_chain` rejects all live targets and their flat-tree ancestors.
            PseudoClass::Root
            | PseudoClass::Link
            | PseudoClass::Visited
            | PseudoClass::Lang(_)
            | PseudoClass::Checked
            | PseudoClass::Required
            | PseudoClass::Optional
            | PseudoClass::Hover
            | PseudoClass::Active
            | PseudoClass::Focus
            | PseudoClass::FocusVisible
            | PseudoClass::FocusWithin
            | PseudoClass::Target => {}
            PseudoClass::Disabled | PseudoClass::Enabled => {
                *haz |= match pos {
                    MatchPos::Subject => HAZ_DISABLED,
                    MatchPos::PrevSib => HAZ_POS_SIBLING,
                    MatchPos::Ancestor => HAZ_ANC_NON_EQUIV,
                };
            }
            PseudoClass::HostContext(list) => {
                *haz |= HAZ_DYNAMIC_NODE | HAZ_ANC_NON_EQUIV;
                inspect_selector_list(list, MatchPos::Ancestor, false, haz, reads_style);
            }
            PseudoClass::HostHas(_) => {
                *haz |= HAZ_DYNAMIC_NODE | HAZ_ANC_NON_EQUIV;
                *reads_style = true;
            }
            _ => {
                *haz |= match pos {
                    MatchPos::Subject | MatchPos::PrevSib => HAZ_DYNAMIC_NODE,
                    MatchPos::Ancestor => HAZ_ANC_NON_EQUIV,
                };
            }
        },
        Component::Part(_) => {
            *haz |= HAZ_ANC_NON_EQUIV;
        }
        Component::Host(opt_sel) => {
            *haz |= HAZ_DYNAMIC_NODE | HAZ_ANC_NON_EQUIV;
            if let Some(sel) = opt_sel {
                inspect_selector(sel, MatchPos::Ancestor, false, haz, reads_style);
            }
        }
        Component::Slotted(sel) => {
            *haz |= HAZ_DYNAMIC_NODE | HAZ_ANC_NON_EQUIV;
            inspect_selector(sel, MatchPos::Ancestor, false, haz, reads_style);
        }
        Component::Combinator(_)
        | Component::Scope
        | Component::ImplicitScope
        | Component::ParentSelector
        | Component::Invalid(_) => {
            *haz |= HAZ_DYNAMIC_NODE | HAZ_ANC_NON_EQUIV;
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ShareSlot {
    epoch: u32,
    hash: u64,
    scope_key: u64,
    sample_idx: u32,
    base_flags: u8,
    flags: u8,
    check_mask: u8,
    has_next_sib_check: bool,
    prev_equiv_id: u32,
    own_equiv_id: u32,
    plain_start: u32,
    plain_len: u16,
    before_start: u32,
    before_len: u16,
    after_start: u32,
    after_len: u16,
}

/// Thread-local reusable pre-matching sibling & cousin sharing table with O(1)
/// epoch reset per `probe_elements_into_view_recording` invocation.
pub(super) struct SiblingShareCache {
    table: Box<[ShareSlot; TABLE_SIZE]>,
    epoch: u32,
    next_equiv_id: u32,
    /// True once any exemplar in this pass fell back to `sib_scope` while a
    /// `cousin_scope` was available (`HAZ_ANC_NON_EQUIV != 0`), allowing
    /// `lookup_slot` to skip the redundant second probe on misses otherwise.
    has_sib_fallback: bool,
    /// Flat-tree ancestors of active live interaction targets (`focused`,
    /// `hovered`, `active`, `active_control`, `:target`). Any node in this set
    /// is excluded from sharing (never cached and never receives an `equiv_id`),
    /// proving all eligible elements & cousins share identical interaction state.
    interaction_chain: Vec<NodeId>,
    /// Fixed-size L1-resident direct-mapped `(epoch, node_idx, equiv_id)` table
    /// assigned during the current probe pass (zero per-pass allocation/resize
    /// even when `DomTree::nodes.len()` grows large across long-lived sessions).
    node_equiv: Box<[EquivSlot; EQUIV_TABLE_SIZE]>,
    pub(super) plain_arena: Vec<(u32, u32)>,
    pub(super) before_arena: Vec<(u32, u32)>,
    pub(super) after_arena: Vec<(u32, u32)>,
    /// Temp buffers for recording an exemplar's hits during candidate evaluation.
    pub(super) cur_plain: Vec<(u32, u32)>,
    pub(super) cur_before: Vec<(u32, u32)>,
    pub(super) cur_after: Vec<(u32, u32)>,
}

impl SiblingShareCache {
    pub(super) fn new() -> Self {
        Self {
            table: Box::new([ShareSlot::default(); TABLE_SIZE]),
            epoch: 0,
            next_equiv_id: 1,
            has_sib_fallback: false,
            interaction_chain: Vec::with_capacity(16),
            node_equiv: Box::new([EquivSlot::default(); EQUIV_TABLE_SIZE]),
            plain_arena: Vec::with_capacity(256),
            before_arena: Vec::with_capacity(64),
            after_arena: Vec::with_capacity(64),
            cur_plain: Vec::with_capacity(16),
            cur_before: Vec::with_capacity(4),
            cur_after: Vec::with_capacity(4),
        }
    }

    /// O(1) epoch reset at the start of one `probe_elements_into_view_recording` call,
    /// snapshotting the flat-tree ancestor chain of active interaction/`:target` nodes.
    #[inline]
    pub(super) fn begin_pass(&mut self, inner: &DomTreeInner, live: LivePointers) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            for s in self.table.iter_mut() {
                s.epoch = 0;
            }
            for s in self.node_equiv.iter_mut() {
                s.epoch = 0;
            }
            self.epoch = 1;
        }
        self.next_equiv_id = 1;
        self.has_sib_fallback = false;
        self.interaction_chain.clear();
        if live.any_live {
            for start in [
                live.focused,
                live.hovered,
                live.active,
                live.active_control,
                live.target,
            ]
            .into_iter()
            .flatten()
            {
                let mut cur = Some(start);
                let mut steps = 0usize;
                while let Some(id) = cur {
                    steps += 1;
                    if steps > 512 {
                        break;
                    }
                    if self.interaction_chain.contains(&id) {
                        break;
                    }
                    self.interaction_chain.push(id);
                    cur = inner
                        .nodes
                        .get(id.index())
                        .and_then(Option::as_ref)
                        .and_then(|n| n.parent)
                        .or_else(|| {
                            (!inner.shadow_roots.is_empty())
                                .then(|| inner.shadow_roots.get(&id).map(|sr| sr.host))
                                .flatten()
                        });
                }
            }
        }
        self.plain_arena.clear();
        self.before_arena.clear();
        self.after_arena.clear();
    }

    pub(super) fn shrink_on_drop(&mut self) {
        if self.plain_arena.capacity() > 8192 {
            self.plain_arena = Vec::with_capacity(256);
        }
        if self.before_arena.capacity() > 2048 {
            self.before_arena = Vec::with_capacity(64);
        }
        if self.after_arena.capacity() > 2048 {
            self.after_arena = Vec::with_capacity(64);
        }
        self.cur_plain.clear();
        self.cur_before.clear();
        self.cur_after.clear();
    }

    #[inline]
    pub(super) fn parent_equiv_id(&self, parent_elem: Option<NodeId>) -> u32 {
        let Some(pe) = parent_elem else {
            return 0;
        };
        let idx = pe.index() as u32;
        let slot = self.node_equiv[(idx as usize) & EQUIV_TABLE_MASK];
        if slot.epoch == self.epoch && slot.node_idx == idx {
            slot.equiv_id
        } else {
            0
        }
    }

    #[inline]
    pub(super) fn set_node_equiv(&mut self, node_idx: usize, equiv_id: u32) {
        if equiv_id != 0 {
            self.node_equiv[node_idx & EQUIV_TABLE_MASK] = EquivSlot {
                epoch: self.epoch,
                node_idx: node_idx as u32,
                equiv_id,
            };
        }
    }

    #[inline]
    pub(super) fn alloc_equiv_id(&mut self) -> u32 {
        let id = self.next_equiv_id;
        self.next_equiv_id = self.next_equiv_id.wrapping_add(1);
        if self.next_equiv_id == 0 || self.next_equiv_id == PREV_NONE {
            self.next_equiv_id = 1;
        }
        id
    }

    #[inline]
    fn prev_elem_equiv_id(&self, inner: &DomTreeInner, node: &Node) -> u32 {
        let mut cur = node.prev_sibling;
        while let Some(pid) = cur {
            let Some(Some(pn)) = inner.nodes.get(pid.index()) else {
                break;
            };
            if pn.is_element() {
                return self.parent_equiv_id(Some(pid));
            }
            cur = pn.prev_sibling;
        }
        PREV_NONE
    }

    /// Look up a cached sibling/cousin exemplar for `(name, attrs, base_flags)`
    /// BEFORE `probe_element_with_attrs`. Tries `cousin_scope` (when available)
    /// then `sib_scope`, returning the matching table slot index. On miss,
    /// populates `reuse_equiv` if an existing slot already shares the exact
    /// structural `(scope, tag, ns, attrs, base_flags)` equivalence class (only
    /// differing in positional/empty/disabled/`+` flags), preventing `own_equiv`
    /// fragmentation across `li + li` / `:first-child` / `:last-child` runs.
    #[allow(clippy::too_many_arguments)]
    fn lookup_slot(
        &self,
        inner: &DomTreeInner,
        desc_id: NodeId,
        node: &Node,
        name: &QualName,
        attrs: &[Attribute],
        base_flags: u8,
        ignore_style: bool,
        elem_has_style: bool,
        sib_scope: u64,
        cousin_scope: Option<u64>,
        elem_hash: u64,
        reuse_equiv: &mut u32,
    ) -> Option<usize> {
        if let Some(cs) = cousin_scope {
            if let Some(pos) = self.probe_scope(
                inner,
                desc_id,
                node,
                name,
                attrs,
                base_flags,
                ignore_style,
                elem_has_style,
                cs,
                mix_scope_hash(cs, elem_hash),
                reuse_equiv,
            ) {
                return Some(pos);
            }
            if !self.has_sib_fallback {
                return None;
            }
        }
        self.probe_scope(
            inner,
            desc_id,
            node,
            name,
            attrs,
            base_flags,
            ignore_style,
            elem_has_style,
            sib_scope,
            mix_scope_hash(sib_scope, elem_hash),
            reuse_equiv,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn probe_scope(
        &self,
        inner: &DomTreeInner,
        desc_id: NodeId,
        node: &Node,
        name: &QualName,
        attrs: &[Attribute],
        base_flags: u8,
        ignore_style: bool,
        elem_has_style: bool,
        scope_key: u64,
        full_hash: u64,
        reuse_equiv: &mut u32,
    ) -> Option<usize> {
        let ep = self.epoch;
        let base_idx = (full_hash as usize) & TABLE_MASK;
        let nodes = inner.nodes.as_slice();
        // Lazily computed only if a matching entry actually requires pos/empty/disabled/+ checks.
        let mut computed_mask = 0u8;
        let mut computed_bits = 0u8;
        let mut prev_equiv_opt: Option<u32> = None;
        for step in 0..PROBE_WINDOW {
            let pos = (base_idx + step) & TABLE_MASK;
            let slot = &self.table[pos];
            if slot.epoch != ep {
                return None;
            }
            if slot.hash != full_hash || slot.scope_key != scope_key {
                continue;
            }
            if slot.base_flags != base_flags {
                continue;
            }
            let Some(Some(sample_node)) = nodes.get(slot.sample_idx as usize) else {
                continue;
            };
            let NodeData::Element {
                name: s_name,
                attrs: s_attrs,
                ..
            } = &sample_node.data
            else {
                continue;
            };
            if s_name.local != name.local || s_name.ns != name.ns {
                continue;
            }
            if !(attrs.is_empty() && s_attrs.is_empty()) {
                let skip_style =
                    ignore_style && (elem_has_style || (slot.flags & FLAG_SAMPLE_HAS_STYLE) != 0);
                if !attrs_equal(attrs, s_attrs, skip_style) {
                    continue;
                }
            }
            if *reuse_equiv == 0 && slot.own_equiv_id != 0 {
                *reuse_equiv = slot.own_equiv_id;
            }
            let need = slot.check_mask;
            if need != 0 {
                let missing = need & !computed_mask;
                if missing != 0 {
                    if (missing & FLAG_FIRST_ELEM) != 0 && is_first_elem_child(inner, node) {
                        computed_bits |= FLAG_FIRST_ELEM;
                    }
                    if (missing & FLAG_LAST_ELEM) != 0 && is_last_elem_child(inner, node) {
                        computed_bits |= FLAG_LAST_ELEM;
                    }
                    if (missing & FLAG_IS_EMPTY) != 0 && is_css_empty(inner, node) {
                        computed_bits |= FLAG_IS_EMPTY;
                    }
                    if (missing & FLAG_IS_DISABLED) != 0
                        && elem_is_disabled_inner(inner, desc_id, name)
                    {
                        computed_bits |= FLAG_IS_DISABLED;
                    }
                    computed_mask |= missing;
                }
                if (computed_bits & need) != (slot.flags & need) {
                    continue;
                }
            }
            if slot.has_next_sib_check {
                let peq =
                    *prev_equiv_opt.get_or_insert_with(|| self.prev_elem_equiv_id(inner, node));
                if peq == 0 || peq != slot.prev_equiv_id {
                    continue;
                }
            }
            return Some(pos);
        }
        None
    }

    /// Insert a newly evaluated exemplar into `scope_key` (cousin scope when
    /// `HAZ_ANC_NON_EQUIV == 0`, else direct sibling scope).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert(
        &mut self,
        inner: &DomTreeInner,
        desc_id: NodeId,
        node: &Node,
        name: &QualName,
        node_idx: usize,
        base_flags: u8,
        has_style: bool,
        entry_haz: u8,
        scope_key: u64,
        elem_hash: u64,
        own_equiv_id: u32,
    ) {
        if self.cur_plain.len() > u16::MAX as usize
            || self.cur_before.len() > u16::MAX as usize
            || self.cur_after.len() > u16::MAX as usize
            || self.plain_arena.len() > 65_536
        {
            return;
        }
        let has_next_sib_check = (entry_haz & HAZ_NEXT_SIBLING) != 0;
        let prev_equiv_id = if has_next_sib_check {
            let peq = self.prev_elem_equiv_id(inner, node);
            if peq == 0 {
                return;
            }
            peq
        } else {
            0
        };
        let mut check_mask = 0u8;
        let mut flags = if has_style { FLAG_SAMPLE_HAS_STYLE } else { 0 };
        if (entry_haz & HAZ_FIRST_CHILD) != 0 {
            check_mask |= FLAG_FIRST_ELEM;
            if is_first_elem_child(inner, node) {
                flags |= FLAG_FIRST_ELEM;
            }
        }
        if (entry_haz & HAZ_LAST_CHILD) != 0 {
            check_mask |= FLAG_LAST_ELEM;
            if is_last_elem_child(inner, node) {
                flags |= FLAG_LAST_ELEM;
            }
        }
        if (entry_haz & HAZ_EMPTY) != 0 {
            check_mask |= FLAG_IS_EMPTY;
            if is_css_empty(inner, node) {
                flags |= FLAG_IS_EMPTY;
            }
        }
        if (entry_haz & HAZ_DISABLED) != 0 {
            check_mask |= FLAG_IS_DISABLED;
            if elem_is_disabled_inner(inner, desc_id, name) {
                flags |= FLAG_IS_DISABLED;
            }
        }

        let full_hash = mix_scope_hash(scope_key, elem_hash);
        let base_idx = (full_hash as usize) & TABLE_MASK;
        let ep = self.epoch;
        let mut target_pos = (base_idx + PROBE_WINDOW - 1) & TABLE_MASK;
        for step in 0..PROBE_WINDOW {
            let pos = (base_idx + step) & TABLE_MASK;
            let slot = &self.table[pos];
            if slot.epoch != ep {
                target_pos = pos;
                break;
            }
        }

        let plain_start = self.plain_arena.len() as u32;
        let plain_len = self.cur_plain.len() as u16;
        self.plain_arena.extend_from_slice(&self.cur_plain);

        let before_start = self.before_arena.len() as u32;
        let before_len = self.cur_before.len() as u16;
        self.before_arena.extend_from_slice(&self.cur_before);

        let after_start = self.after_arena.len() as u32;
        let after_len = self.cur_after.len() as u16;
        self.after_arena.extend_from_slice(&self.cur_after);

        self.table[target_pos] = ShareSlot {
            epoch: ep,
            hash: full_hash,
            scope_key,
            sample_idx: node_idx as u32,
            base_flags,
            flags,
            check_mask,
            has_next_sib_check,
            prev_equiv_id,
            own_equiv_id,
            plain_start,
            plain_len,
            before_start,
            before_len,
            after_start,
            after_len,
        };
    }
}

#[inline(always)]
pub(super) fn sibling_scope_key(raw_parent: Option<NodeId>) -> u64 {
    match raw_parent {
        Some(p) => (p.index() as u64) + 1,
        None => 0,
    }
}

#[inline(always)]
pub(super) fn cousin_scope_key(parent_equiv_id: u32) -> Option<u64> {
    (parent_equiv_id != 0).then_some(COUSIN_SCOPE_TAG | (parent_equiv_id as u64))
}

#[inline(always)]
pub(super) fn base_share_flags(
    is_root: bool,
    in_shadow_from_outer_doc: bool,
    live_checked: Option<bool>,
    live_indeterminate: bool,
) -> u8 {
    let lc = match live_checked {
        None => 0u8,
        Some(false) => 1u8,
        Some(true) => 2u8,
    };
    (is_root as u8)
        | ((in_shadow_from_outer_doc as u8) << 1)
        | (lc << 2)
        | ((live_indeterminate as u8) << 4)
}

#[inline(always)]
fn mix_scope_hash(scope_key: u64, elem_hash: u64) -> u64 {
    let mut x = elem_hash ^ scope_key.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^ (x >> 33)
}

/// Fast hash of an element's `(tag, ns, attrs)` ignoring `style` when
/// `ignore_style` is true. Returns `Some((hash, saw_ignored_style))` or `None`
/// when the element carries more than [`MAX_SHAREABLE_ATTRS`] attributes.
#[inline]
pub(super) fn hash_element_signature(
    name: &QualName,
    attrs: &[Attribute],
    base_flags: u8,
    ignore_style: bool,
) -> Option<(u64, bool)> {
    if attrs.len() > MAX_SHAREABLE_ATTRS {
        return None;
    }
    let mut h = FxHasher::default();
    h.write_u64(
        ((name.local.precomputed_hash() as u64) << 32) | (name.ns.precomputed_hash() as u64),
    );
    h.write_u8(base_flags);
    if attrs.is_empty() {
        h.write_u32(0);
        return Some((h.finish(), false));
    }
    let mut kept = 0u32;
    let mut saw_style = false;
    for a in attrs {
        if ignore_style && a.name.local == local_name!("style") && a.name.ns.is_empty() {
            saw_style = true;
            continue;
        }
        kept += 1;
        h.write_u64(
            ((a.name.local.precomputed_hash() as u64) << 32)
                | (a.name.ns.precomputed_hash() as u64),
        );
        h.write_usize(a.value.len());
        h.write(a.value.as_bytes());
    }
    h.write_u32(kept);
    Some((h.finish(), saw_style))
}

#[inline(always)]
fn is_ignored_style_attr(a: &Attribute) -> bool {
    a.name.local == local_name!("style") && a.name.ns.is_empty()
}

#[inline]
fn attrs_equal(a: &[Attribute], b: &[Attribute], skip_style: bool) -> bool {
    if !skip_style {
        if a.len() != b.len() {
            return false;
        }
        if a.is_empty() {
            return true;
        }
        return a.iter().zip(b.iter()).all(|(x, y)| {
            x.name.local == y.name.local && x.name.ns == y.name.ns && x.value == y.value
        });
    }
    let mut ia = 0usize;
    let mut ib = 0usize;
    loop {
        while ia < a.len() && is_ignored_style_attr(&a[ia]) {
            ia += 1;
        }
        while ib < b.len() && is_ignored_style_attr(&b[ib]) {
            ib += 1;
        }
        if ia == a.len() || ib == b.len() {
            return ia == a.len() && ib == b.len();
        }
        let x = &a[ia];
        let y = &b[ib];
        if x.name.local != y.name.local || x.name.ns != y.name.ns || x.value != y.value {
            return false;
        }
        ia += 1;
        ib += 1;
    }
}

#[inline]
fn is_first_elem_child(inner: &DomTreeInner, node: &Node) -> bool {
    let mut cur = node.prev_sibling;
    while let Some(pid) = cur {
        let Some(Some(pn)) = inner.nodes.get(pid.index()) else {
            break;
        };
        if pn.is_element() {
            return false;
        }
        cur = pn.prev_sibling;
    }
    true
}

#[inline]
fn is_last_elem_child(inner: &DomTreeInner, node: &Node) -> bool {
    let mut cur = node.next_sibling;
    while let Some(nid) = cur {
        let Some(Some(nn)) = inner.nodes.get(nid.index()) else {
            break;
        };
        if nn.is_element() {
            return false;
        }
        cur = nn.next_sibling;
    }
    true
}

#[inline]
fn is_css_empty(inner: &DomTreeInner, node: &Node) -> bool {
    let mut cur = node.first_child;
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

/// True iff this element has no live per-node override state outside
/// `(attrs, live_checked, live_indeterminate)`, is not in the active
/// interaction/`:target` ancestor chain, and is not a shadow host or custom
/// form-associated element.
#[inline(always)]
pub(super) fn elem_eligible_for_share(
    inner: &DomTreeInner,
    desc_id: NodeId,
    node: &Node,
    live: LivePointers,
    interaction_chain: &[NodeId],
) -> bool {
    if !interaction_chain.is_empty() && interaction_chain.contains(&desc_id) {
        return false;
    }
    if live.has_shadow_hosts && inner.shadow_roots_by_host.contains_key(&desc_id) {
        return false;
    }
    if live.has_form_associated && inner.form_associated_elements.contains(&desc_id) {
        return false;
    }
    if let NodeData::Element { live_value, .. } = &node.data
        && live_value.is_some()
    {
        return false;
    }
    true
}

#[allow(dead_code)]
fn _keep_ns_type_used(_: (&LocalName, &Namespace)) {}

/// Pending exemplar metadata carried from lookup miss to post-eval insert.
#[derive(Clone, Copy)]
pub(super) struct PendingShare {
    pub(super) sib_scope: u64,
    pub(super) cousin_scope: Option<u64>,
    pub(super) elem_hash: u64,
    pub(super) base_flags: u8,
    pub(super) has_style: bool,
    pub(super) reuse_equiv: u32,
}

/// Live interaction pointers snapshotted once per probe pass.
#[derive(Clone, Copy)]
pub(super) struct LivePointers {
    pub(super) focused: Option<NodeId>,
    pub(super) hovered: Option<NodeId>,
    pub(super) active: Option<NodeId>,
    pub(super) active_control: Option<NodeId>,
    pub(super) target: Option<NodeId>,
    pub(super) any_live: bool,
    pub(super) has_shadow_hosts: bool,
    pub(super) has_form_associated: bool,
}

/// Result of attempting pre-matching sibling/cousin sharing for one element.
pub(super) enum PreMatchShareOutcome {
    /// Hit: all plain/before/after rule matches were already emitted.
    Hit,
    /// Miss on an eligible element: evaluate normally and then call `record_exemplar`.
    MissEligible(PendingShare),
    /// Element is not eligible for sharing.
    Ineligible,
}

impl SiblingShareCache {
    /// Attempt pre-matching sibling/cousin lookup BEFORE `probe_element_with_attrs`.
    /// On hit, emits all cached matches directly into the dense hit arrays.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_emit_hit(
        &mut self,
        inner: &DomTreeInner,
        desc_id: NodeId,
        node: &Node,
        name: &QualName,
        attrs: &[Attribute],
        is_root: bool,
        in_shadow_from_outer_doc: bool,
        parent_elem: Option<NodeId>,
        ignore_style: bool,
        cousin_allowed: bool,
        live: LivePointers,
        hits_by_rule: &mut [Vec<(usize, u32)>],
        hits_unsorted: &mut [bool],
        pseudo_by_rule: &mut [[Vec<(usize, u32)>; 2]],
        pseudo_unsorted: &mut [[bool; 2]],
    ) -> PreMatchShareOutcome {
        if !elem_eligible_for_share(inner, desc_id, node, live, &self.interaction_chain) {
            return PreMatchShareOutcome::Ineligible;
        }
        let (live_checked, live_indeterminate) = match &node.data {
            NodeData::Element {
                live_checked,
                live_indeterminate,
                ..
            } => (*live_checked, *live_indeterminate),
            _ => (None, false),
        };
        let base_flags = base_share_flags(
            is_root,
            in_shadow_from_outer_doc,
            live_checked,
            live_indeterminate,
        );
        let Some((elem_hash, has_style)) =
            hash_element_signature(name, attrs, base_flags, ignore_style)
        else {
            return PreMatchShareOutcome::Ineligible;
        };
        let sib_scope = sibling_scope_key(node.parent);
        let cousin_scope = if cousin_allowed && !in_shadow_from_outer_doc {
            cousin_scope_key(self.parent_equiv_id(parent_elem))
        } else {
            None
        };
        let mut reuse_equiv = 0u32;
        if let Some(slot_pos) = self.lookup_slot(
            inner,
            desc_id,
            node,
            name,
            attrs,
            base_flags,
            ignore_style,
            has_style,
            sib_scope,
            cousin_scope,
            elem_hash,
            &mut reuse_equiv,
        ) {
            let slot = self.table[slot_pos];
            let idx = desc_id.index();
            // Record `node_equiv` for elements that can serve as either a
            // descendant's `parent_elem` OR a following sibling's `prev_elem`
            // (enabling `+` sharing e.g. `.toggle:checked + label`).
            if node.first_child.is_some() || node.next_sibling.is_some() {
                self.set_node_equiv(idx, slot.own_equiv_id);
            }
            if (slot.flags & FLAG_STRUCT_ONLY) != 0 {
                return PreMatchShareOutcome::Ineligible;
            }
            let p_len = slot.plain_len as usize;
            if p_len != 0 {
                let p_start = slot.plain_start as usize;
                for &(ri, spec) in &self.plain_arena[p_start..p_start + p_len] {
                    record_dense_hit_known_touched(
                        hits_by_rule,
                        hits_unsorted,
                        ri as usize,
                        idx,
                        spec,
                    );
                }
            }
            let b_len = slot.before_len as usize;
            if b_len != 0 {
                let b_start = slot.before_start as usize;
                for &(ri, spec) in &self.before_arena[b_start..b_start + b_len] {
                    record_dense_pseudo_hit_known_touched(
                        pseudo_by_rule,
                        pseudo_unsorted,
                        ri as usize,
                        0,
                        idx,
                        spec,
                    );
                }
            }
            let a_len = slot.after_len as usize;
            if a_len != 0 {
                let a_start = slot.after_start as usize;
                for &(ri, spec) in &self.after_arena[a_start..a_start + a_len] {
                    record_dense_pseudo_hit_known_touched(
                        pseudo_by_rule,
                        pseudo_unsorted,
                        ri as usize,
                        1,
                        idx,
                        spec,
                    );
                }
            }
            return PreMatchShareOutcome::Hit;
        }
        PreMatchShareOutcome::MissEligible(PendingShare {
            sib_scope,
            cousin_scope,
            elem_hash,
            base_flags,
            has_style,
            reuse_equiv,
        })
    }

    /// Record a structural-only exemplar for an element whose own surviving
    /// rules carry match-blocking hazards (e.g. `HAZ_POS_SIBLING` /
    /// `HAZ_DYNAMIC_NODE`), assigning a shared `own_equiv_id` so identical
    /// siblings/cousins still unlock cousin sharing for their descendants
    /// whenever descendants have `HAZ_ANC_NON_EQUIV == 0`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_struct_only_exemplar(
        &mut self,
        node: &Node,
        node_idx: usize,
        pending: PendingShare,
    ) {
        if node.first_child.is_none() && node.next_sibling.is_none() {
            return;
        }
        let own_equiv = if pending.reuse_equiv != 0 {
            pending.reuse_equiv
        } else {
            self.alloc_equiv_id()
        };
        self.set_node_equiv(node_idx, own_equiv);
        if pending.reuse_equiv != 0 {
            return;
        }
        let scope_key = pending.cousin_scope.unwrap_or(pending.sib_scope);
        let full_hash = mix_scope_hash(scope_key, pending.elem_hash);
        let base_idx = (full_hash as usize) & TABLE_MASK;
        let ep = self.epoch;
        let mut target_pos = (base_idx + PROBE_WINDOW - 1) & TABLE_MASK;
        for step in 0..PROBE_WINDOW {
            let pos = (base_idx + step) & TABLE_MASK;
            if self.table[pos].epoch != ep {
                target_pos = pos;
                break;
            }
        }
        let flags = FLAG_STRUCT_ONLY
            | if pending.has_style {
                FLAG_SAMPLE_HAS_STYLE
            } else {
                0
            };
        self.table[target_pos] = ShareSlot {
            epoch: ep,
            hash: full_hash,
            scope_key,
            sample_idx: node_idx as u32,
            base_flags: pending.base_flags,
            flags,
            check_mask: 0,
            has_next_sib_check: false,
            prev_equiv_id: 0,
            own_equiv_id: own_equiv,
            plain_start: 0,
            plain_len: 0,
            before_start: 0,
            before_len: 0,
            after_start: 0,
            after_len: 0,
        };
    }

    /// Record a freshly evaluated exemplar into the sibling/cousin table.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_exemplar(
        &mut self,
        inner: &DomTreeInner,
        desc_id: NodeId,
        node: &Node,
        name: &QualName,
        node_idx: usize,
        pending: PendingShare,
        entry_haz: u8,
        cousin_allowed: bool,
        in_shadow_from_outer_doc: bool,
    ) {
        let own_equiv = if cousin_allowed && !in_shadow_from_outer_doc {
            let id = if pending.reuse_equiv != 0 {
                pending.reuse_equiv
            } else {
                self.alloc_equiv_id()
            };
            if node.first_child.is_some() || node.next_sibling.is_some() {
                self.set_node_equiv(node_idx, id);
            }
            id
        } else {
            0
        };
        let store_scope = if (entry_haz & HAZ_ANC_NON_EQUIV) == 0 {
            pending.cousin_scope.unwrap_or(pending.sib_scope)
        } else {
            if pending.cousin_scope.is_some() {
                self.has_sib_fallback = true;
            }
            pending.sib_scope
        };
        self.insert(
            inner,
            desc_id,
            node,
            name,
            node_idx,
            pending.base_flags,
            pending.has_style,
            entry_haz,
            store_scope,
            pending.elem_hash,
            own_equiv,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Instant;

    use diting_html5ever::{LocalName, QualName, ns};

    use crate::tree::{NodeData, ShadowRootMode};
    use crate::tree_sink::parse_html;

    thread_local! {
        pub(super) static TEST_DISABLED: Cell<bool> = const { Cell::new(false) };
    }

    fn with_disabled<R>(f: impl FnOnce() -> R) -> R {
        struct Guard(bool);
        impl Drop for Guard {
            fn drop(&mut self) {
                TEST_DISABLED.with(|c| c.set(self.0));
            }
        }
        let prev = TEST_DISABLED.with(|c| c.replace(true));
        let _g = Guard(prev);
        f()
    }

    fn assert_match_sets_parity(tree: &crate::tree::DomTree, selectors: &[&str]) {
        let shared = tree.rule_match_sets(selectors);
        let oracle = with_disabled(|| tree.rule_match_sets(selectors));
        assert_eq!(
            shared, oracle,
            "sibling/cousin share diverged from uncached oracle"
        );
    }

    #[test]
    fn sibling_and_cousin_sharing_matches_oracle_across_hazards_and_shadows() {
        let mut items = String::new();
        for i in 0..24 {
            let empty_div = if i % 4 == 0 {
                "<em class=\"tag\"></em>"
            } else {
                "<em class=\"tag\">x</em>"
            };
            let sty = if i % 2 == 0 {
                " style=\"color:red\""
            } else {
                " style=\"color:blue\""
            };
            let id_attr = if i == 7 { " id=\"special\"" } else { "" };
            items.push_str(&format!(
                "<li class=\"row\"{id_attr}{sty}><span class=\"lbl\">item {i}</span><a class=\"lnk\" href=\"#a\">go</a>{empty_div}</li>"
            ));
        }
        let html = format!(
            "<html><body><section class=\"wrap\"><ul class=\"list\">{items}</ul>\
             <div class=\"cards\"><article class=\"card\"><p class=\"txt\">a</p><p class=\"txt\">b</p></article>\
             <article class=\"card\"><p class=\"txt\">c</p><p class=\"txt\">d</p></article></div>\
             <input id=\"cb1\" type=\"checkbox\" checked><input id=\"cb2\" type=\"checkbox\">\
             <div id=\"host1\"></div><div id=\"host2\"></div></section></body></html>"
        );
        let tree = parse_html(&html);
        // Attach shadow roots with repeated shadow siblings.
        for (hid, cls) in [("host1", "sh-a"), ("host2", "sh-b")] {
            let host = tree.get_element_by_id(hid).unwrap();
            let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
            for _ in 0..6 {
                let d = tree.new_node(NodeData::Element {
                    name: QualName::new(None, ns!(html), LocalName::from("div")),
                    attrs: Vec::new(),
                    template_contents: None,
                    mathml_annotation_xml_integration_point: false,
                    live_value: None,
                    live_checked: None,
                    live_indeterminate: false,
                });
                tree.set_attribute_noted(d, "class", cls);
                tree.append_child(sr, d);
            }
        }

        // Case 1: Mix of pure, :first-child, :last-child, :only-child, :empty,
        // :nth-child, +, ~, :has, #id, :checked, ::before/::after, :link, ancestor :first-child.
        let selectors = &[
            ".list > li.row",
            ".list > li.row:first-child",
            ".list > li.row:last-child",
            ".list > li.row:nth-child(odd)",
            ".list > li.row:first-child .lbl",
            ".list > li.row .lbl",
            ".list > li.row .lbl::before",
            ".list > li.row .lnk:link",
            ".tag:empty",
            ".tag:not(:empty)",
            "#special",
            ".card > p.txt + p.txt",
            ".card:has(.txt) .txt",
            "input:checked",
            ".sh-a",
            ".sh-a:first-child",
            ".sh-b",
        ];
        assert_match_sets_parity(&tree, selectors);

        // Case 2: Stylesheet reading `[style]` disables ignoring `style` attr.
        let with_style_attr = &[
            ".list > li.row",
            "li[style*=\"blue\"]",
            "li[style*=\"red\"] .lbl",
        ];
        assert_match_sets_parity(&tree, with_style_attr);

        // Case 3: Active live interaction states (:hover / :focus / :active).
        let cb2 = tree.get_element_by_id("cb2").unwrap();
        tree.set_focused_node(Some(cb2));
        let special = tree.get_element_by_id("special").unwrap();
        tree.set_hovered_node(Some(special));
        let with_states = &[
            ".list > li.row",
            ".list > li.row:hover",
            ".list > li.row:hover .lbl",
            "input:focus",
            "input:not(:focus)",
        ];
        assert_match_sets_parity(&tree, with_states);
    }

    #[test]
    fn sibling_share_parity_interaction_chains_next_sibling_disabled_and_bloom_hazards() {
        let mut items = String::new();
        for i in 0..40 {
            let prio = 4 - (i % 5);
            let cls = if i % 3 == 0 { "completed" } else { "" };
            items.push_str(&format!(
                "<li class=\"{cls}\" data-priority=\"{prio}\"><div class=\"view\">\
                 <input class=\"toggle\" type=\"checkbox\"><label>Task {i}</label>\
                 <button class=\"destroy\"></button></div></li>"
            ));
        }
        let html = format!(
            "<html><body>\
             <section class=\"todo-area\"><input id=\"new-todo\" class=\"new-todo\">\
             <ul class=\"todo-list show-priority\">{items}</ul></section>\
             <fieldset disabled><legend><input id=\"lg1\" type=\"checkbox\"></legend>\
             <legend><input id=\"lg2\" type=\"checkbox\"></legend>\
             <input id=\"dis1\" type=\"checkbox\"><input id=\"dis2\" type=\"checkbox\"></fieldset>\
             <div id=\"tgt\"><span class=\"t-child\">T</span></div>\
             <div id=\"other\"><span class=\"t-child\">O</span></div>\
             </body></html>"
        );
        let tree = parse_html(&html);
        // Set live_checked on alternating checkboxes + focus .new-todo + set :target.
        let toggles = tree.query_selector_all(".toggle").unwrap();
        for (i, &t) in toggles.iter().enumerate() {
            tree.with_node_mut(t, |n| n.set_live_checked(i % 2 == 0));
        }
        let new_todo = tree.get_element_by_id("new-todo").unwrap();
        tree.set_focused_node(Some(new_todo));
        tree.set_css_target("tgt");

        let selectors = &[
            ".todo-area .todo-list li",
            ".todo-area .todo-list > li:last-child, .todo-area .todo-list > :last-child > li",
            ".todo-area .todo-list li + li",
            ".todo-area .todo-list li .toggle",
            ".todo-area .todo-list li .toggle + label",
            ".todo-area .todo-list li .toggle:checked + label",
            ".todo-area .todo-list li.completed label",
            ".todo-area :focus, .todo-area .toggle:focus + label",
            ".todo-area:focus-within .todo-list li",
            ".backlog-group li > div > :checked ~ label",
            ".notifications-group .notifications-list li > div > :nth-child(2)",
            "input:disabled",
            "input:enabled",
            "input:checked",
            ":target",
            ":target .t-child",
        ];
        assert_match_sets_parity(&tree, selectors);

        // Also focus one of the .toggle inputs inside a <li> so :focus and .toggle:focus + label match.
        tree.set_focused_node(Some(toggles[17]));
        assert_match_sets_parity(&tree, selectors);

        // Also hover a <li> and set active on its .destroy button.
        let destroys = tree.query_selector_all(".destroy").unwrap();
        tree.set_hovered_node(Some(destroys[5]));
        tree.set_active_node(Some(destroys[5]));
        assert_match_sets_parity(&tree, selectors);

        // Also test non-matching hash route (#/active) like TodoMVC router.
        tree.set_css_target("/active");
        assert_match_sets_parity(&tree, selectors);
    }

    #[test]
    #[ignore = "Wave 17D Target 1 microbench: Pre-matching sibling/cousin sharing vs uncached oracle"]
    fn bench_wave17d_pre_matching_sibling_share() {
        let mut body = String::from("<main class=\"app\">");
        for g in 0..40 {
            body.push_str("<section class=\"group\"><ul class=\"todo-list\">");
            for i in 0..20 {
                body.push_str(&format!(
                    "<li class=\"todo-item\"><div class=\"view\"><span class=\"icon\"><svg viewBox=\"0 0 16 16\"><path d=\"M0 0h16v16H0z\"></path></svg></span><label class=\"lbl\">row {g}-{i}</label><button class=\"destroy\">x</button></div></li>"
                ));
            }
            body.push_str("</ul></section>");
        }
        body.push_str("</main>");
        let tree = parse_html(&format!("<html><body>{body}</body></html>"));
        let selectors: Vec<&str> = vec![
            "main.app",
            ".group",
            ".todo-list",
            ".todo-list li.todo-item",
            ".todo-list li.todo-item:first-child",
            ".todo-list li.todo-item:last-child",
            ".todo-item .view",
            ".todo-item .view > .icon",
            ".todo-item .view > .icon svg",
            ".todo-item .view > .icon svg path",
            ".todo-item .view > label.lbl",
            ".todo-item .view > button.destroy",
            ".todo-item .view > button.destroy::after",
            ".todo-item.completed .lbl",
            ".todo-item:hover .destroy",
            ".header h1",
            ".footer .filters li a",
            ".toggle-all + label",
            ".main .toggle-all:checked + label::before",
        ];

        assert_match_sets_parity(&tree, &selectors);

        let iters = 30usize;
        let t0 = Instant::now();
        for _ in 0..iters {
            let _ = tree.rule_match_sets(&selectors);
        }
        let shared_us = t0.elapsed().as_micros() as f64 / iters as f64;

        let t1 = Instant::now();
        for _ in 0..iters {
            let _ = with_disabled(|| tree.rule_match_sets(&selectors));
        }
        let oracle_us = t1.elapsed().as_micros() as f64 / iters as f64;

        eprintln!(
            "[bench_wave17d_sibling_share] shared={:.1}us oracle={:.1}us speedup={:.2}x",
            shared_us,
            oracle_us,
            oracle_us / shared_us.max(0.1)
        );
    }
}
