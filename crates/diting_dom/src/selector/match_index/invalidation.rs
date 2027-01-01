//! Fast 128-bit register ancestor Bloom filter (`Bloom128` + `FastAncestorBloom`)
//! and Blink/Servo-style subject `InvalidationSet` / `InvalidationTable` for
//! scoped selector invalidation.
//!
//! Kept in its own submodule of `match_index` to keep `probe.rs`,
//! `match_index.rs`, and `within.rs` well under the 1,500-line god-file cap.

use diting_html5ever::{LocalName, local_name};
use diting_selectors::context::QuirksMode;
use diting_selectors::parser::{AncestorHashes, Combinator, Component, Selector};
use precomputed_hash::PrecomputedHash;

use super::super::rule_compile::{
    CompiledRule, RuleKey, selector_crosses_shadow, selector_has_part,
};
use super::super::{DitingSelector, djb2_hash};
use super::fast_match::{FastListPlan, selector_required_state_mask};
use crate::tree::{DomTreeInner, Node, NodeId};

#[inline(always)]
fn is_html_ascii_ws(b: u8) -> bool {
    b <= b' ' && matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

/// Word-at-a-time ASCII-case-folded 32-bit FxHash over a domain discriminator
/// byte and input bytes. OR-ing each byte with `0x20` folds `A-Z` to `a-z`
/// with zero false negatives for all ASCII-case-insensitive matches in both
/// quirks and no-quirks modes, and compiles to a single word mask per 8 bytes.
#[inline]
pub(super) const fn hash_ascii_lower_bytes_32(domain: u8, bytes: &[u8]) -> u32 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    const CASE_FOLD8: u64 = 0x2020_2020_2020_2020;
    let len = bytes.len();
    let mut h: u64 = ((domain as u64) ^ ((len as u64) << 8)).wrapping_mul(K);
    let mut i = 0usize;
    while i + 8 <= len {
        let w = u64::from_ne_bytes([
            bytes[i],
            bytes[i + 1],
            bytes[i + 2],
            bytes[i + 3],
            bytes[i + 4],
            bytes[i + 5],
            bytes[i + 6],
            bytes[i + 7],
        ]) | CASE_FOLD8;
        h = (h.rotate_left(5) ^ w).wrapping_mul(K);
        i += 8;
    }
    if i + 4 <= len {
        let w =
            u32::from_ne_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) | 0x2020_2020;
        h = (h.rotate_left(5) ^ (w as u64)).wrapping_mul(K);
        i += 4;
    }
    while i < len {
        h = (h.rotate_left(5) ^ ((bytes[i] | 0x20) as u64)).wrapping_mul(K);
        i += 1;
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    (h ^ (h >> 32)) as u32
}

#[inline]
pub(super) fn hash_ascii_lower_32(domain: u8, s: &str) -> u32 {
    hash_ascii_lower_bytes_32(domain, s.as_bytes())
}

const CLASS_ATTR_HASH: u32 = hash_ascii_lower_bytes_32(b'[', b"class");
const ID_ATTR_HASH: u32 = hash_ascii_lower_bytes_32(b'[', b"id");

/// Compact 128-bit Bloom filter stored in two `u64` registers.
///
/// Each inserted key sets one bit in lane 0 and one bit in lane 1. A subset
/// test `(anc & mask) == mask` takes 2 CPU cycles with zero memory lookups,
/// rejecting ~80-92% of complex multi-compound rules before touching Servo's
/// 8 KB `AncestorBloom` or calling `matches_selector`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::selector) struct Bloom128(pub(in crate::selector) [u64; 2]);

impl Bloom128 {
    pub(in crate::selector) const ZERO: Self = Self([0, 0]);

    #[inline]
    pub(in crate::selector) fn is_empty(self) -> bool {
        (self.0[0] | self.0[1]) == 0
    }

    #[inline]
    pub(in crate::selector) fn insert_hash(&mut self, h: u32) {
        self.0[0] |= 1u64 << (h & 63);
        self.0[1] |= 1u64 << ((h >> 8) & 63);
    }

    #[inline]
    pub(in crate::selector) fn insert_key(&mut self, domain: u8, s: &str) {
        self.insert_hash(hash_ascii_lower_32(domain, s));
    }

    #[inline]
    pub(in crate::selector) fn union(self, other: Self) -> Self {
        Self([self.0[0] | other.0[0], self.0[1] | other.0[1]])
    }

    #[inline]
    pub(in crate::selector) fn intersect(self, other: Self) -> Self {
        Self([self.0[0] & other.0[0], self.0[1] & other.0[1]])
    }

    #[inline]
    pub(in crate::selector) fn contains_all(self, required: Self) -> bool {
        (self.0[0] & required.0[0]) == required.0[0] && (self.0[1] & required.0[1]) == required.0[1]
    }
}

