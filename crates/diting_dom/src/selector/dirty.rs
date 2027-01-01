//! Mutation stamps consumed by [`crate::tree::DomTree::rule_match_sets_incremental`].
//!
//! Split out of `match_index.rs` to keep the matcher module well under the
//! layering audit's god-file cap while keeping all dirty-tracking logic in one
//! cohesive place.

use std::collections::HashMap;

use diting_selectors::parser::{Combinator, Component, Selector, SelectorList};
use rustc_hash::FxHashSet;

use super::match_index::RuleMatchSets;
use super::rule_compile::CompiledRule;
use super::{DitingSelector, PseudoClass};
use crate::tree::{DomTree, DomTreeInner, NodeId};

const ZONE_ANCHOR_CAP: usize = 2048;
/// Cap on per-window scoped state-node anchors (`state_nodes`). Exceeding it
/// degrades cleanly to `state = true` (unscoped state re-match).
const STATE_NODES_CAP: usize = 256;
/// Cap on per-window dirty node vectors (`roots`, `purge_roots`). Sized high
/// enough that repeated `innerHTML` churn on a single container (e.g. 100
/// iterations of TodoMVC `Adding100Items` producing ~60k ephemeral nodes) stays
/// incremental instead of forcing a full document/iframe rebuild.
const DIRTY_NODE_VEC_CAP: usize = 131_072;
/// Cap on per-window dirty string vectors (`classes`, `ids`, `attrs`).
/// Exceeding it degrades cleanly to a full rebuild (`full = true`) and drops
/// accumulated stamps so sustained DOM churn without style sync never grows
/// memory unboundedly.
const DIRTY_VEC_CAP: usize = 4096;

/// Mutations the incremental matcher needs to know about, stamped by the
/// tree at every structural change and by the `note_*` hooks at attribute,
/// state, text and live-control writes. Consumed (emptied) by the next
/// [`crate::tree::DomTree::rule_match_sets_incremental`] sync.
#[derive(Default)]
pub(crate) struct MatchDirty {
    /// Roots of inserted or re-parented subtrees: every element at and
    /// below re-probes against every rule.
    pub(crate) roots: Vec<NodeId>,
    /// Roots of detached subtrees: same treatment as `roots` — if the
    /// subtree was re-inserted elsewhere it also carries a `roots` stamp
    /// and re-probes; if it stayed detached the purge drops its hits; if
    /// the slot was freed and reused the new occupant carries its own
    /// insert stamp, so the purge never outlives its meaning.
    pub(crate) purge_roots: Vec<NodeId>,
    /// Any slot freed in this window forces a full rebuild (刀17). The hit
    /// vectors key on bare slots, so a free+reuse inside the window makes
    /// them ambiguous: the purge stamp's tagged NodeId no longer resolves
    /// (generation mismatch reads as dead — correctly), leaving the dead
    /// occupant's hits to alias the new one. Without frees, slots are
    /// stable across the window and the incremental passes stay exact.
    pub(crate) freed: bool,
    /// A child list or a text node changed somewhere: structural rules
    /// re-match inside the parent zones.
    pub(crate) structure: bool,
    /// Unscoped state change (`:target`, live control validity, detached
    /// state anchor, or `state_nodes` cap overflow): state rules fall back
    /// to anchor-bounded or document-wide re-match.
    pub(crate) state: bool,
    /// Exact nodes whose interaction/element state flipped (`tree/state.rs`).
    /// Consumed for bounded zone re-probing when `!self.state`.
    pub(crate) state_nodes: Vec<NodeId>,
    /// Bitmask of `MatchDirty::STATE_KIND_*` changed by `state_nodes`.
    pub(crate) state_kinds: u8,
    /// True when any recorded transition in `state_nodes` can flip an
    /// ancestor-propagating pseudo-class (`:hover`, `:active`, `:focus-within`,
    /// `<form>:valid`/`:invalid`).
    pub(crate) state_ancestors: bool,
    /// A form control's live value/checkedness changed: live-dependent rules only.
    pub(crate) live: bool,
    /// Lowercased class tokens, ids and attribute names attribute writes
    /// changed: the rules reading them re-match inside the write zones.
    pub(crate) classes: Vec<String>,
    pub(crate) ids: Vec<String>,
    pub(crate) attrs: Vec<String>,
    /// Zone anchors for this window's mutations, bounding where a rule
    /// whose dependencies changed can have flipped (see the sync's pass 2).
    ///
    /// `elem_zones` — the elements attr writes landed on. Which slice of
    /// the tree a fired dep re-matches depends on its side in the selector
    /// (RuleDeps): subject-side deps only at the element itself, descendant
    /// deps in its subtree, sibling deps around it (the parent zone).
    ///
    /// `parent_zones` — the parents of attr-written elements, and of
    /// inserted/detached/text-edited nodes. A structurally-depending rule
    /// (sibling combinators, :nth-*, :first/last/only, :empty) can flip at
    /// the changed element's siblings and their subtrees, which the
    /// element zone cannot see.
    ///
    /// Each set is capped independently; an overflow degrades only its own
    /// rules' re-match to document-wide.
    pub(crate) elem_zones: FxHashSet<NodeId>,
    pub(crate) parent_zones: FxHashSet<NodeId>,
    pub(crate) elem_zone_full: bool,
    pub(crate) parent_zone_full: bool,
    /// Set when a mutation path the registry cannot describe ran — the
    /// next sync rebuilds from scratch.
    pub(crate) full: bool,
}

impl MatchDirty {
    pub(crate) const STATE_KIND_FOCUS: u8 = 1 << 0;
    pub(crate) const STATE_KIND_HOVER: u8 = 1 << 1;
    pub(crate) const STATE_KIND_ACTIVE: u8 = 1 << 2;
    pub(crate) const STATE_KIND_OTHER: u8 = 1 << 3;
    pub(crate) const STATE_KIND_LIVE: u8 = 1 << 4;

    fn overflow_to_full(&mut self) {
        self.full = true;
        self.roots.clear();
        self.purge_roots.clear();
        self.state_nodes.clear();
        self.state_kinds = 0;
        self.state_ancestors = false;
        self.classes.clear();
        self.ids.clear();
        self.attrs.clear();
        self.elem_zones.clear();
        self.parent_zones.clear();
        self.elem_zone_full = true;
        self.parent_zone_full = true;
    }

    pub(crate) fn set_full(&mut self) {
        self.overflow_to_full();
    }

    pub(crate) fn clear(&mut self) {
        self.roots.clear();
        if self.roots.capacity() > 4096 {
            self.roots.shrink_to(512);
        }
        self.purge_roots.clear();
        if self.purge_roots.capacity() > 4096 {
            self.purge_roots.shrink_to(512);
        }
        self.freed = false;
        self.structure = false;
        self.state = false;
        self.state_nodes.clear();
        self.state_kinds = 0;
        self.state_ancestors = false;
        self.live = false;
        self.classes.clear();
        self.ids.clear();
        self.attrs.clear();
        self.elem_zones.clear();
        if self.elem_zones.capacity() > 512 {
            self.elem_zones.shrink_to(64);
        }
        self.parent_zones.clear();
        if self.parent_zones.capacity() > 512 {
            self.parent_zones.shrink_to(64);
        }
        self.elem_zone_full = false;
        self.parent_zone_full = false;
        self.full = false;
    }

    #[inline]
    pub(crate) fn has_state_change(&self) -> bool {
        self.state || !self.state_nodes.is_empty()
    }

