//! Rule-dependency collection for the incremental match (#111): which
//! parts of the tree a rule's match reads, split by WHERE in the selector
//! each class/id/attr is consumed — the sync's zone routing keys off these
//! side-split deps and flags. Split from match_index.rs (god-file ratchet,
//! ARCHITECTURE.md §6 P2).

use std::collections::HashMap;

use diting_selectors::parser::{self, SelectorList};

use super::DitingSelector;
use super::dirty::{StateRuleInfo, compute_state_rule_info};
use super::rule_compile::CompiledRule;

/// Compact 1-byte summary of [`RuleDeps`]'s boolean flags plus whether the
/// rule carries any descendant-side dependency (`*_desc`). Stored inline on
/// [`super::rule_compile::CompiledRule`] after `assemble_rule_index` drops the
/// transient 9-`Vec<String>` [`RuleDeps`] (~224 B inline + heap buffers/rule).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct RuleDepFlags(u8);

impl RuleDepFlags {
    pub(super) const EMPTY: Self = Self(0);
    const STATE: u8 = 1 << 0;
    const STRUCTURAL: u8 = 1 << 1;
    const WILD: u8 = 1 << 2;
    const WILD_INHERITED: u8 = 1 << 3;
    const ZONE_UNSAFE: u8 = 1 << 4;
    const HAS_DESC: u8 = 1 << 5;
    const LIVE: u8 = 1 << 6;

    pub(super) fn from_deps(deps: &RuleDeps) -> Self {
        let mut bits = 0u8;
        if deps.state {
            bits |= Self::STATE;
        }
        if deps.structural {
            bits |= Self::STRUCTURAL;
        }
        if deps.wild {
            bits |= Self::WILD;
        }
        if deps.wild_inherited {
            bits |= Self::WILD_INHERITED;
        }
        if deps.zone_unsafe {
            bits |= Self::ZONE_UNSAFE;
        }
        if !(deps.classes_desc.is_empty() && deps.ids_desc.is_empty() && deps.attrs_desc.is_empty())
        {
            bits |= Self::HAS_DESC;
        }
        if deps.live {
            bits |= Self::LIVE;
        }
        Self(bits)
    }

    #[inline]
    pub(super) fn state(self) -> bool {
        self.0 & Self::STATE != 0
    }

    #[inline]
    pub(super) fn structural(self) -> bool {
        self.0 & Self::STRUCTURAL != 0
    }

    #[inline]
    pub(super) fn wild(self) -> bool {
        self.0 & Self::WILD != 0
    }

    #[inline]
    pub(super) fn wild_inherited(self) -> bool {
        self.0 & Self::WILD_INHERITED != 0
    }

    #[inline]
    pub(super) fn zone_unsafe(self) -> bool {
        self.0 & Self::ZONE_UNSAFE != 0
    }

    #[inline]
    pub(super) fn has_desc(self) -> bool {
        self.0 & Self::HAS_DESC != 0
    }

    #[inline]
    pub(super) fn live(self) -> bool {
        self.0 & Self::LIVE != 0
    }
}