/// Build the 128-bit feature mask for one DOM element (tag, id, classes, attr
/// local names) in ASCII-lowercased form.
#[inline]
pub(super) fn elem_bloom128(node: &Node) -> Bloom128 {
    let mut mask = Bloom128::ZERO;
    let crate::tree::NodeData::Element { name, attrs, .. } = &node.data else {
        return mask;
    };
    mask.insert_hash(hash_ascii_lower_bytes_32(b't', name.local.as_bytes()));
    for attr in attrs {
        if attr.name.local == local_name!("class") {
            mask.insert_hash(CLASS_ATTR_HASH);
            if attr.name.ns.is_empty() && !attr.value.is_empty() {
                let vb = attr.value.as_bytes();
                let vlen = vb.len();
                let mut i = 0usize;
                while i < vlen {
                    while i < vlen && vb[i] <= b' ' && is_html_ascii_ws(vb[i]) {
                        i += 1;
                    }
                    let start = i;
                    loop {
                        while i < vlen && vb[i] > b' ' {
                            i += 1;
                        }
                        if i >= vlen || is_html_ascii_ws(vb[i]) {
                            break;
                        }
                        i += 1;
                    }
                    if start < i {
                        mask.insert_hash(hash_ascii_lower_bytes_32(b'c', &vb[start..i]));
                    }
                }
            }
        } else if attr.name.local == local_name!("id") {
            mask.insert_hash(ID_ATTR_HASH);
            if attr.name.ns.is_empty() && !attr.value.is_empty() {
                mask.insert_hash(hash_ascii_lower_bytes_32(b'#', attr.value.as_bytes()));
            }
        } else {
            mask.insert_hash(hash_ascii_lower_bytes_32(b'[', attr.name.local.as_bytes()));
        }
    }
    mask
}

/// Compute the required 128-bit ancestor Bloom mask for a single parsed
/// selector.
///
/// Soundness invariant: only components in compounds reached via direct
/// ancestor combinators (`Child` / `Descendant`) are added. Sibling
/// combinators (`NextSibling` / `LaterSibling`) pause collection until a
/// subsequent `Child` / `Descendant` combinator ascends to a common ancestor
/// of the sibling and the subject. Shadow-crossing selectors (`::part`,
/// `::slotted`, `:host`, `:host-context`) return `Bloom128::ZERO`.
pub(in crate::selector) fn selector_ancestor_bloom128(
    selector: &Selector<DitingSelector>,
) -> Bloom128 {
    if selector_crosses_shadow(selector) {
        return Bloom128::ZERO;
    }
    let mut mask = Bloom128::ZERO;
    let mut in_direct_ancestor = false;
    for comp in selector.iter_raw_match_order() {
        match comp {
            Component::Combinator(Combinator::Child | Combinator::Descendant) => {
                in_direct_ancestor = true;
            }
            Component::Combinator(Combinator::NextSibling | Combinator::LaterSibling) => {
                in_direct_ancestor = false;
            }
            Component::Combinator(_) => {
                return Bloom128::ZERO;
            }
            Component::Host(_) | Component::Slotted(_) | Component::Part(_) => {
                return Bloom128::ZERO;
            }
            _ if !in_direct_ancestor => {}
            Component::LocalName(name) => {
                mask.insert_key(b't', name.lower_name.0.as_str());
            }
            Component::Class(class) => {
                mask.insert_key(b'c', class.0.as_str());
            }
            Component::ID(id) => {
                mask.insert_key(b'#', id.0.as_str());
            }
            Component::AttributeInNoNamespaceExists {
                local_name_lower, ..
            } => {
                mask.insert_key(b'[', local_name_lower.0.as_str());
            }
            Component::AttributeInNoNamespace { local_name, .. } => {
                mask.insert_key(b'[', local_name.0.as_str());
            }
            Component::AttributeOther(attr) => {
                mask.insert_key(b'[', attr.local_name_lower.0.as_str());
            }
            _ => {}
        }
    }
    mask
}

/// Compute the required direct-parent and grandparent 128-bit Bloom masks for
/// a single parsed selector whose rightmost combinators are `Combinator::Child`
/// (`>`).
///
/// Soundness invariant:
/// - `parent` collects features strictly in the compound immediately left of
///   the rightmost `>` combinator (depth 1 above subject).
/// - `gp` collects features strictly in the compound immediately left of a
///   second consecutive `>` combinator (depth 2 above subject).
/// - Any non-`Child` combinator (`Descendant`, `NextSibling`, `LaterSibling`,
///   etc.) immediately terminates collection for deeper depths.
/// - Shadow-crossing selectors (`:host`, `::slotted`, `::part`) return
///   `(Bloom128::ZERO, Bloom128::ZERO)`.
pub(in crate::selector) fn selector_child_blooms128(
    selector: &Selector<DitingSelector>,
) -> (Bloom128, Bloom128) {
    if selector_crosses_shadow(selector) {
        return (Bloom128::ZERO, Bloom128::ZERO);
    }
    let mut parent = Bloom128::ZERO;
    let mut gp = Bloom128::ZERO;
    let mut child_depth: u8 = 0;
    for comp in selector.iter_raw_match_order() {
        match comp {
            Component::Combinator(Combinator::Child) => {
                child_depth += 1;
                if child_depth > 2 {
                    break;
                }
            }
            Component::Combinator(_) => {
                break;
            }
            Component::Host(_) | Component::Slotted(_) | Component::Part(_) => {
                return (Bloom128::ZERO, Bloom128::ZERO);
            }
            _ if child_depth == 0 => {}
            _ => {
                let target = if child_depth == 1 {
                    &mut parent
                } else {
                    &mut gp
                };
                match comp {
                    Component::LocalName(name) => {
                        target.insert_key(b't', name.lower_name.0.as_str());
                    }
                    Component::Class(class) => {
                        target.insert_key(b'c', class.0.as_str());
                    }
                    Component::ID(id) => {
                        target.insert_key(b'#', id.0.as_str());
                    }
                    Component::AttributeInNoNamespaceExists {
                        local_name_lower, ..
                    } => {
                        target.insert_key(b'[', local_name_lower.0.as_str());
                    }
                    Component::AttributeInNoNamespace { local_name, .. } => {
                        target.insert_key(b'[', local_name.0.as_str());
                    }
                    Component::AttributeOther(attr) => {
                        target.insert_key(b'[', attr.local_name_lower.0.as_str());
                    }
                    _ => {}
                }
            }
        }
    }
    (parent, gp)
}