    /// Record exact state-changed nodes with their `STATE_KIND_*` bitmask and
    /// whether ancestor-propagating pseudos can flip. Overflows cleanly to
    /// `self.state = true` past [`STATE_NODES_CAP`].
    pub(crate) fn note_state_nodes(&mut self, nodes: &[NodeId], kinds: u8, ancestors: bool) {
        if self.full || self.state {
            if (kinds & Self::STATE_KIND_LIVE) != 0 {
                self.live = true;
            }
            return;
        }
        if nodes.is_empty() {
            if ((self.state_kinds | kinds) & Self::STATE_KIND_LIVE) != 0 {
                self.live = true;
            }
            self.state = true;
            self.state_nodes.clear();
            self.state_kinds = 0;
            self.state_ancestors = false;
            return;
        }
        self.state_kinds |= kinds;
        self.state_ancestors |= ancestors;
        for &id in nodes {
            if self.state_nodes.contains(&id) {
                continue;
            }
            if self.state_nodes.len() >= STATE_NODES_CAP {
                if (self.state_kinds & Self::STATE_KIND_LIVE) != 0 {
                    self.live = true;
                }
                self.state = true;
                self.state_nodes.clear();
                self.state_kinds = 0;
                self.state_ancestors = false;
                return;
            }
            self.state_nodes.push(id);
        }
    }

    /// Record a scoped form-control live-state mutation (e.g. checkbox toggle or
    /// text input value edit on a non-radio leaf `<input>`) so `:hover`/`:focus`
    /// rules are skipped and `:checked`/`:valid` rules re-probe only the target's
    /// bounded reach instead of the entire document.
    pub(crate) fn note_live_node(&mut self, id: NodeId) {
        if self.full || (self.live && self.state) {
            return;
        }
        if self.state {
            self.live = true;
            return;
        }
        self.state_kinds |= Self::STATE_KIND_LIVE;
        self.state_ancestors = true;
        if self.state_nodes.last() == Some(&id) || self.state_nodes.contains(&id) {
            return;
        }
        if self.state_nodes.len() >= STATE_NODES_CAP {
            self.live = true;
            self.state = true;
            self.state_nodes.clear();
            self.state_kinds = 0;
            self.state_ancestors = false;
            return;
        }
        self.state_nodes.push(id);
    }

    pub(crate) fn any(&self) -> bool {
        self.full
            || self.freed
            || self.structure
            || self.has_state_change()
            || self.live
            || !self.roots.is_empty()
            || !self.purge_roots.is_empty()
            || !self.classes.is_empty()
            || !self.ids.is_empty()
            || !self.attrs.is_empty()
            || !self.elem_zones.is_empty()
            || !self.parent_zones.is_empty()
            || self.elem_zone_full
            || self.parent_zone_full
    }

    pub(crate) fn note_purge(&mut self, id: NodeId) {
        if self.full {
            return;
        }
        if self.purge_roots.last() == Some(&id) {
            return;
        }
        if self.purge_roots.len() >= DIRTY_NODE_VEC_CAP {
            self.set_full();
            return;
        }
        self.purge_roots.push(id);
    }

    pub(crate) fn inserted(&mut self, root: NodeId) {
        self.structure = true;
        if self.full {
            return;
        }
        if self.roots.len() >= DIRTY_NODE_VEC_CAP {
            self.overflow_to_full();
            return;
        }
        self.roots.push(root);
    }

    #[inline]
    pub(crate) fn inserted_slice(&mut self, roots: &[NodeId]) {
        if roots.is_empty() {
            return;
        }
        self.structure = true;
        if self.full {
            return;
        }
        if self.roots.len().saturating_add(roots.len()) > DIRTY_NODE_VEC_CAP {
            self.overflow_to_full();
            return;
        }
        self.roots.extend_from_slice(roots);
    }

    pub(crate) fn detached(&mut self, root: NodeId) {
        self.structure = true;
        if self.full {
            return;
        }
        if self.purge_roots.len() >= DIRTY_NODE_VEC_CAP {
            self.overflow_to_full();
            return;
        }
        self.purge_roots.push(root);
    }

    #[inline]
    pub(crate) fn detached_slice(&mut self, roots: &[NodeId]) {
        if roots.is_empty() {
            return;
        }
        self.structure = true;
        if self.full {
            return;
        }
        if self.purge_roots.len().saturating_add(roots.len()) > DIRTY_NODE_VEC_CAP {
            self.overflow_to_full();
            return;
        }
        self.purge_roots.extend_from_slice(roots);
    }

    /// Anchor the element zone at a written element and the parent zone at
    /// its parent — see [`MatchDirty::elem_zones`]. Deduplicates before
    /// checking the cap so repeated writes/inserts on one container do not
    /// overflow into a document-wide re-match.
    pub(crate) fn attr_zone(&mut self, elem: NodeId, parent: Option<NodeId>) {
        if self.full {
            return;
        }
        if !self.elem_zone_full {
            if self.elem_zones.len() < ZONE_ANCHOR_CAP {
                self.elem_zones.insert(elem);
            } else if !self.elem_zones.contains(&elem) {
                self.elem_zone_full = true;
            }
        }
        if let Some(p) = parent {
            self.parent_zone(p);
        }
    }

    /// Anchor the parent zone at `parent` (inserts, detaches, text edits).
    pub(crate) fn parent_zone(&mut self, parent: NodeId) {
        if self.full {
            return;
        }
        if !self.parent_zone_full {
            if self.parent_zones.len() < ZONE_ANCHOR_CAP {
                self.parent_zones.insert(parent);
            } else if !self.parent_zones.contains(&parent) {
                self.parent_zone_full = true;
            }
        }
    }

    /// One attribute write, old value read before it landed. A
    /// byte-identical rewrite changes nothing a selector can see.
    pub(crate) fn attr_change(&mut self, name: &str, old: Option<&str>, new: Option<&str>) {
        if self.full || old == new {
            return;
        }
        #[inline]
        fn push_unique_lower(dst: &mut Vec<String>, raw: &str) {
            if dst
                .iter()
                .rev()
                .take(64)
                .any(|e| e.eq_ignore_ascii_case(raw))
            {
                return;
            }
            dst.push(raw.to_ascii_lowercase());
        }
        if self.attrs.len() >= DIRTY_VEC_CAP
            || self.classes.len() >= DIRTY_VEC_CAP
            || self.ids.len() >= DIRTY_VEC_CAP
        {
            self.overflow_to_full();
            return;
        }
        // A qualified name (`xlink:href`) is matched by its local part.
        if let Some((_, local)) = name.rsplit_once(':') {
            push_unique_lower(&mut self.attrs, local);
        }
        if name.eq_ignore_ascii_case("class") {
            let old_s = old.unwrap_or("").trim_ascii();
            let new_s = new.unwrap_or("").trim_ascii();
            if old_s.is_empty() {
                for tok in new_s.split_ascii_whitespace() {
                    push_unique_lower(&mut self.classes, tok);
                }
            } else if new_s.is_empty() {
                for tok in old_s.split_ascii_whitespace() {
                    push_unique_lower(&mut self.classes, tok);
                }
            } else if !old_s.bytes().any(|b| b.is_ascii_whitespace())
                && !new_s.bytes().any(|b| b.is_ascii_whitespace())
            {
                if old_s != new_s {
                    push_unique_lower(&mut self.classes, old_s);
                    push_unique_lower(&mut self.classes, new_s);
                }
            } else {
                let a: FxHashSet<&str> = old_s.split_ascii_whitespace().collect();
                let b: FxHashSet<&str> = new_s.split_ascii_whitespace().collect();
                for tok in a.symmetric_difference(&b) {
                    push_unique_lower(&mut self.classes, tok);
                }
            }
        } else if name.eq_ignore_ascii_case("id") {
            for v in [old, new].into_iter().flatten() {
                push_unique_lower(&mut self.ids, v);
            }
        }
        push_unique_lower(&mut self.attrs, name);
        if self.attrs.len() > DIRTY_VEC_CAP
            || self.classes.len() > DIRTY_VEC_CAP
            || self.ids.len() > DIRTY_VEC_CAP
        {
            self.overflow_to_full();
        }
    }
}