/// Frozen rule-scoped invalidation tables built by streaming transient per-rule
/// [`RuleDeps`] through [`RuleDepTablesBuilder`] and stored on
/// [`super::match_index::RuleIndex`]. One-shot / sub-index builds leave this
/// [`Default`] (all maps/slices empty).
#[derive(Default)]
pub(super) struct RuleDepTables {
    pub(super) dep_class: HashMap<Box<str>, Box<[u32]>>,
    pub(super) dep_id: HashMap<Box<str>, Box<[u32]>>,
    pub(super) dep_attr: HashMap<Box<str>, Box<[u32]>>,
    pub(super) dep_class_desc: HashMap<Box<str>, Box<[u32]>>,
    pub(super) dep_id_desc: HashMap<Box<str>, Box<[u32]>>,
    pub(super) dep_attr_desc: HashMap<Box<str>, Box<[u32]>>,
    pub(super) dep_class_sib: HashMap<Box<str>, Box<[u32]>>,
    pub(super) dep_id_sib: HashMap<Box<str>, Box<[u32]>>,
    pub(super) dep_attr_sib: HashMap<Box<str>, Box<[u32]>>,
    pub(super) struct_rules: Box<[u32]>,
    pub(super) state_rules: Box<[u32]>,
    pub(super) wild_rules: Box<[u32]>,
    pub(super) zone_unsafe_rules: Box<[u32]>,
    pub(super) state_rule_infos: Box<[(u32, StateRuleInfo)]>,
    pub(super) live_wild_rule_infos: Box<[(u32, StateRuleInfo)]>,
    /// Precomputed summary: true iff any rule in `zone_unsafe_rules` also has `wild()`.
    pub(super) has_zone_unsafe_wild: bool,
    /// Precomputed bitmask of byte lengths (`1 << len.min(63)`) across
    /// `dep_attr`, `dep_attr_desc`, and `dep_attr_sib` for O(1) miss rejection.
    pub(super) all_attr_len_mask: u64,
    /// Precomputed 64-bit Bloom mask over all lowercased attribute names across
    /// `dep_attr`, `dep_attr_desc`, and `dep_attr_sib`.
    pub(super) all_attr_bloom: u64,
}