/// Cumulative ancestor, direct-parent, and grandparent 128-bit Bloom masks for
/// the current element's ancestor chain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::selector) struct AncBlooms {
    pub(in crate::selector) cum: Bloom128,
    pub(in crate::selector) parent: Bloom128,
    pub(in crate::selector) gp: Bloom128,
}

impl AncBlooms {
    pub(in crate::selector) const ZERO: Self = Self {
        cum: Bloom128::ZERO,
        parent: Bloom128::ZERO,
        gp: Bloom128::ZERO,
    };

    #[inline]
    pub(in crate::selector) fn matches(
        self,
        req_cum: Bloom128,
        req_parent: Bloom128,
        req_gp: Bloom128,
    ) -> bool {
        self.cum.contains_all(req_cum)
            && self.parent.contains_all(req_parent)
            && self.gp.contains_all(req_gp)
    }
}

/// Rolling cumulative ancestor stack of `(element_id, own_bloom128, cum_bloom128)`
/// for O(1) push/pop during pre-order element probing.
pub(in crate::selector) struct FastAncestorBloom {
    stack: Vec<(NodeId, Bloom128, Bloom128)>,
    scratch_chain: Vec<NodeId>,
}

impl FastAncestorBloom {
    pub(in crate::selector) fn new() -> Self {
        Self {
            stack: Vec::with_capacity(32),
            scratch_chain: Vec::with_capacity(32),
        }
    }

    pub(in crate::selector) fn clear(&mut self) {
        self.stack.clear();
    }

    #[inline]
    pub(super) fn stack_slice(&self) -> &[(NodeId, Bloom128, Bloom128)] {
        &self.stack
    }

    #[inline]
    fn current_blooms(&self) -> AncBlooms {
        let len = self.stack.len();
        if len == 0 {
            AncBlooms::ZERO
        } else {
            let (_, parent, cum) = self.stack[len - 1];
            let gp = if len >= 2 {
                self.stack[len - 2].1
            } else {
                Bloom128::ZERO
            };
            AncBlooms { cum, parent, gp }
        }
    }

    /// Synchronize the cumulative ancestor mask so the top of `self.stack` is
    /// `parent` (if `Some`), returning the cumulative `Bloom128` of `parent`
    /// and all of its element ancestors.
    #[inline]
    pub(in crate::selector) fn sync_to_parent(
        &mut self,
        inner: &DomTreeInner,
        parent: Option<NodeId>,
    ) -> Bloom128 {
        self.sync_to_parent_blooms(inner, parent).cum
    }