/// Minimal candidate zone shape needed to re-match a state-dependent CSS rule
/// around a known set of changed/active anchor node(s).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StateRuleReach {
    /// Rule does not depend on any state kind in the active mask.
    None,
    /// Re-probe only the anchor node(s) themselves.
    Nodes,
    /// Re-probe the anchor node(s) and their composed ancestors up to scope root.
    Ancestors,
    /// Re-probe the anchor node(s) and direct children of each anchor's parent.
    ParentChildren,
    /// Re-probe the anchor node(s) and their inclusive subtrees.
    Subtree,
    /// Re-probe composed ancestors of anchor(s) plus direct children of their parents.
    AncestorsParentChildren,
    /// Re-probe each anchor's parent subtree (or anchor's subtree if no parent in scope).
    ParentSubtree,
    /// Must fall back to wide document/iframe re-probe.
    Wide,
}

impl StateRuleReach {
    pub(super) const SCOPED: [Self; 6] = [
        Self::Nodes,
        Self::Ancestors,
        Self::ParentChildren,
        Self::Subtree,
        Self::AncestorsParentChildren,
        Self::ParentSubtree,
    ];

    #[inline]
    pub(super) fn bucket_idx(self) -> usize {
        match self {
            Self::Nodes => 0,
            Self::Ancestors => 1,
            Self::ParentChildren => 2,
            Self::Subtree => 3,
            Self::AncestorsParentChildren => 4,
            Self::ParentSubtree => 5,
            Self::None | Self::Wide => unreachable!(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CombReach {
    SelfOnly,
    SibOnly,
    DescOnly,
    SibDesc,
}

impl CombReach {
    #[inline]
    fn step_desc(self) -> Self {
        Self::DescOnly
    }

    #[inline]
    fn step_sib(self) -> Self {
        match self {
            Self::SelfOnly | Self::SibOnly => Self::SibOnly,
            Self::DescOnly | Self::SibDesc => Self::SibDesc,
        }
    }

    #[inline]
    fn bit(self) -> u8 {
        match self {
            Self::SelfOnly => 1 << 0,
            Self::DescOnly => 1 << 1,
            Self::SibOnly => 1 << 2,
            Self::SibDesc => 1 << 3,
        }
    }
}

#[inline]
fn state_pseudo_kind_and_anc(pc: &PseudoClass) -> (u8, bool) {
    match pc {
        PseudoClass::Focus | PseudoClass::FocusVisible => (MatchDirty::STATE_KIND_FOCUS, false),
        PseudoClass::FocusWithin => (MatchDirty::STATE_KIND_FOCUS, true),
        PseudoClass::Hover => (MatchDirty::STATE_KIND_HOVER, true),
        PseudoClass::Active => (MatchDirty::STATE_KIND_ACTIVE, true),
        PseudoClass::Valid | PseudoClass::Invalid => (
            MatchDirty::STATE_KIND_OTHER | MatchDirty::STATE_KIND_LIVE,
            true,
        ),
        PseudoClass::UserValid | PseudoClass::UserInvalid => (
            MatchDirty::STATE_KIND_OTHER | MatchDirty::STATE_KIND_LIVE,
            true,
        ),
        PseudoClass::Checked
        | PseudoClass::Indeterminate
        | PseudoClass::PlaceholderShown
        | PseudoClass::InRange
        | PseudoClass::OutOfRange => (MatchDirty::STATE_KIND_LIVE, false),
        PseudoClass::Dir(_) => (MatchDirty::STATE_KIND_LIVE, true),
        PseudoClass::Open => (
            MatchDirty::STATE_KIND_OTHER | MatchDirty::STATE_KIND_LIVE,
            false,
        ),
        PseudoClass::Target
        | PseudoClass::PopoverOpen
        | PseudoClass::Modal
        | PseudoClass::ToolFormActive
        | PseudoClass::ToolSubmitActive
        | PseudoClass::Defined
        | PseudoClass::State(_)
        | PseudoClass::Autofill
        | PseudoClass::Fullscreen
        | PseudoClass::PictureInPicture
        | PseudoClass::Playing
        | PseudoClass::Paused
        | PseudoClass::Seeking
        | PseudoClass::Buffering
        | PseudoClass::Stalled
        | PseudoClass::VolumeLocked
        | PseudoClass::Muted => (MatchDirty::STATE_KIND_OTHER, false),
        _ => (0, false),
    }
}

fn finish_state_reach(
    force_wide: bool,
    matched_any: bool,
    needs_anc: bool,
    reach_bits: u8,
) -> StateRuleReach {
    if force_wide {
        return StateRuleReach::Wide;
    }
    if !matched_any {
        return StateRuleReach::None;
    }
    const SELF_BIT: u8 = 1 << 0;
    const DESC_BIT: u8 = 1 << 1;
    const SIB_BIT: u8 = 1 << 2;
    const SIB_DESC_BIT: u8 = 1 << 3;
    if needs_anc {
        if (reach_bits & (DESC_BIT | SIB_DESC_BIT)) != 0 {
            StateRuleReach::Wide
        } else if (reach_bits & SIB_BIT) != 0 {
            StateRuleReach::AncestorsParentChildren
        } else {
            let _ = SELF_BIT;
            StateRuleReach::Ancestors
        }
    } else if (reach_bits & SIB_DESC_BIT) != 0
        || ((reach_bits & DESC_BIT) != 0 && (reach_bits & SIB_BIT) != 0)
    {
        StateRuleReach::ParentSubtree
    } else if (reach_bits & DESC_BIT) != 0 {
        StateRuleReach::Subtree
    } else if (reach_bits & SIB_BIT) != 0 {
        StateRuleReach::ParentChildren
    } else {
        StateRuleReach::Nodes
    }
}

/// Precomputed 8-byte summary of a rule's state-kind and live-control
/// dependencies so scoped state/live syncs classify reach in O(1) bitwise ops
/// instead of re-walking Servo `SelectorList` ASTs on every toggle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct StateRuleInfo {
    /// Per-state-kind (`0..5`: FOCUS, HOVER, ACTIVE, OTHER, LIVE) 4-bit
    /// combinator reach mask (`SELF | DESC | SIB | SIB_DESC`).
    reach_by_kind: [u8; 5],
    /// 5-bit mask of which state kinds have an ancestor-propagating pseudo.
    anc_kinds: u8,
    /// Bit 7 (`0x80`): unconditionally `Wide` (`zone_unsafe`, `:has`, `::part`, `::slotted`).
    /// Bit 4 (`STATE_KIND_LIVE`): `Wide` when `LIVE` is active (`:host-context`, `:host-has`).
    force_wide_mask: u8,
    /// True iff [`rule_depends_on_live_control`] is true for this rule.
    live_control: bool,
}

impl StateRuleInfo {
    const FORCE_WIDE_ALWAYS: u8 = 0x80;

    #[inline]
    pub(super) fn reach_for(self, active_kinds: u8, ancestors_changed: bool) -> StateRuleReach {
        if (self.force_wide_mask & (Self::FORCE_WIDE_ALWAYS | active_kinds)) != 0 {
            return StateRuleReach::Wide;
        }
        let mut bits = 0u8;
        let mut mask = active_kinds & 0x1F;
        while mask != 0 {
            let b = mask.trailing_zeros() as usize;
            bits |= self.reach_by_kind[b];
            mask &= mask - 1;
        }
        if bits == 0 {
            return StateRuleReach::None;
        }
        let needs_anc = ancestors_changed && (self.anc_kinds & active_kinds) != 0;
        finish_state_reach(false, true, needs_anc, bits)
    }

    #[inline]
    pub(super) fn depends_on_live(self) -> bool {
        self.live_control
    }
}

/// Precompute [`StateRuleInfo`] once at rule-index compilation time.
/// Guaranteed identical to [`classify_state_rule_for_kinds`] and
/// [`rule_depends_on_live_control`] across every `(active_kinds, ancestors_changed)`.
pub(super) fn compute_state_rule_info(rule: &CompiledRule) -> StateRuleInfo {
    if rule.dep_flags.zone_unsafe() {
        return StateRuleInfo {
            reach_by_kind: [0; 5],
            anc_kinds: 0,
            force_wide_mask: StateRuleInfo::FORCE_WIDE_ALWAYS,
            live_control: true,
        };
    }
    struct Acc {
        info: StateRuleInfo,
    }
    impl Acc {
        fn visit_list(&mut self, list: &SelectorList<DitingSelector>, reach: CombReach) {
            for sel in list.slice() {
                self.visit_sel(sel, reach);
            }
        }
        fn visit_sel(&mut self, sel: &Selector<DitingSelector>, mut reach: CombReach) {
            for c in sel.iter_raw_match_order() {
                match c {
                    Component::Combinator(comb) => match comb {
                        Combinator::Child | Combinator::Descendant => reach = reach.step_desc(),
                        Combinator::NextSibling | Combinator::LaterSibling => {
                            reach = reach.step_sib()
                        }
                        Combinator::PseudoElement => {}
                        Combinator::SlotAssignment | Combinator::Part => {
                            self.info.force_wide_mask |= StateRuleInfo::FORCE_WIDE_ALWAYS;
                        }
                    },
                    Component::Has(_) => {
                        self.info.force_wide_mask |= StateRuleInfo::FORCE_WIDE_ALWAYS;
                        self.info.live_control = true;
                    }
                    Component::Negation(l) | Component::Is(l) | Component::Where(l) => {
                        self.visit_list(l, reach);
                    }
                    Component::NthOf(nth) => {
                        let sib_reach = reach.step_sib();
                        for s in nth.selectors() {
                            self.visit_sel(s, sib_reach);
                        }
                    }
                    Component::NonTSPseudoClass(pc) => {
                        match pc {
                            PseudoClass::HostContext(l) => {
                                self.info.force_wide_mask |= MatchDirty::STATE_KIND_LIVE;
                                if list_reads_live_only(l) {
                                    self.info.live_control = true;
                                }
                            }
                            PseudoClass::HostHas(_) => {
                                self.info.force_wide_mask |= MatchDirty::STATE_KIND_LIVE;
                                self.info.live_control = true;
                            }
                            _ => {}
                        }
                        let (kind, anc) = state_pseudo_kind_and_anc(pc);
                        if kind != 0 {
                            let rbit = reach.bit();
                            let mut m = kind & 0x1F;
                            while m != 0 {
                                let b = m.trailing_zeros() as usize;
                                self.info.reach_by_kind[b] |= rbit;
                                m &= m - 1;
                            }
                            if anc {
                                self.info.anc_kinds |= kind;
                            }
                            if (kind & MatchDirty::STATE_KIND_LIVE) != 0 {
                                self.info.live_control = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    fn list_reads_live_only(list: &SelectorList<DitingSelector>) -> bool {
        list.slice().iter().any(sel_reads_live_only)
    }
    fn sel_reads_live_only(sel: &Selector<DitingSelector>) -> bool {
        for c in sel.iter_raw_match_order() {
            match c {
                Component::NonTSPseudoClass(pc) => match pc {
                    PseudoClass::HostContext(l) if list_reads_live_only(l) => return true,
                    PseudoClass::HostHas(_) => return true,
                    _ if (state_pseudo_kind_and_anc(pc).0 & MatchDirty::STATE_KIND_LIVE) != 0 => {
                        return true;
                    }
                    _ => {}
                },
                Component::Negation(l) | Component::Is(l) | Component::Where(l)
                    if list_reads_live_only(l) =>
                {
                    return true;
                }
                Component::NthOf(nth) if nth.selectors().iter().any(sel_reads_live_only) => {
                    return true;
                }
                Component::Has(_) => return true,
                _ => {}
            }
        }
        false
    }
    let mut acc = Acc {
        info: StateRuleInfo::default(),
    };
    rule.for_each_selector_list(|list| acc.visit_list(list, CombReach::SelfOnly));
    acc.info
}

/// True iff `rule` can flip when a form control's live state (`live_value`,
/// `live_checked`, `live_indeterminate`) changes. Excludes static attribute-only
/// `wild` pseudos (`:disabled`, `:enabled`, `:read-only`, `:read-write`, `:lang`,
/// `:link`, `:visited`, `:root`, `:required`, `:optional`, `:default`).
#[cfg(test)]
pub(super) fn rule_depends_on_live_control(rule: &CompiledRule) -> bool {
    if rule.dep_flags.zone_unsafe() {
        return true;
    }
    fn list_reads_live(list: &SelectorList<DitingSelector>) -> bool {
        list.slice().iter().any(sel_reads_live)
    }
    fn sel_reads_live(sel: &Selector<DitingSelector>) -> bool {
        for c in sel.iter_raw_match_order() {
            match c {
                Component::NonTSPseudoClass(pc) => match pc {
                    PseudoClass::Checked
                    | PseudoClass::Indeterminate
                    | PseudoClass::PlaceholderShown
                    | PseudoClass::InRange
                    | PseudoClass::OutOfRange
                    | PseudoClass::Dir(_)
                    | PseudoClass::Open
                    | PseudoClass::Valid
                    | PseudoClass::Invalid
                    | PseudoClass::UserValid
                    | PseudoClass::UserInvalid => return true,
                    PseudoClass::HostContext(l) => {
                        if list_reads_live(l) {
                            return true;
                        }
                    }
                    PseudoClass::HostHas(_) => return true,
                    _ => {}
                },
                Component::Negation(l) | Component::Is(l) | Component::Where(l) => {
                    if list_reads_live(l) {
                        return true;
                    }
                }
                Component::NthOf(nth) => {
                    if nth.selectors().iter().any(sel_reads_live) {
                        return true;
                    }
                }
                Component::Has(_) => return true,
                _ => {}
            }
        }
        false
    }
    let mut found = false;
    rule.for_each_selector_list(|list| {
        if !found && list_reads_live(list) {
            found = true;
        }
    });
    found
}

/// Classify the minimal re-probe zone required for a non-`zone_unsafe` rule
/// when only scoped `dirty.state_nodes` (with bitmask `active_kinds` and
/// `ancestors_changed`) flipped.
#[cfg(test)]
pub(super) fn classify_state_rule_for_kinds(
    rule: &CompiledRule,
    active_kinds: u8,
    ancestors_changed: bool,
) -> StateRuleReach {
    if rule.dep_flags.zone_unsafe() {
        return StateRuleReach::Wide;
    }
    struct Acc {
        active_kinds: u8,
        ancestors_changed: bool,
        matched_any: bool,
        needs_anc: bool,
        reach_bits: u8,
        force_wide: bool,
    }
    impl Acc {
        fn visit_list(&mut self, list: &SelectorList<DitingSelector>, reach: CombReach) {
            for sel in list.slice() {
                self.visit_sel(sel, reach);
                if self.force_wide {
                    return;
                }
            }
        }
        fn visit_sel(&mut self, sel: &Selector<DitingSelector>, mut reach: CombReach) {
            for c in sel.iter_raw_match_order() {
                match c {
                    Component::Combinator(comb) => match comb {
                        Combinator::Child | Combinator::Descendant => reach = reach.step_desc(),
                        Combinator::NextSibling | Combinator::LaterSibling => {
                            reach = reach.step_sib()
                        }
                        Combinator::PseudoElement => {}
                        Combinator::SlotAssignment | Combinator::Part => {
                            self.force_wide = true;
                            return;
                        }
                    },
                    Component::Has(_) => {
                        self.force_wide = true;
                        return;
                    }
                    Component::Negation(l) | Component::Is(l) | Component::Where(l) => {
                        self.visit_list(l, reach);
                    }
                    Component::NthOf(nth) => {
                        let sib_reach = reach.step_sib();
                        for s in nth.selectors() {
                            self.visit_sel(s, sib_reach);
                        }
                    }
                    Component::NonTSPseudoClass(pc) => {
                        if (self.active_kinds & MatchDirty::STATE_KIND_LIVE) != 0
                            && matches!(pc, PseudoClass::HostContext(_) | PseudoClass::HostHas(_))
                        {
                            self.force_wide = true;
                            return;
                        }
                        let (kind, anc) = state_pseudo_kind_and_anc(pc);
                        if (kind & self.active_kinds) != 0 {
                            self.matched_any = true;
                            if anc && self.ancestors_changed {
                                self.needs_anc = true;
                            }
                            self.reach_bits |= reach.bit();
                        }
                    }
                    _ => {}
                }
                if self.force_wide {
                    return;
                }
            }
        }
    }
    let mut acc = Acc {
        active_kinds,
        ancestors_changed,
        matched_any: false,
        needs_anc: false,
        reach_bits: 0,
        force_wide: false,
    };
    rule.for_each_selector_list(|list| {
        if !acc.force_wide {
            acc.visit_list(list, CombReach::SelfOnly);
        }
    });
    finish_state_reach(
        acc.force_wide,
        acc.matched_any,
        acc.needs_anc,
        acc.reach_bits,
    )
}

/// For a rule whose `rule_req_state` already guarantees every sub-selector
/// carries a top-level interaction pseudo for `anchor_kind`
/// (`STATE_KIND_FOCUS`, `STATE_KIND_HOVER`, or `STATE_KIND_ACTIVE`), compute
/// the exact candidate reach from the single live anchor node — even when
/// `dirty.state == true` (unscoped).
pub(super) fn classify_required_state_anchor(
    rule: &CompiledRule,
    anchor_kind: u8,
    active_self_only: bool,
) -> StateRuleReach {
    if rule.dep_flags.zone_unsafe() {
        return StateRuleReach::Wide;
    }
    let mut saw_any_sel = false;
    let mut needs_anc = false;
    let mut reach_bits = 0u8;
    let mut force_wide = false;

    rule.for_each_selector_list(|list| {
        for sel in list.slice() {
            if force_wide {
                return;
            }
            saw_any_sel = true;
            let mut reach = CombReach::SelfOnly;
            let mut found_in_comp = false;
            let mut comp_has_direct = false;
            let mut comp_has_anc = false;
            let mut found_reach = CombReach::SelfOnly;

            for c in sel.iter_raw_match_order() {
                match c {
                    Component::Combinator(comb) => {
                        if found_in_comp {
                            break;
                        }
                        match comb {
                            Combinator::Child | Combinator::Descendant => reach = reach.step_desc(),
                            Combinator::NextSibling | Combinator::LaterSibling => {
                                reach = reach.step_sib()
                            }
                            Combinator::PseudoElement => {}
                            Combinator::SlotAssignment | Combinator::Part => {
                                force_wide = true;
                                return;
                            }
                        }
                    }
                    Component::NonTSPseudoClass(pc) => {
                        let hit = match anchor_kind {
                            MatchDirty::STATE_KIND_FOCUS => match pc {
                                PseudoClass::Focus | PseudoClass::FocusVisible => Some(false),
                                PseudoClass::FocusWithin => Some(true),
                                _ => None,
                            },
                            MatchDirty::STATE_KIND_HOVER => {
                                matches!(pc, PseudoClass::Hover).then_some(true)
                            }
                            MatchDirty::STATE_KIND_ACTIVE => {
                                matches!(pc, PseudoClass::Active).then_some(!active_self_only)
                            }
                            _ => None,
                        };
                        if let Some(is_anc) = hit {
                            found_in_comp = true;
                            found_reach = reach;
                            if is_anc {
                                comp_has_anc = true;
                            } else {
                                comp_has_direct = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !found_in_comp {
                force_wide = true;
                return;
            }
            if !comp_has_direct && comp_has_anc {
                needs_anc = true;
            }
            reach_bits |= found_reach.bit();
        }
    });

    finish_state_reach(force_wide, saw_any_sel, needs_anc, reach_bits)
}

#[inline]
fn is_live_inner(inner: &DomTreeInner, nid: NodeId) -> bool {
    let i = nid.index();
    inner.generations.get(i).copied() == Some(nid.generation())
        && inner.nodes.get(i).is_some_and(Option::is_some)
}

fn attached_in_scope(inner: &DomTreeInner, nid: NodeId, scope_root: Option<NodeId>) -> bool {
    let mut cur = Some(nid);
    for _ in 0..=inner.nodes.len() {
        let Some(c) = cur else { return false };
        if inner.generations.get(c.index()).copied() != Some(c.generation()) {
            return false;
        }
        let Some(node) = inner.nodes.get(c.index()).and_then(Option::as_ref) else {
            return false;
        };
        match scope_root {
            Some(r) if c == r => return true,
            None if c == inner.document || inner.shadow_roots.contains_key(&c) => return true,
            _ => {}
        }
        cur = node
            .parent
            .or_else(|| inner.shadow_roots.get(&c).map(|sr| sr.host));
    }
    false
}

/// Build the exact bounded `(seen_slots, sorted_node_ids)` probe zone for
/// `seeds` under `reach` (scoped to `scope_root`, or main document when
/// `None`). Returns `None` iff the zone exceeds `budget` or an enclosing
/// ancestor outside a connected `scope_root` forces a wide re-probe.
pub(super) fn collect_state_zone(
    tree: &DomTree,
    seeds: &[NodeId],
    scope_root: Option<NodeId>,
    root_is_detached: bool,
    budget: usize,
    reach: StateRuleReach,
) -> Option<(FxHashSet<usize>, Vec<NodeId>)> {
    if matches!(reach, StateRuleReach::Wide) {
        return None;
    }
    if matches!(reach, StateRuleReach::None) || seeds.is_empty() {
        return Some((FxHashSet::default(), Vec::new()));
    }
    let inner = tree.borrow_inner();
    let max_nodes = inner.nodes.len();
    let root_parent = match scope_root {
        Some(r) if !root_is_detached => inner
            .nodes
            .get(r.index())
            .and_then(Option::as_ref)
            .and_then(|n| n.parent),
        _ => None,
    };

    let mut base_nodes: Vec<NodeId> = Vec::new();
    let mut base_seen: FxHashSet<usize> = FxHashSet::default();
    let want_anc = matches!(
        reach,
        StateRuleReach::Ancestors | StateRuleReach::AncestorsParentChildren
    );

    for &seed in seeds {
        if !is_live_inner(&inner, seed) {
            continue;
        }
        if !attached_in_scope(&inner, seed, scope_root) {
            if let Some(r) = scope_root
                && !root_is_detached
                && attached_in_scope(&inner, r, Some(seed))
            {
                match reach {
                    StateRuleReach::Subtree | StateRuleReach::ParentSubtree => return None,
                    StateRuleReach::ParentChildren | StateRuleReach::AncestorsParentChildren
                        if root_parent == Some(seed) =>
                    {
                        return None;
                    }
                    _ => {}
                }
            }
            continue;
        }
        if want_anc {
            let mut cur = Some(seed);
            for _ in 0..=max_nodes {
                let Some(c) = cur else { break };
                let Some(node) = inner.nodes.get(c.index()).and_then(Option::as_ref) else {
                    break;
                };
                if node.is_element() && base_seen.insert(c.index()) {
                    base_nodes.push(c);
                }
                if Some(c) == scope_root || (scope_root.is_none() && c == inner.document) {
                    break;
                }
                cur = node.parent.or_else(|| {
                    inner
                        .shadow_roots
                        .get(&c)
                        .map(|sr| sr.host)
                        .filter(|&h| scope_root.is_some() || attached_in_scope(&inner, h, None))
                });
            }
        } else if inner
            .nodes
            .get(seed.index())
            .and_then(Option::as_ref)
            .is_some_and(|n| n.is_element())
            && base_seen.insert(seed.index())
        {
            base_nodes.push(seed);
        }
    }

    let mut seen: FxHashSet<usize> = FxHashSet::default();
    let mut ids: Vec<NodeId> = Vec::new();
    let mark_elem = |nid: NodeId, seen: &mut FxHashSet<usize>, ids: &mut Vec<NodeId>| -> bool {
        if inner
            .nodes
            .get(nid.index())
            .and_then(Option::as_ref)
            .is_some_and(|n| n.is_element())
            && seen.insert(nid.index())
        {
            ids.push(nid);
            if ids.len() > budget {
                return false;
            }
        }
        true
    };

    let push_subtree =
        |start: NodeId, seen: &mut FxHashSet<usize>, ids: &mut Vec<NodeId>| -> bool {
            if !mark_elem(start, seen, ids) {
                return false;
            }
            let mut stack = Vec::new();
            let mut shadow_queue = Vec::new();
            let mut visited_sr: FxHashSet<NodeId> = FxHashSet::default();
            if let Some(&sr) = inner.shadow_roots_by_host.get(&start) {
                shadow_queue.push(sr);
            }
            let push_kids = |pid: NodeId, stack: &mut Vec<NodeId>| {
                let mut c = inner
                    .nodes
                    .get(pid.index())
                    .and_then(Option::as_ref)
                    .and_then(|n| n.last_child);
                let mut steps = 0usize;
                while let Some(cid) = c {
                    steps += 1;
                    if steps > max_nodes {
                        break;
                    }
                    stack.push(cid);
                    c = inner
                        .nodes
                        .get(cid.index())
                        .and_then(Option::as_ref)
                        .and_then(|n| n.prev_sibling);
                }
            };
            push_kids(start, &mut stack);
            let mut steps = 0usize;
            loop {
                while let Some(cur) = stack.pop() {
                    steps += 1;
                    if steps > max_nodes {
                        return false;
                    }
                    if !mark_elem(cur, seen, ids) {
                        return false;
                    }
                    if let Some(&sr) = inner.shadow_roots_by_host.get(&cur) {
                        shadow_queue.push(sr);
                    }
                    push_kids(cur, &mut stack);
                }
                let Some(sr) = shadow_queue.pop() else {
                    break;
                };
                if !visited_sr.insert(sr) || !is_live_inner(&inner, sr) {
                    continue;
                }
                push_kids(sr, &mut stack);
            }
            true
        };

    for &b in &base_nodes {
        match reach {
            StateRuleReach::Nodes | StateRuleReach::Ancestors => {
                if !mark_elem(b, &mut seen, &mut ids) {
                    return None;
                }
            }
            StateRuleReach::ParentChildren | StateRuleReach::AncestorsParentChildren => {
                if !mark_elem(b, &mut seen, &mut ids) {
                    return None;
                }
                if Some(b) != scope_root
                    && let Some(p) = inner
                        .nodes
                        .get(b.index())
                        .and_then(Option::as_ref)
                        .and_then(|n| n.parent)
                    && attached_in_scope(&inner, p, scope_root)
                {
                    let mut c = inner
                        .nodes
                        .get(p.index())
                        .and_then(Option::as_ref)
                        .and_then(|n| n.first_child);
                    let mut steps = 0usize;
                    while let Some(cid) = c {
                        steps += 1;
                        if steps > max_nodes {
                            break;
                        }
                        if !mark_elem(cid, &mut seen, &mut ids) {
                            return None;
                        }
                        c = inner
                            .nodes
                            .get(cid.index())
                            .and_then(Option::as_ref)
                            .and_then(|n| n.next_sibling);
                    }
                }
            }
            StateRuleReach::Subtree => {
                if !push_subtree(b, &mut seen, &mut ids) {
                    return None;
                }
            }
            StateRuleReach::ParentSubtree => {
                let target = if Some(b) != scope_root
                    && let Some(p) = inner
                        .nodes
                        .get(b.index())
                        .and_then(Option::as_ref)
                        .and_then(|n| n.parent)
                    && attached_in_scope(&inner, p, scope_root)
                {
                    p
                } else {
                    b
                };
                if !push_subtree(target, &mut seen, &mut ids) {
                    return None;
                }
            }
            StateRuleReach::None | StateRuleReach::Wide => {}
        }
    }

    ids.sort_unstable_by_key(|n| n.index());
    Some((seen, ids))
}

/// Resolve per-reach scoped state rule buckets into bounded `(rules, seen, ids)`
/// reprobe zones, demoting any over-budget or enclosing-ancestor bucket to `wide`.
pub(super) fn resolve_state_buckets(
    tree: &DomTree,
    seeds: &[NodeId],
    scope_root: Option<NodeId>,
    root_is_detached: bool,
    budget: usize,
    buckets: [Vec<usize>; 6],
    wide: &mut Vec<usize>,
) -> Vec<(Vec<usize>, FxHashSet<usize>, Vec<NodeId>)> {
    let mut out = Vec::new();
    for (i, mut rules) in buckets.into_iter().enumerate() {
        if rules.is_empty() {
            continue;
        }
        match collect_state_zone(
            tree,
            seeds,
            scope_root,
            root_is_detached,
            budget,
            StateRuleReach::SCOPED[i],
        ) {
            Some((seen, ids)) => {
                if !ids.is_empty() {
                    out.push((rules, seen, ids));
                }
            }
            None => wide.append(&mut rules),
        }
    }
    out
}

pub(super) type AnchoredStateBucket = (Vec<usize>, Vec<NodeId>);

/// Partition wide rules (already filtered for live `active_state`) into
/// anchor-bounded `(rules, sorted_candidates)` buckets around the tree's live
/// focused/active/hovered target(s) plus the remaining un-anchorable wide rules.
///
/// `rules_req` yields `(rule_idx, req_kinds)` in strictly ascending `rule_idx`
/// order, where `req_kinds` uses `MatchDirty::STATE_KIND_{FOCUS,ACTIVE,HOVER}`.
pub(super) fn partition_anchored_state_rules(
    tree: &DomTree,
    rules_req: &[(usize, u8)],
    rules_slice: &[CompiledRule],
    scope_root: Option<NodeId>,
    root_is_detached: bool,
    budget: usize,
) -> (Vec<AnchoredStateBucket>, Vec<usize>) {
    let focus_seed = tree.focused_node();
    let hover_seed = tree.hovered_node();
    let active_self_only = tree.active_self_only();
    let mut active_seeds = [NodeId::new(0); 2];
    let mut active_len = 0usize;
    if let Some(a) = tree.active_node() {
        active_seeds[active_len] = a;
        active_len += 1;
    }
    if !active_self_only
        && let Some(c) = tree.active_control()
        && (active_len == 0 || active_seeds[0] != c)
    {
        active_seeds[active_len] = c;
        active_len += 1;
    }

    let mut buckets: [[Vec<usize>; 6]; 3] = Default::default();
    let mut remaining_wide: Vec<usize> = Vec::new();
    for &(r, req_kinds) in rules_req {
        let (slot, kind) = if (req_kinds & MatchDirty::STATE_KIND_FOCUS) != 0 {
            (0usize, MatchDirty::STATE_KIND_FOCUS)
        } else if (req_kinds & MatchDirty::STATE_KIND_ACTIVE) != 0 {
            (1usize, MatchDirty::STATE_KIND_ACTIVE)
        } else if (req_kinds & MatchDirty::STATE_KIND_HOVER) != 0 {
            (2usize, MatchDirty::STATE_KIND_HOVER)
        } else {
            remaining_wide.push(r);
            continue;
        };
        match classify_required_state_anchor(&rules_slice[r], kind, active_self_only) {
            StateRuleReach::Wide | StateRuleReach::None => remaining_wide.push(r),
            reach => buckets[slot][reach.bucket_idx()].push(r),
        }
    }

    let focus_slice = focus_seed.as_slice();
    let active_slice = &active_seeds[..active_len];
    let hover_slice = hover_seed.as_slice();
    let seed_slices = [focus_slice, active_slice, hover_slice];

    let mut anchored: Vec<(Vec<usize>, Vec<NodeId>)> = Vec::new();
    for (slot, reach_buckets) in buckets.into_iter().enumerate() {
        let seeds = seed_slices[slot];
        for (i, mut rules) in reach_buckets.into_iter().enumerate() {
            if rules.is_empty() {
                continue;
            }
            match collect_state_zone(
                tree,
                seeds,
                scope_root,
                root_is_detached,
                budget,
                StateRuleReach::SCOPED[i],
            ) {
                Some((_, cands)) => anchored.push((rules, cands)),
                None => remaining_wide.append(&mut rules),
            }
        }
    }
    if remaining_wide.len() > 1 {
        remaining_wide.sort_unstable();
    }
    (anchored, remaining_wide)
}

/// Pass-2 rule routing buckets shared by main-document and within-root syncs.
#[derive(Default)]
pub(super) struct RoutedRules {
    pub(super) wide: Vec<usize>,
    pub(super) elem: Vec<usize>,
    pub(super) subtree: Vec<usize>,
    pub(super) parent: Vec<usize>,
    pub(super) parent_sub: Vec<usize>,
    pub(super) state_buckets: [Vec<usize>; 6],
}

/// Partition `affected` rules into wide, scoped-state, and attr/struct buckets.
#[allow(clippy::too_many_arguments)]
pub(super) fn route_affected_rules(
    rules: &[CompiledRule],
    deps: &super::rule_deps::RuleDepTables,
    dirty: &MatchDirty,
    affected: &[usize],
    fired_subj: &[bool],
    fired_desc: &[bool],
    fired_sib: &[bool],
    has_attr_keys: bool,
) -> RoutedRules {
    let mut out = RoutedRules::default();
    let scoped_state = !dirty.state && !dirty.state_nodes.is_empty();
    let live_wide =
        dirty.live || (dirty.state && (dirty.state_kinds & MatchDirty::STATE_KIND_LIVE) != 0);
    let scoped_live = scoped_state && (dirty.state_kinds & MatchDirty::STATE_KIND_LIVE) != 0;
    for &r in affected {
        let rule = &rules[r];
        let flags = rule.dep_flags;
        let has_live_or_wild = flags.live() || flags.wild();
        let state_info = if flags.state() || has_live_or_wild {
            deps.state_rule_info(r)
        } else {
            None
        };
        if flags.zone_unsafe()
            || (dirty.state && flags.state())
            || (live_wide
                && has_live_or_wild
                && state_info.is_some_and(StateRuleInfo::depends_on_live))
        {
            out.wide.push(r);
            continue;
        }
        let mut routed_state = false;
        if scoped_state
            && (flags.state() || (scoped_live && has_live_or_wild))
            && let Some(info) = state_info
        {
            match info.reach_for(dirty.state_kinds, dirty.state_ancestors) {
                StateRuleReach::Wide => {
                    out.wide.push(r);
                    continue;
                }
                StateRuleReach::None => {}
                reach => {
                    out.state_buckets[reach.bucket_idx()].push(r);
                    routed_state = true;
                }
            }
        }
        if (dirty.structure && flags.structural()) || fired_sib.get(r).copied().unwrap_or(false) {
            if flags.has_desc() {
                out.parent_sub.push(r);
            } else {
                out.parent.push(r);
            }
        } else if fired_desc.get(r).copied().unwrap_or(false)
            || (has_attr_keys && flags.wild() && flags.wild_inherited())
        {
            out.subtree.push(r);
        } else if !routed_state
            || fired_subj.get(r).copied().unwrap_or(false)
            || (has_attr_keys && flags.wild())
        {
            out.elem.push(r);
        }
    }
    out
}

/// Emit opcodes `2` (normal), `3` (`::before`), and `4` (`::after`) for newly
/// probed rule hits in strictly ascending rule-index order so downstream
/// `CachedNodeBuckets::apply_patch_op` appends in cascade order with minimal
/// per-slot sorting and zero growth reallocations.
pub(super) fn emit_scoped_hit_adds<F>(
    sub_hits: &HashMap<usize, Vec<(usize, u32)>>,
    sub_pseudo: &HashMap<usize, [Vec<(usize, u32)>; 2]>,
    on_patch: &mut F,
) where
    F: FnMut(u8, &[usize], &[usize], &[(usize, usize, u32)]),
{
    if !sub_hits.is_empty() {
        let total_norm: usize = sub_hits.values().map(Vec::len).sum();
        if total_norm > 0 {
            let mut add_norm: Vec<(usize, usize, u32)> = Vec::with_capacity(total_norm);
            if sub_hits.len() == 1 {
                if let Some((&ri, v)) = sub_hits.iter().next() {
                    for &(hi, spec) in v {
                        add_norm.push((hi, ri, spec));
                    }
                }
            } else {
                let mut keys: Vec<usize> = sub_hits.keys().copied().collect();
                keys.sort_unstable();
                for ri in keys {
                    for &(hi, spec) in &sub_hits[&ri] {
                        add_norm.push((hi, ri, spec));
                    }
                }
            }
            on_patch(2, &[], &[], &add_norm);
        }
    }
    if !sub_pseudo.is_empty() {
        let mut total_p0 = 0usize;
        let mut total_p1 = 0usize;
        for [a, b] in sub_pseudo.values() {
            total_p0 += a.len();
            total_p1 += b.len();
        }
        let mut add_p0: Vec<(usize, usize, u32)> = Vec::with_capacity(total_p0);
        let mut add_p1: Vec<(usize, usize, u32)> = Vec::with_capacity(total_p1);
        if sub_pseudo.len() == 1 {
            if let Some((&ri, [a, b])) = sub_pseudo.iter().next() {
                for &(hi, spec) in a {
                    add_p0.push((hi, ri, spec));
                }
                for &(hi, spec) in b {
                    add_p1.push((hi, ri, spec));
                }
            }
        } else {
            let mut keys: Vec<usize> = sub_pseudo.keys().copied().collect();
            keys.sort_unstable();
            for ri in keys {
                let [a, b] = &sub_pseudo[&ri];
                for &(hi, spec) in a {
                    add_p0.push((hi, ri, spec));
                }
                for &(hi, spec) in b {
                    add_p1.push((hi, ri, spec));
                }
            }
        }
        if !add_p0.is_empty() {
            on_patch(3, &[], &[], &add_p0);
        }
        if !add_p1.is_empty() {
            on_patch(4, &[], &[], &add_p1);
        }
    }
}

/// Append probed hit maps into `sets`.
pub(super) fn extend_rule_match_sets(
    sets: &mut RuleMatchSets,
    sub_hits: HashMap<usize, Vec<(usize, u32)>>,
    sub_pseudo: HashMap<usize, [Vec<(usize, u32)>; 2]>,
) {
    for (ri, v) in sub_hits {
        sets.hits.entry(ri).or_default().extend(v);
    }
    for (ri, [a, b]) in sub_pseudo {
        let t = sets.pseudo_hits.entry(ri).or_default();
        t[0].extend(a);
        t[1].extend(b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_rule_info_matches_classify_and_live_control_exact() {
        let selectors = [
            "a:hover",
            ".btn:focus .lbl",
            "input:checked ~ .menu",
            "input:checked ~ .lbl div span:nth-child(2)",
            "form:valid .ok",
            "form:invalid ~ .err span",
            "input:checked:hover",
            ".a:not(:checked) + .b",
            ":is(input:checked, .x:focus-within) .c",
            ":where(.x:active) ~ .y",
            "li:nth-child(2n of input:checked)",
            "div:has(input:checked)",
            ":host-context(.dark) .item",
            ":host-context(:checked) .item",
            "custom-el::part(btn):hover",
            "slot::slotted(input:checked)",
            "details:open > summary",
            "input:placeholder-shown + label",
            "input:in-range",
            "div:dir(rtl) span",
            "a:visited",
            "input:disabled",
            "button:focus-visible",
            "video:muted",
            ".box:target",
        ];
        for sel in selectors {
            let (rule, _) = super::super::rule_compile::compile_rule(sel);
            let info = compute_state_rule_info(&rule);
            assert_eq!(
                info.depends_on_live(),
                rule_depends_on_live_control(&rule),
                "depends_on_live mismatch for `{sel}`"
            );
            for kinds in 0u8..32u8 {
                for anc in [false, true] {
                    assert_eq!(
                        info.reach_for(kinds, anc),
                        classify_state_rule_for_kinds(&rule, kinds, anc),
                        "reach_for mismatch for `{sel}` kinds={kinds:#x} anc={anc}"
                    );
                }
            }
        }
    }

    #[test]
    fn dirty_vec_overflow_degrades_to_full_and_releases_vecs() {
        let mut d = MatchDirty::default();
        for i in 0..=DIRTY_NODE_VEC_CAP {
            d.inserted(NodeId::new(i as u32));
        }
        assert!(d.full);
        assert!(d.roots.is_empty());
        assert!(d.elem_zones.is_empty());

        let mut d2 = MatchDirty::default();
        for i in 0..=DIRTY_VEC_CAP {
            d2.attr_change("class", Some(&format!("a{i}")), Some(&format!("b{i}")));
        }
        assert!(d2.full);
        assert!(d2.classes.is_empty());
        assert!(d2.attrs.is_empty());

        let mut d3 = MatchDirty::default();
        assert!(!d3.any());
        d3.note_purge(NodeId::new(1));
        d3.note_purge(NodeId::new(1));
        assert_eq!(d3.purge_roots.len(), 1);
        assert!(d3.any());
        for i in 2..=(DIRTY_NODE_VEC_CAP + 2) {
            d3.note_purge(NodeId::new(i as u32));
        }
        assert!(d3.full);
        assert!(d3.purge_roots.is_empty());
        d3.clear();
        assert!(!d3.any());
    }

    #[test]
    fn state_nodes_dedup_and_overflow_degrades_to_unscoped_state() {
        let mut d = MatchDirty::default();
        assert!(!d.has_state_change());
        d.note_state_nodes(
            &[NodeId::new(1), NodeId::new(1)],
            MatchDirty::STATE_KIND_FOCUS,
            true,
        );
        assert!(d.has_state_change());
        assert!(!d.state);
        assert_eq!(d.state_nodes.len(), 1);
        assert_eq!(d.state_kinds, MatchDirty::STATE_KIND_FOCUS);
        assert!(d.state_ancestors);

        for i in 2..=(STATE_NODES_CAP + 5) {
            d.note_state_nodes(&[NodeId::new(i as u32)], MatchDirty::STATE_KIND_HOVER, true);
        }
        assert!(d.state);
        assert!(d.state_nodes.is_empty());
        assert_eq!(d.state_kinds, 0);
        assert!(!d.state_ancestors);
        assert!(d.any());
    }

    #[test]
    fn state_rule_reach_and_live_control_classification() {
        use super::super::rule_compile::compile_rule_for_probe;

        let f = MatchDirty::STATE_KIND_FOCUS;
        let h = MatchDirty::STATE_KIND_HOVER;
        let a = MatchDirty::STATE_KIND_ACTIVE;

        let r_focus = compile_rule_for_probe("input:focus");
        assert_eq!(
            classify_state_rule_for_kinds(&r_focus, f, true),
            StateRuleReach::Nodes
        );
        assert_eq!(
            classify_state_rule_for_kinds(&r_focus, h, true),
            StateRuleReach::None
        );
        assert_eq!(
            classify_required_state_anchor(&r_focus, f, false),
            StateRuleReach::Nodes
        );

        let r_focus_sib = compile_rule_for_probe("input:focus + label");
        assert_eq!(
            classify_state_rule_for_kinds(&r_focus_sib, f, true),
            StateRuleReach::ParentChildren
        );
        assert_eq!(
            classify_required_state_anchor(&r_focus_sib, f, false),
            StateRuleReach::ParentChildren
        );

        let r_focus_desc = compile_rule_for_probe(".box:focus .child");
        assert_eq!(
            classify_state_rule_for_kinds(&r_focus_desc, f, true),
            StateRuleReach::Subtree
        );
        assert_eq!(
            classify_required_state_anchor(&r_focus_desc, f, false),
            StateRuleReach::Subtree
        );

        let r_focus_sib_desc = compile_rule_for_probe(".a:focus + .b .c");
        assert_eq!(
            classify_state_rule_for_kinds(&r_focus_sib_desc, f, true),
            StateRuleReach::ParentSubtree
        );
        assert_eq!(
            classify_required_state_anchor(&r_focus_sib_desc, f, false),
            StateRuleReach::ParentSubtree
        );

        let r_fw = compile_rule_for_probe(".form:focus-within");
        assert_eq!(
            classify_state_rule_for_kinds(&r_fw, f, true),
            StateRuleReach::Ancestors
        );
        assert_eq!(
            classify_state_rule_for_kinds(&r_fw, f, false),
            StateRuleReach::Nodes
        );
        assert_eq!(
            classify_required_state_anchor(&r_fw, f, false),
            StateRuleReach::Ancestors
        );

        let r_fw_desc = compile_rule_for_probe(".form:focus-within .err");
        assert_eq!(
            classify_state_rule_for_kinds(&r_fw_desc, f, true),
            StateRuleReach::Wide
        );
        assert_eq!(
            classify_required_state_anchor(&r_fw_desc, f, false),
            StateRuleReach::Wide
        );

        let r_not_focus = compile_rule_for_probe("button:not(:focus)");
        assert_eq!(
            classify_state_rule_for_kinds(&r_not_focus, f, true),
            StateRuleReach::Nodes
        );

        let r_active = compile_rule_for_probe("button:active");
        assert_eq!(
            classify_required_state_anchor(&r_active, a, true),
            StateRuleReach::Nodes
        );
        assert_eq!(
            classify_required_state_anchor(&r_active, a, false),
            StateRuleReach::Ancestors
        );

        let r_has = compile_rule_for_probe("div:has(:focus)");
        assert_eq!(
            classify_state_rule_for_kinds(&r_has, f, true),
            StateRuleReach::Wide
        );

        // Live control filter: skips static disabled/read-only/lang, keeps checked/valid/etc.
        assert!(!rule_depends_on_live_control(&compile_rule_for_probe(
            "button:disabled"
        )));
        assert!(!rule_depends_on_live_control(&compile_rule_for_probe(
            "input:read-only"
        )));
        assert!(!rule_depends_on_live_control(&compile_rule_for_probe(
            "p:lang(en)"
        )));
        assert!(rule_depends_on_live_control(&compile_rule_for_probe(
            "input:checked + label"
        )));
        assert!(rule_depends_on_live_control(&compile_rule_for_probe(
            "input:indeterminate"
        )));
        assert!(rule_depends_on_live_control(&compile_rule_for_probe(
            "input:placeholder-shown"
        )));
        assert!(rule_depends_on_live_control(&compile_rule_for_probe(
            "form:invalid"
        )));
        assert!(rule_depends_on_live_control(&compile_rule_for_probe(
            "div:has(input:checked)"
        )));
    }
}