impl RuleDepTables {
    /// 3-cycle 64-bit single-bit Bloom hash over a lowercased ASCII attribute name.
    #[inline(always)]
    pub(super) fn attr_bloom_bit(attr_lower: &str) -> u64 {
        let b = attr_lower.as_bytes();
        let len = b.len();
        if len == 0 {
            return 1;
        }
        let h = (len as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ ((b[0] as u64) << 8)
            ^ ((b[len - 1] as u64) << 16)
            ^ ((b[len >> 1] as u64) << 24);
        let mixed = (h ^ (h >> 29)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        1u64 << ((mixed >> 58) & 63)
    }

    /// O(log k) lookup of precomputed [`StateRuleInfo`] for a rule index in
    /// `state_rules` or live-dependent `wild_rules`.
    #[inline]
    pub(super) fn state_rule_info(&self, ri: usize) -> Option<StateRuleInfo> {
        let key = ri as u32;
        if let Ok(i) = self
            .state_rule_infos
            .binary_search_by_key(&key, |&(r, _)| r)
        {
            return Some(self.state_rule_infos[i].1);
        }
        if let Ok(i) = self
            .live_wild_rule_infos
            .binary_search_by_key(&key, |&(r, _)| r)
        {
            return Some(self.live_wild_rule_infos[i].1);
        }
        None
    }
}

fn freeze_dep_map(src: HashMap<String, Vec<u32>>) -> HashMap<Box<str>, Box<[u32]>> {
    let mut out = HashMap::with_capacity(src.len());
    for (k, v) in src {
        out.insert(k.into_boxed_str(), v.into_boxed_slice());
    }
    out.shrink_to_fit();
    out
}

fn insert_dep_keys(table: &mut HashMap<String, Vec<u32>>, keys: Vec<String>, ri_u32: u32) {
    for k in keys {
        if let Some(bucket) = table.get_mut(&k) {
            // Rules arrive in strictly ascending order, so adjacent dedup keeps
            // every bucket strictly ascending and unique.
            if bucket.last() != Some(&ri_u32) {
                bucket.push(ri_u32);
            }
        } else {
            table.insert(k, vec![ri_u32]);
        }
    }
}

/// Streaming accumulator that folds one rule's transient [`RuleDeps`] at a time
/// directly into the 9 dependency maps and 4 flag lists, avoiding a full
/// `Vec<RuleDeps>` peak buffer across large stylesheets.
#[derive(Default)]
pub(super) struct RuleDepTablesBuilder {
    dep_class: HashMap<String, Vec<u32>>,
    dep_id: HashMap<String, Vec<u32>>,
    dep_attr: HashMap<String, Vec<u32>>,
    dep_class_desc: HashMap<String, Vec<u32>>,
    dep_id_desc: HashMap<String, Vec<u32>>,
    dep_attr_desc: HashMap<String, Vec<u32>>,
    dep_class_sib: HashMap<String, Vec<u32>>,
    dep_id_sib: HashMap<String, Vec<u32>>,
    dep_attr_sib: HashMap<String, Vec<u32>>,
    struct_rules: Vec<u32>,
    state_rules: Vec<u32>,
    wild_rules: Vec<u32>,
    zone_unsafe_rules: Vec<u32>,
    state_rule_infos: Vec<(u32, StateRuleInfo)>,
    live_wild_rule_infos: Vec<(u32, StateRuleInfo)>,
    has_zone_unsafe_wild: bool,
}

impl RuleDepTablesBuilder {
    pub(super) fn push(&mut self, ri: usize, d: RuleDeps, rule: &CompiledRule) {
        let f = rule.dep_flags;
        let ri_u32 = u32::try_from(ri).expect("CSS rule index exceeds u32::MAX");
        insert_dep_keys(&mut self.dep_class, d.classes, ri_u32);
        insert_dep_keys(&mut self.dep_id, d.ids, ri_u32);
        insert_dep_keys(&mut self.dep_attr, d.attrs, ri_u32);
        insert_dep_keys(&mut self.dep_class_desc, d.classes_desc, ri_u32);
        insert_dep_keys(&mut self.dep_id_desc, d.ids_desc, ri_u32);
        insert_dep_keys(&mut self.dep_attr_desc, d.attrs_desc, ri_u32);
        insert_dep_keys(&mut self.dep_class_sib, d.classes_sib, ri_u32);
        insert_dep_keys(&mut self.dep_id_sib, d.ids_sib, ri_u32);
        insert_dep_keys(&mut self.dep_attr_sib, d.attrs_sib, ri_u32);
        if f.structural() {
            self.struct_rules.push(ri_u32);
        }
        let state_info = (f.state() || f.live() || f.wild()).then(|| compute_state_rule_info(rule));
        if f.state() {
            self.state_rules.push(ri_u32);
            self.state_rule_infos
                .push((ri_u32, state_info.expect("computed for state")));
        }
        if f.wild() {
            self.wild_rules.push(ri_u32);
        }
        if f.live() || f.wild() {
            let info = state_info.expect("computed for live/wild");
            if info.depends_on_live() {
                self.live_wild_rule_infos.push((ri_u32, info));
            }
        }
        if f.zone_unsafe() {
            self.zone_unsafe_rules.push(ri_u32);
            if f.wild() {
                self.has_zone_unsafe_wild = true;
            }
        }
    }

    pub(super) fn finish(self) -> RuleDepTables {
        let dep_attr = freeze_dep_map(self.dep_attr);
        let dep_attr_desc = freeze_dep_map(self.dep_attr_desc);
        let dep_attr_sib = freeze_dep_map(self.dep_attr_sib);
        let mut all_attr_len_mask = 0u64;
        let mut all_attr_bloom = 0u64;
        for map in [&dep_attr, &dep_attr_desc, &dep_attr_sib] {
            for k in map.keys() {
                all_attr_len_mask |= 1u64 << k.len().min(63);
                all_attr_bloom |= RuleDepTables::attr_bloom_bit(k);
            }
        }
        RuleDepTables {
            dep_class: freeze_dep_map(self.dep_class),
            dep_id: freeze_dep_map(self.dep_id),
            dep_attr,
            dep_class_desc: freeze_dep_map(self.dep_class_desc),
            dep_id_desc: freeze_dep_map(self.dep_id_desc),
            dep_attr_desc,
            dep_class_sib: freeze_dep_map(self.dep_class_sib),
            dep_id_sib: freeze_dep_map(self.dep_id_sib),
            dep_attr_sib,
            struct_rules: self.struct_rules.into_boxed_slice(),
            state_rules: self.state_rules.into_boxed_slice(),
            wild_rules: self.wild_rules.into_boxed_slice(),
            zone_unsafe_rules: self.zone_unsafe_rules.into_boxed_slice(),
            state_rule_infos: self.state_rule_infos.into_boxed_slice(),
            live_wild_rule_infos: self.live_wild_rule_infos.into_boxed_slice(),
            has_zone_unsafe_wild: self.has_zone_unsafe_wild,
            all_attr_len_mask,
            all_attr_bloom,
        }
    }
}

/// What a rule's match can depend on besides the element's own tag, for
/// the rule-scoped invalidation pass. Collected over every component of
/// every sub-selector, nested lists included (`:not`/`:is`/`:where`/`:has`/
/// `:nth-child(of …)`), keys ASCII-lowercased (over-inclusion is the only
/// failure mode: an extra rule re-matches, a missing one would go stale).
///
/// The class/id/attr deps are split by WHERE in the selector they are
/// read, because that decides how far a write propagates:
/// - subject side (`classes`/`ids`/`attrs`): read on the element itself
///   (or a nested list evaluated against it). A write flips the rule at
///   the written element alone.
/// - descendant side (`*_desc`): left of a descendant/child combinator
///   (`.a .b`'s `.a`, `#p .a`'s `#p`). A write on E flips every subject
///   below E — the re-match needs E's subtree.
/// - sibling side (`*_sib`): left of `+`/`~`. A write on E flips the
///   matches of E's siblings and their subtrees — the re-match needs E's
///   parent's subtree.
///
/// Other flags:
/// - `state`: hover/active/focus pseudo-classes.
/// - `structural`: reads siblings or children (`+`/`~`, `:nth-*`,
///   `:first/last/only-*`, `:empty`, `:root`, `:has`) — the only way an
///   insert/remove/text edit can flip an element OUTSIDE the inserted or
///   moved subtree, whose own ancestors and attributes did not change.
///   Descendant/child combinators alone are not structural for that
///   reason; the moved subtree itself always re-probes against every rule.
/// - `wild`: anything not scoped above (form/link/dir/open pseudo-classes,
///   live control state, slots, `&`, invalid) — re-matches on every sync
///   that has an attr write or a live flip, inside the written element's
///   subtree (form/link pseudos read the element; `:dir`/`:read-only`
///   inherit downward). A pure structure/state window cannot flip them on
///   an untouched element — the inserted subtree re-probes in pass 1.
/// - `zone_unsafe`: matching crosses a boundary the zone walks cannot
///   see (slot assignment, shadow ::slotted/::part/:host, `&` nesting,
///   parse-invalid selectors, `:has`). Such a rule still re-matches on
///   any change, but always document-wide.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(super) struct RuleDeps {
    pub(super) classes: Vec<String>,
    pub(super) ids: Vec<String>,
    pub(super) attrs: Vec<String>,
    pub(super) classes_desc: Vec<String>,
    pub(super) ids_desc: Vec<String>,
    pub(super) attrs_desc: Vec<String>,
    pub(super) classes_sib: Vec<String>,
    pub(super) ids_sib: Vec<String>,
    pub(super) attrs_sib: Vec<String>,
    pub(super) state: bool,
    pub(super) structural: bool,
    pub(super) live: bool,
    pub(super) wild: bool,
    /// A wild pseudo that inherits from ancestors (`:heading`): its re-match
    /// zone is the written element's subtree, not the element alone.
    pub(super) wild_inherited: bool,
    pub(super) zone_unsafe: bool,
}

/// Which part of the tree a compound reads — see [`RuleDeps`].
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Subject,
    Descendant,
    Sibling,
}