    /// Synchronize the cumulative ancestor mask so the top of `self.stack` is
    /// `parent` (if `Some`), returning `(cum, direct_parent, grandparent)`.
    #[inline]
    pub(in crate::selector) fn sync_to_parent_blooms(
        &mut self,
        inner: &DomTreeInner,
        parent: Option<NodeId>,
    ) -> AncBlooms {
        let Some(target) = parent else {
            self.stack.clear();
            return AncBlooms::ZERO;
        };

        // Fast path 1: sibling of previous element (same parent).
        if let Some(&(top, _, _)) = self.stack.last()
            && top == target
        {
            return self.current_blooms();
        }

        // Fast path 2: ascended 1 level in DFS.
        if self.stack.len() >= 2 && self.stack[self.stack.len() - 2].0 == target {
            self.stack.pop();
            return self.current_blooms();
        }

        // Fast path 3: descended 1 level in DFS (target's element parent == top).
        let target_node = inner.nodes.get(target.index()).and_then(Option::as_ref);
        if let Some(tn) = target_node {
            let gp = tn.parent.filter(|&p| {
                inner.generations.get(p.index()).copied() == Some(p.generation())
                    && inner
                        .nodes
                        .get(p.index())
                        .and_then(Option::as_ref)
                        .is_some_and(Node::is_element)
            });
            if let Some(&(top, _, prev_cum)) = self.stack.last()
                && gp == Some(top)
            {
                let own = elem_bloom128(tn);
                let next_cum = prev_cum.union(own);
                self.stack.push((target, own, next_cum));
                return self.current_blooms();
            }
        }

        // General path: walk up `target`'s ancestor chain until hitting a node
        // already in `self.stack`, truncate to that LCA, and push the suffix.
        self.scratch_chain.clear();
        let mut cur = Some(target);
        let cap = inner.nodes.len();
        let mut steps = 0usize;
        let mut lca_len = 0usize;
        while let Some(cid) = cur {
            steps += 1;
            if steps > cap {
                break;
            }
            if let Some(pos) = self.stack.iter().rposition(|&(n, _, _)| n == cid) {
                lca_len = pos + 1;
                break;
            }
            self.scratch_chain.push(cid);
            cur = inner
                .nodes
                .get(cid.index())
                .and_then(Option::as_ref)
                .and_then(|n| n.parent)
                .filter(|&p| {
                    inner.generations.get(p.index()).copied() == Some(p.generation())
                        && inner
                            .nodes
                            .get(p.index())
                            .and_then(Option::as_ref)
                            .is_some_and(Node::is_element)
                });
        }
        self.stack.truncate(lca_len);
        let mut cur_cum = self.stack.last().map_or(Bloom128::ZERO, |&(_, _, m)| m);
        for &nid in self.scratch_chain.iter().rev() {
            if let Some(n) = inner.nodes.get(nid.index()).and_then(Option::as_ref) {
                let own = elem_bloom128(n);
                cur_cum = cur_cum.union(own);
                self.stack.push((nid, own, cur_cum));
            }
        }
        self.current_blooms()
    }
}

/// Rightmost-subject key hashes extracted from one compiled rule. Used to
/// assemble exact descendant `InvalidationSet` filters for `Subtree` and
/// `parent_sub` re-match zones without scanning unrelated descendants.
#[derive(Clone, Debug, Default)]
pub(super) struct RuleSubjectFilter {
    pub(super) whole_subtree: bool,
    pub(super) classes: Vec<u32>,
    pub(super) ids: Vec<u32>,
    pub(super) tags: Vec<u32>,
    pub(super) attrs: Vec<u32>,
}

impl RuleSubjectFilter {
    fn from_rule(rule: &CompiledRule) -> Self {
        let mut out = Self::default();
        let mut has_any = false;
        rule.for_each_rightmost_key(|key| {
            has_any = true;
            match key {
                Some(RuleKey::Class(c)) => {
                    let h = hash_ascii_lower_32(b'c', c);
                    if !out.classes.contains(&h) {
                        out.classes.push(h);
                    }
                }
                Some(RuleKey::Id(id)) => {
                    let h = hash_ascii_lower_32(b'#', id);
                    if !out.ids.contains(&h) {
                        out.ids.push(h);
                    }
                }
                Some(RuleKey::Tag(tag)) => {
                    let h = hash_ascii_lower_32(b't', tag);
                    if !out.tags.contains(&h) {
                        out.tags.push(h);
                    }
                }
                Some(RuleKey::Attr(attr)) => {
                    let h = hash_ascii_lower_32(b'[', attr.as_ref());
                    if !out.attrs.contains(&h) {
                        out.attrs.push(h);
                    }
                }
                Some(RuleKey::Root) | None => {
                    out.whole_subtree = true;
                }
            }
        });
        if !has_any {
            out.whole_subtree = true;
        }
        if out.whole_subtree {
            out.classes.clear();
            out.ids.clear();
            out.tags.clear();
            out.attrs.clear();
        } else {
            out.classes.shrink_to_fit();
            out.ids.shrink_to_fit();
            out.tags.shrink_to_fit();
            out.attrs.shrink_to_fit();
        }
        out
    }
}

/// Unioned Blink/Servo-style invalidation filter for a batch of rules firing
/// inside a `Subtree` or `parent_sub` zone.
///
/// Any non-anchor descendant that does NOT match this set cannot match (and
/// could not previously have matched, unless it was itself mutated) any rule
/// in the batch, allowing `build_zone` to skip unrelated descendants instead
/// of overflowing its budget and demoting to a document-wide re-probe.
#[derive(Clone, Debug, Default)]
pub(super) struct InvalidationSet {
    pub(super) whole_subtree: bool,
    pub(super) classes: Vec<u32>,
    pub(super) ids: Vec<u32>,
    pub(super) tags: Vec<u32>,
    pub(super) attrs: Vec<u32>,
}

const MAX_INVALIDATION_KEYS: usize = 64;

impl InvalidationSet {
    #[inline]
    pub(super) fn is_unrestricted(&self) -> bool {
        self.whole_subtree
    }

    #[inline]
    pub(super) fn matches_node(&self, node: &Node) -> bool {
        let crate::tree::NodeData::Element { name, attrs, .. } = &node.data else {
            return false;
        };
        if self.whole_subtree {
            return true;
        }
        if !self.tags.is_empty() {
            let th = hash_ascii_lower_bytes_32(b't', name.local.as_bytes());
            if self.tags.contains(&th) {
                return true;
            }
        }
        if attrs.is_empty() {
            return false;
        }
        let check_ids = !self.ids.is_empty();
        let check_classes = !self.classes.is_empty();
        let check_attrs = !self.attrs.is_empty();
        if !check_ids && !check_classes && !check_attrs {
            return false;
        }
        let mut saw_id = false;
        let mut saw_class = false;
        for attr in attrs {
            if check_attrs {
                let ah = hash_ascii_lower_bytes_32(b'[', attr.name.local.as_bytes());
                if self.attrs.contains(&ah) {
                    return true;
                }
            }
            if check_classes
                && !saw_class
                && attr.name.local == local_name!("class")
                && attr.name.prefix.as_deref().is_none_or(str::is_empty)
            {
                saw_class = true;
                let vb = attr.value.as_bytes();
                let vlen = vb.len();
                let mut i = 0usize;
                while i < vlen {
                    while i < vlen && vb[i] <= b' ' && is_html_ascii_ws(vb[i]) {
                        i += 1;
                    }
                    let start = i;
                    loop {
                        while i < vlen && vb[i] > b' ' {
                            i += 1;
                        }
                        if i >= vlen || is_html_ascii_ws(vb[i]) {
                            break;
                        }
                        i += 1;
                    }
                    if start < i {
                        let ch = hash_ascii_lower_bytes_32(b'c', &vb[start..i]);
                        if self.classes.contains(&ch) {
                            return true;
                        }
                    }
                }
            } else if check_ids
                && !saw_id
                && attr.name.local == local_name!("id")
                && attr.name.prefix.as_deref().is_none_or(str::is_empty)
            {
                saw_id = true;
                if !attr.value.is_empty() {
                    let ih = hash_ascii_lower_bytes_32(b'#', attr.value.as_bytes());
                    if self.ids.contains(&ih) {
                        return true;
                    }
                }
            }
            if !check_attrs && (!check_ids || saw_id) && (!check_classes || saw_class) {
                break;
            }
        }
        false
    }
}

/// Per-stylesheet table of [`RuleSubjectFilter`] aligned with `RuleIndex::rules`.
#[derive(Default)]
pub(super) struct InvalidationTable {
    per_rule: Vec<RuleSubjectFilter>,
}

impl InvalidationTable {
    pub(super) fn build(rules: &[CompiledRule]) -> Self {
        let mut per_rule: Vec<RuleSubjectFilter> =
            rules.iter().map(RuleSubjectFilter::from_rule).collect();
        per_rule.shrink_to_fit();
        Self { per_rule }
    }

    /// Build the unioned [`InvalidationSet`] covering all rule indices in
    /// `rules`. Degrades conservatively to `whole_subtree = true` if any rule
    /// has an unkeyed/root subject or the union exceeds `MAX_INVALIDATION_KEYS`.
    pub(super) fn union_for_rules(&self, rules: &[usize]) -> InvalidationSet {
        let mut out = InvalidationSet::default();
        if rules.is_empty() {
            return out;
        }
        let mut total = 0usize;
        for &ri in rules {
            let Some(rf) = self.per_rule.get(ri) else {
                out.whole_subtree = true;
                return out;
            };
            if rf.whole_subtree {
                out.whole_subtree = true;
                return out;
            }
            for &h in &rf.classes {
                if !out.classes.contains(&h) {
                    out.classes.push(h);
                    total += 1;
                }
            }
            for &h in &rf.ids {
                if !out.ids.contains(&h) {
                    out.ids.push(h);
                    total += 1;
                }
            }
            for &h in &rf.tags {
                if !out.tags.contains(&h) {
                    out.tags.push(h);
                    total += 1;
                }
            }
            for &h in &rf.attrs {
                if !out.attrs.contains(&h) {
                    out.attrs.push(h);
                    total += 1;
                }
            }
            if total > MAX_INVALIDATION_KEYS {
                out.whole_subtree = true;
                return out;
            }
        }
        out
    }
}

/// Extract one concrete Bloom-filter hash (matching `bloom.rs::for_each_element_hash`)
/// from a selector's rightmost compound, preferring ID > Class > Tag > Attr.
fn rightmost_bloom_hash(selector: &Selector<DitingSelector>, quirks: bool) -> Option<u32> {
    let mut best: Option<(u8, u32)> = None;
    for comp in selector.iter() {
        let cand = match comp {
            Component::ID(id) if !quirks => Some((4, djb2_hash(id.0.as_bytes()))),
            Component::Class(class) if !quirks => Some((3, djb2_hash(class.0.as_bytes()))),
            Component::LocalName(name) => Some((
                2,
                LocalName::from(name.lower_name.0.as_str()).precomputed_hash(),
            )),
            Component::AttributeInNoNamespaceExists {
                local_name_lower, ..
            } => Some((
                1,
                LocalName::from(local_name_lower.0.as_str()).precomputed_hash(),
            )),
            Component::AttributeInNoNamespace { local_name, .. } => {
                let lower = local_name.0.as_str().to_ascii_lowercase();
                Some((1, LocalName::from(lower.as_str()).precomputed_hash()))
            }
            Component::AttributeOther(attr) => Some((
                1,
                LocalName::from(attr.local_name_lower.0.as_str()).precomputed_hash(),
            )),
            _ => None,
        };
        if let Some((rank, h)) = cand
            && best.is_none_or(|(br, _)| rank > br)
        {
            best = Some((rank, h));
        }
    }
    best.map(|(_, h)| h)
}