impl RuleDeps {
    pub(super) fn add_selector(&mut self, sel: &parser::Selector<DitingSelector>) {
        self.add_selector_at(sel, Side::Subject);
    }

    /// Walk one selector's components in match order (right-to-left: the
    /// subject compound comes first — `iter()` would stop at the compound
    /// boundary, and every compound counts here). Each component's side is
    /// fixed by the combinator immediately right of it; a nested list
    /// starts from the side of the compound it sits in (`:not(.a .b)`
    /// reads `.b` on the element itself, `.a` on whatever the `:not`
    /// compound's leftward combinator points at).
    fn add_selector_at(&mut self, sel: &parser::Selector<DitingSelector>, side: Side) {
        let mut side = side;
        for c in sel.iter_raw_match_order() {
            self.add_component(c, side);
            if let parser::Component::Combinator(comb) = c {
                side = match comb {
                    parser::Combinator::NextSibling | parser::Combinator::LaterSibling => {
                        Side::Sibling
                    }
                    _ => Side::Descendant,
                };
            }
        }
    }

    fn add_list(&mut self, list: &SelectorList<DitingSelector>, side: Side) {
        for sel in list.slice() {
            self.add_selector_at(sel, side);
        }
    }

    #[inline]
    fn push_attr(&mut self, side: Side, name: &str) {
        let dst = match side {
            Side::Subject => &mut self.attrs,
            Side::Descendant => &mut self.attrs_desc,
            Side::Sibling => &mut self.attrs_sib,
        };
        dst.push(name.into());
    }

    #[inline]
    fn push_attr_inherited(&mut self, side: Side, name: &str) {
        self.push_attr(side, name);
        if side != Side::Descendant {
            self.attrs_desc.push(name.into());
        }
    }

    fn add_component(&mut self, c: &parser::Component<DitingSelector>, side: Side) {
        use super::PseudoClass;
        use parser::{Combinator, Component};
        // Exhaustive on purpose: a new component kind must be classified
        // before it compiles.
        match c {
            Component::LocalName(_)
            | Component::ExplicitUniversalType
            | Component::ExplicitAnyNamespace
            | Component::ExplicitNoNamespace
            | Component::DefaultNamespace(_)
            | Component::Namespace(..)
            | Component::PseudoElement(_)
            | Component::RelativeSelectorAnchor => {}
            Component::ID(id) => {
                let ids = match side {
                    Side::Subject => &mut self.ids,
                    Side::Descendant => &mut self.ids_desc,
                    Side::Sibling => &mut self.ids_sib,
                };
                ids.push(id.0.to_ascii_lowercase());
            }
            Component::Class(class) => {
                let classes = match side {
                    Side::Subject => &mut self.classes,
                    Side::Descendant => &mut self.classes_desc,
                    Side::Sibling => &mut self.classes_sib,
                };
                classes.push(class.0.to_ascii_lowercase());
            }
            Component::AttributeInNoNamespaceExists {
                local_name_lower, ..
            } => self.push_attr(side, &local_name_lower.0.as_str().to_ascii_lowercase()),
            Component::AttributeInNoNamespace { local_name, .. } => {
                self.push_attr(side, &local_name.0.as_str().to_ascii_lowercase())
            }
            Component::AttributeOther(a) => {
                self.push_attr(side, &a.local_name_lower.0.as_str().to_ascii_lowercase())
            }
            Component::Combinator(comb) => match comb {
                Combinator::Child | Combinator::Descendant | Combinator::PseudoElement => {}
                Combinator::NextSibling | Combinator::LaterSibling => self.structural = true,
                Combinator::SlotAssignment | Combinator::Part => {
                    self.wild = true;
                    self.zone_unsafe = true;
                }
            },
            Component::Root | Component::Empty | Component::Nth(_) => self.structural = true,
            Component::NthOf(nth) => {
                self.structural = true;
                for sel in nth.selectors() {
                    // `:nth-child(2 of .a)` indexes the subject's SIBLINGS:
                    // writing `.a` on one of them reshuffles the count for
                    // every other, so the argument's deps are sibling-side.
                    self.add_selector_at(sel, Side::Sibling);
                }
            }
            Component::Has(rel) => {
                self.structural = true;
                // A :has argument matches elements OTHER than the subject,
                // so its flip propagates from the changed element up to any
                // ancestor and back DOWN that ancestor's combinators
                // (`section:has(.c) span` — the spans are nowhere near the
                // write). The attr-write zone cannot see that far: any rule
                // bearing :has re-matches document-wide.
                self.zone_unsafe = true;
                for r in rel.iter() {
                    self.add_selector_at(&r.selector, Side::Descendant);
                }
            }
            Component::Negation(list) | Component::Is(list) | Component::Where(list) => {
                self.add_list(list, side)
            }
            Component::NonTSPseudoClass(pc) => match pc {
                PseudoClass::Hover
                | PseudoClass::Active
                | PseudoClass::Focus
                | PseudoClass::FocusVisible
                | PseudoClass::FocusWithin
                | PseudoClass::Target
                | PseudoClass::PopoverOpen
                | PseudoClass::Modal
                | PseudoClass::ToolFormActive
                | PseudoClass::ToolSubmitActive
                | PseudoClass::Defined
                | PseudoClass::State(_)
                | PseudoClass::Valid
                | PseudoClass::Invalid
                | PseudoClass::UserValid
                | PseudoClass::UserInvalid
                | PseudoClass::Autofill
                | PseudoClass::Fullscreen
                | PseudoClass::PictureInPicture
                | PseudoClass::Playing
                | PseudoClass::Paused
                | PseudoClass::Seeking
                | PseudoClass::Buffering
                | PseudoClass::Stalled
                | PseudoClass::VolumeLocked => self.state = true,
                PseudoClass::Muted => {
                    self.state = true;
                    self.push_attr(side, "muted");
                }
                PseudoClass::Root => self.structural = true,
                PseudoClass::Link => self.push_attr(side, "href"),
                PseudoClass::Visited => {}
                PseudoClass::Checked => {
                    self.live = true;
                    self.push_attr(side, "checked");
                    self.push_attr(side, "selected");
                    self.push_attr(side, "type");
                }
                PseudoClass::Indeterminate => {
                    self.live = true;
                    self.push_attr(side, "type");
                    self.push_attr(side, "value");
                    self.push_attr(side, "checked");
                    self.push_attr(side, "name");
                }
                PseudoClass::Open => {
                    self.live = true;
                    self.state = true;
                    self.push_attr(side, "open");
                    self.push_attr(side, "popover");
                }
                PseudoClass::InRange | PseudoClass::OutOfRange => {
                    self.live = true;
                    self.push_attr(side, "min");
                    self.push_attr(side, "max");
                    self.push_attr(side, "value");
                    self.push_attr(side, "readonly");
                    self.push_attr_inherited(side, "disabled");
                    self.push_attr(side, "type");
                }
                PseudoClass::Heading(_) => {
                    self.wild = true;
                    self.wild_inherited = true;
                    self.zone_unsafe = true;
                }
                PseudoClass::PlaceholderShown => {
                    self.live = true;
                    self.push_attr(side, "placeholder");
                    self.push_attr(side, "value");
                    self.push_attr(side, "type");
                }
                PseudoClass::Required | PseudoClass::Optional => {
                    self.push_attr(side, "required");
                    self.push_attr(side, "type");
                }
                PseudoClass::Default => {
                    self.push_attr(side, "checked");
                    self.push_attr(side, "selected");
                    self.push_attr(side, "type");
                    self.push_attr(side, "form");
                }
                // Inherited from ancestors: record both `side` and `attrs_desc`
                // so toggling `dir`/`lang`/`disabled`/`contenteditable` on an
                // ancestor re-matches its subtree without firing on unrelated
                // `class` or `data-*` writes.
                PseudoClass::Dir(_) => {
                    self.live = true;
                    self.push_attr_inherited(side, "dir");
                    self.push_attr(side, "type");
                    self.push_attr(side, "value");
                }
                PseudoClass::Lang(_) => {
                    self.push_attr_inherited(side, "lang");
                    self.push_attr(side, "http-equiv");
                    self.push_attr(side, "content");
                }
                PseudoClass::ReadOnly | PseudoClass::ReadWrite => {
                    self.push_attr(side, "readonly");
                    self.push_attr(side, "type");
                    self.push_attr_inherited(side, "disabled");
                    self.push_attr_inherited(side, "contenteditable");
                }
                PseudoClass::Enabled | PseudoClass::Disabled => {
                    self.push_attr_inherited(side, "disabled");
                }
                PseudoClass::HostContext(list) => {
                    self.wild = true;
                    self.zone_unsafe = true;
                    self.add_list(list, Side::Descendant);
                }
                PseudoClass::HostHas(_) => {
                    self.structural = true;
                    self.wild = true;
                    self.zone_unsafe = true;
                }
            },
            Component::Scope
            | Component::ImplicitScope
            | Component::ParentSelector
            | Component::Slotted(_)
            | Component::Part(_)
            | Component::Host(_)
            | Component::Invalid(_) => {
                self.wild = true;
                self.zone_unsafe = true;
            }
        }
    }
}