/// For ancestor `:is(...)` / `:where(...)` compounds (e.g. Tailwind v4
/// `:is(.badge-0, .chip-0) > :where(span, strong)`) that `AncestorHashes`
/// skips because they are disjunctions, collect the union of branch hashes
/// whenever EVERY branch in the list yields a concrete Bloom hash.
fn collect_disjunctive_ancestor_hashes(
    selector: &Selector<DitingSelector>,
    quirks: bool,
) -> Vec<u32> {
    if selector_crosses_shadow(selector) {
        return Vec::new();
    }
    let mut in_ancestor_compound = false;
    let mut best_group: Vec<u32> = Vec::new();
    for comp in selector.iter_raw_match_order() {
        match comp {
            Component::Combinator(Combinator::Child | Combinator::Descendant) => {
                in_ancestor_compound = true;
            }
            Component::Combinator(_) => {
                in_ancestor_compound = false;
            }
            Component::Is(list) | Component::Where(list)
                if in_ancestor_compound && !list.slice().is_empty() && list.slice().len() <= 8 =>
            {
                let mut group = Vec::with_capacity(list.slice().len());
                let mut all_ok = true;
                for sub in list.slice() {
                    if let Some(h) = rightmost_bloom_hash(sub, quirks) {
                        if !group.contains(&h) {
                            group.push(h);
                        }
                    } else {
                        all_ok = false;
                        break;
                    }
                }
                if all_ok
                    && !group.is_empty()
                    && (best_group.is_empty() || group.len() < best_group.len())
                {
                    best_group = group;
                }
            }
            _ => {}
        }
    }
    best_group
}

/// Per-sub-selector Bloom prefilter combining 2-cycle register [`Bloom128`]
/// cumulative/parent/grandparent masks, Servo's conjunctive [`AncestorHashes`],
/// an optional disjunctive `:is()`/`:where()` ancestor hash set, and top-level
/// interaction state requirements (`:hover`/`:active`/`:focus*`).
pub(in crate::selector) struct SelectorBloomFilter {
    pub(super) fast_mask: Bloom128,
    pub(super) parent_mask: Bloom128,
    pub(super) gp_mask: Bloom128,
    pub(in crate::selector) ancestor: AncestorHashes,
    pub(in crate::selector) any_anc_hashes: Box<[u32]>,
    pub(super) req_state_mask: u8,
    pub(in crate::selector) crosses_shadow: bool,
    pub(in crate::selector) has_part: bool,
    pub(in crate::selector) specificity: u32,
}

impl SelectorBloomFilter {
    pub(super) fn new(selector: &Selector<DitingSelector>, quirks_mode: QuirksMode) -> Self {
        let crosses_shadow = selector_crosses_shadow(selector);
        let has_part = crosses_shadow && selector_has_part(selector);
        let specificity = selector.specificity();
        let (fast_mask, parent_mask, gp_mask, req_state_mask) = if crosses_shadow {
            (Bloom128::ZERO, Bloom128::ZERO, Bloom128::ZERO, 0)
        } else {
            let fm = selector_ancestor_bloom128(selector);
            let (pm, gm) = selector_child_blooms128(selector);
            let rsm = selector_required_state_mask(selector);
            (fm, pm, gm, rsm)
        };
        let ancestor = AncestorHashes::new(selector, quirks_mode);
        let any_anc_hashes = if !crosses_shadow && ancestor.packed_hashes == [0, 0, 0] {
            collect_disjunctive_ancestor_hashes(selector, quirks_mode == QuirksMode::Quirks)
                .into_boxed_slice()
        } else {
            Box::default()
        };
        Self {
            fast_mask,
            parent_mask,
            gp_mask,
            ancestor,
            any_anc_hashes,
            req_state_mask,
            crosses_shadow,
            has_part,
            specificity,
        }
    }
}

/// Boxed `::before`/`::after` common Bloom masks and compiled fast plans,
/// allocated only on rules that actually carry pseudo-element selectors (~5%
/// of rules) to keep [`RuleAncestorHashes`] compact and L1/L2 cache-friendly.
pub(super) struct PseudoListPlans {
    pub(super) before_common_mask: Bloom128,
    pub(super) before_parent_mask: Bloom128,
    pub(super) before_gp_mask: Bloom128,
    pub(super) after_common_mask: Bloom128,
    pub(super) after_parent_mask: Bloom128,
    pub(super) after_gp_mask: Bloom128,
    pub(super) before_common_state: u8,
    pub(super) after_common_state: u8,
    pub(super) before_plan: FastListPlan,
    pub(super) after_plan: FastListPlan,
}

/// Precomputed per-sub-selector Bloom prefilters and single-compound/chain fast
/// plans for one rule, aligned with `CompiledRule::{plain, routing.before,
/// routing.after}` under the index's quirks mode.
pub(in crate::selector) struct RuleAncestorHashes {
    pub(in crate::selector) plain: Vec<SelectorBloomFilter>,
    pub(in crate::selector) before: Vec<SelectorBloomFilter>,
    pub(in crate::selector) after: Vec<SelectorBloomFilter>,
    pub(super) plain_common_mask: Bloom128,
    pub(super) plain_parent_mask: Bloom128,
    pub(super) plain_gp_mask: Bloom128,
    pub(super) plain_plan: FastListPlan,
    pub(super) pseudo_plans: Option<Box<PseudoListPlans>>,
    pub(super) plain_common_state: u8,
    pub(super) rule_req_state: u8,
}

impl RuleAncestorHashes {
    pub(super) fn empty() -> Self {
        Self {
            plain: Vec::new(),
            before: Vec::new(),
            after: Vec::new(),
            plain_common_mask: Bloom128::ZERO,
            plain_parent_mask: Bloom128::ZERO,
            plain_gp_mask: Bloom128::ZERO,
            plain_plan: FastListPlan::Never,
            pseudo_plans: None,
            plain_common_state: 0,
            rule_req_state: 0,
        }
    }

    /// Rule-wide required cumulative ancestor `Bloom128` mask (intersection across
    /// every non-empty selector list of the rule). An element whose ancestor
    /// Bloom does not contain this mask cannot match any list of the rule.
    #[inline]
    pub(super) fn rule_common_cum_mask(&self) -> Bloom128 {
        let mut any = false;
        let mut mask = Bloom128::ZERO;
        if !matches!(self.plain_plan, FastListPlan::Never) {
            any = true;
            mask = self.plain_common_mask;
        }
        if let Some(pp) = self.pseudo_plans.as_deref() {
            if !matches!(pp.before_plan, FastListPlan::Never) {
                mask = if any {
                    mask.intersect(pp.before_common_mask)
                } else {
                    any = true;
                    pp.before_common_mask
                };
            }
            if !matches!(pp.after_plan, FastListPlan::Never) {
                mask = if any {
                    mask.intersect(pp.after_common_mask)
                } else {
                    pp.after_common_mask
                };
            }
        }
        mask
    }
}

/// Emit minimal scoped patch ops (`opcode 1` purge + `opcode 2/3/4` add)
/// capturing the exact slot-level diff of a single `wide` rule `r` between its
/// pre-probe `(old_n, old_p0, old_p1)` hit slices and post-probe `(new_n,
/// new_p0, new_p1)` slices. All slices are strictly ascending by slot index.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_wide_rule_diff<F>(
    r: usize,
    old_n: &[(usize, u32)],
    new_n: &[(usize, u32)],
    old_p0: &[(usize, u32)],
    new_p0: &[(usize, u32)],
    old_p1: &[(usize, u32)],
    new_p1: &[(usize, u32)],
    on_patch: &mut F,
) where
    F: FnMut(u8, &[usize], &[usize], &[(usize, usize, u32)]),
{
    if old_n == new_n && old_p0 == new_p0 && old_p1 == new_p1 {
        return;
    }
    let collect_diff = |old_v: &[(usize, u32)], new_v: &[(usize, u32)], out: &mut Vec<usize>| {
        let (mut i, mut j) = (0usize, 0usize);
        while i < old_v.len() && j < new_v.len() {
            let (os, osp) = old_v[i];
            let (ns, nsp) = new_v[j];
            if os < ns {
                out.push(os);
                i += 1;
            } else if ns < os {
                out.push(ns);
                j += 1;
            } else {
                if osp != nsp {
                    out.push(os);
                }
                i += 1;
                j += 1;
            }
        }
        while i < old_v.len() {
            out.push(old_v[i].0);
            i += 1;
        }
        while j < new_v.len() {
            out.push(new_v[j].0);
            j += 1;
        }
    };
    let mut changed: Vec<usize> = Vec::new();
    collect_diff(old_n, new_n, &mut changed);
    collect_diff(old_p0, new_p0, &mut changed);
    collect_diff(old_p1, new_p1, &mut changed);
    if changed.is_empty() {
        return;
    }
    changed.sort_unstable();
    changed.dedup();
    on_patch(1, &[r], &changed, &[]);

    let emit_added = |op: u8, new_v: &[(usize, u32)], on_patch: &mut F| {
        if new_v.is_empty() {
            return;
        }
        let mut triples: Vec<(usize, usize, u32)> = Vec::new();
        let (mut ci, mut ni) = (0usize, 0usize);
        while ci < changed.len() && ni < new_v.len() {
            let cs = changed[ci];
            let (ns, spec) = new_v[ni];
            if cs < ns {
                ci += 1;
            } else if ns < cs {
                ni += 1;
            } else {
                triples.push((ns, r, spec));
                ci += 1;
                ni += 1;
            }
        }
        if !triples.is_empty() {
            on_patch(op, &[], &[], &triples);
        }
    };
    emit_added(2, new_n, on_patch);
    emit_added(3, new_p0, on_patch);
    emit_added(4, new_p1, on_patch);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selector::parse_selector;
    use crate::tree_sink::parse_html;

    #[test]
    fn bloom128_handles_child_descendant_and_sibling_combinators_soundly() {
        let tree = parse_html(
            "<html><body><section id='s' class='outer'><div class='mid'>\
             <em class='sib'></em><span class='leaf'>x</span></div></section></body></html>",
        );
        let inner = tree.borrow_inner();
        let section = tree.get_element_by_id("s").unwrap();
        let mid = tree.query_selector(".mid").unwrap().unwrap();
        let span = tree.query_selector(".leaf").unwrap().unwrap();

        let mut fast = FastAncestorBloom::new();
        let anc_of_span = fast.sync_to_parent(&inner, Some(mid));
        assert!(anc_of_span.contains_all(elem_bloom128(
            inner.nodes[section.index()].as_ref().unwrap()
        )));
        assert!(
            anc_of_span.contains_all(elem_bloom128(inner.nodes[mid.index()].as_ref().unwrap()))
        );

        // `section.outer > .mid > .sib + .leaf`: section & .mid ARE ancestors of .leaf; .sib is NOT.
        let sel1 = parse_selector("section.outer > .mid > .sib + .leaf").unwrap();
        let m1 = selector_ancestor_bloom128(&sel1.slice()[0]);
        assert!(!m1.is_empty());
        assert!(anc_of_span.contains_all(m1));

        // Unrelated ancestor `.missing .leaf` must be rejected by Bloom128.
        let sel_miss = parse_selector(".missing-ancestor .leaf").unwrap();
        let m_miss = selector_ancestor_bloom128(&sel_miss.slice()[0]);
        assert!(!anc_of_span.contains_all(m_miss));

        // Shadow-crossing `:host(.x) .leaf` yields ZERO mask (never false-rejects).
        let sel_host = parse_selector(":host(.x) .leaf").unwrap();
        assert!(selector_ancestor_bloom128(&sel_host.slice()[0]).is_empty());

        // Direct-parent and grandparent Bloom128 masks for `>` chains.
        let anc_blooms = fast.sync_to_parent_blooms(&inner, Some(mid));
        let sel_child2 = parse_selector("section.outer > .mid > .leaf").unwrap();
        let (p_m, gp_m) = selector_child_blooms128(&sel_child2.slice()[0]);
        assert!(!p_m.is_empty() && !gp_m.is_empty());
        assert!(anc_blooms.matches(
            selector_ancestor_bloom128(&sel_child2.slice()[0]),
            p_m,
            gp_m
        ));
        // Wrong direct parent (`section.outer > .leaf`) must fail parent_mask even though `section.outer` is in `cum`.
        let sel_wrong_p = parse_selector("section.outer > .leaf").unwrap();
        let (wp, wgp) = selector_child_blooms128(&sel_wrong_p.slice()[0]);
        assert!(
            anc_blooms
                .cum
                .contains_all(selector_ancestor_bloom128(&sel_wrong_p.slice()[0]))
        );
        assert!(!anc_blooms.matches(selector_ancestor_bloom128(&sel_wrong_p.slice()[0]), wp, wgp));
        // Sibling combinator terminates child depth cleanly (`section.outer > .mid > .sib + .leaf` -> ZERO direct-parent mask).
        let (sp, sgp) = selector_child_blooms128(&sel1.slice()[0]);
        assert!(sp.is_empty() && sgp.is_empty());

        let _ = span;
    }

    #[test]
    fn invalidation_set_filters_unrelated_descendants_and_respects_unkeyed_rules() {
        let tree = parse_html(
            "<html><body><div class='parent'><span class='target'>1</span>\
             <p class='noise'>2</p><b data-k='1'>3</b></div></body></html>",
        );
        let target = tree.query_selector(".target").unwrap().unwrap();
        let noise = tree.query_selector(".noise").unwrap().unwrap();
        let attr_b = tree.query_selector("[data-k]").unwrap().unwrap();

        let idx = tree.compile_rule_index(&[
            ".parent.active .target",
            ".parent.active [data-k]",
            ".parent.active *",
        ]);
        let inner = tree.borrow_inner();

        let set_scoped = idx.invalidation.union_for_rules(&[0, 1]);
        assert!(!set_scoped.is_unrestricted());
        assert!(set_scoped.matches_node(inner.nodes[target.index()].as_ref().unwrap()));
        assert!(set_scoped.matches_node(inner.nodes[attr_b.index()].as_ref().unwrap()));
        assert!(!set_scoped.matches_node(inner.nodes[noise.index()].as_ref().unwrap()));

        // Including an unkeyed rule degrades conservatively to whole_subtree.
        let set_wide = idx.invalidation.union_for_rules(&[0, 2]);
        assert!(set_wide.is_unrestricted());
    }
}
