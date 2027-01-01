//! Rightmost-compound rule bucketing, `RuleBuckets` probing, and `unkeyed_gated`
//! partitioning for [`super::super::probe`].
//!
//! Split out of `fast_match.rs` to keep both files well under the 1,500-line
//! god-file cap (ARCHITECTURE.md §6 P2).

use diting_html5ever::{LocalName, local_name};
use diting_selectors::parser::{Component, Selector, SelectorList};
use rustc_hash::FxHashMap;

use super::super::super::rule_compile::{CompiledRule, RuleKey, rightmost_key};
use super::super::super::{DitingSelector, PseudoClass};
use super::super::invalidation::{Bloom128, RuleAncestorHashes};
use super::{FastListPlan, STATE_SUBJ_FOCUS, TREE_STATE_MASK, is_html_ascii_ws};
use crate::tree::{Node, NodeData, NodeId};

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
    pub(in crate::selector) subj_focus_only: bool,
}

/// Cached static candidate elements & `SubBuckets` for repeated `wide` rule
/// reprobes in `within.rs` (e.g., repeated checkbox/focus/hover toggles with
/// unchanged DOM structure and unchanged classes/ids/attrs).
pub(crate) struct WithinWideCache {
    pub(in crate::selector::match_index) root: NodeId,
    pub(in crate::selector::match_index) rules: Box<[usize]>,
    pub(in crate::selector::match_index) sub: super::super::probe::SubBuckets,
    pub(in crate::selector::match_index) candidate_elems: Box<[NodeId]>,
    pub(in crate::selector::match_index) has_shadow_crossing: bool,
}

/// Compute the interaction-state bits required by EVERY non-empty selector list
/// (`plain`, `before`, `after`) of a rule, plus its rule-wide `(cum, parent, gp)`
/// Bloom128 gate masks for `unkeyed_gated` partitioning.
pub(in crate::selector::match_index) fn rule_gate_masks_full(
    rh: &RuleAncestorHashes,
) -> Option<(Bloom128, Bloom128, Bloom128, u8)> {
    let mut any = false;
    let mut cum = Bloom128::ZERO;
    let mut parent = Bloom128::ZERO;
    let mut gp = Bloom128::ZERO;
    let mut req_state = 0u8;

    let mut fold_plan = |plan: &FastListPlan, c: Bloom128, p: Bloom128, g: Bloom128, st: u8| {
        if matches!(plan, FastListPlan::Never) {
            return;
        }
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
    };
    fold_plan(
        &rh.plain_plan,
        rh.plain_common_mask,
        rh.plain_parent_mask,
        rh.plain_gp_mask,
        rh.plain_common_state,
    );
    if let Some(pp) = rh.pseudo_plans.as_deref() {
        fold_plan(
            &pp.before_plan,
            pp.before_common_mask,
            pp.before_parent_mask,
            pp.before_gp_mask,
            pp.before_common_state,
        );
        fold_plan(
            &pp.after_plan,
            pp.after_common_mask,
            pp.after_parent_mask,
            pp.after_gp_mask,
            pp.after_common_state,
        );
    }
    any.then_some((cum, parent, gp, req_state))
}

/// Compute the tree-wide interaction-state bits (`STATE_HOVER | STATE_ACTIVE |
/// STATE_FOCUS`) required by EVERY non-empty selector list (`plain`, `before`,
/// `after`) of a rule, plus its rule-wide `(cum, parent, gp)` Bloom128 gate masks.
pub(in crate::selector::match_index) fn rule_gate_masks(
    rh: &RuleAncestorHashes,
) -> Option<(Bloom128, Bloom128, Bloom128, u8)> {
    rule_gate_masks_full(rh).map(|(c, p, g, st)| (c, p, g, st & TREE_STATE_MASK))
}

fn selector_is_root_only(selector: &Selector<DitingSelector>, depth: u8) -> bool {
    let mut is_where_lists: Vec<&SelectorList<DitingSelector>> = Vec::new();
    for comp in selector.iter() {
        match comp {
            Component::Root | Component::NonTSPseudoClass(PseudoClass::Root) => {
                return true;
            }
            Component::Is(list) | Component::Where(list)
                if depth < 2 && !list.slice().is_empty() =>
            {
                is_where_lists.push(list);
            }
            _ => {}
        }
    }
    for list in is_where_lists {
        if list
            .slice()
            .iter()
            .all(|sub| selector_is_root_only(sub, depth + 1))
        {
            return true;
        }
    }
    false
}

/// Compact pre-extracted rightmost bucket key stored once per leader rule on
/// [`super::super::probe::RuleIndex`] so [`super::super::probe::SubBuckets::build`]
/// never re-walks selectors or calls `CompiledRule::for_each_rightmost_key`.
#[derive(PartialEq, Eq)]
pub(in crate::selector::match_index) enum PrecomputedBucketKey {
    Id(Box<str>),
    Class(Box<str>),
    Attr(Box<str>),
    Tag(Box<str>),
    Root,
    Unkeyed,
}

/// Insert pre-extracted rightmost keys for one rule into `buckets`.
#[inline]
pub(in crate::selector::match_index) fn insert_precomputed_rule_keys(
    keys: &[PrecomputedBucketKey],
    ri_u32: u32,
    quirks: bool,
    buckets: &mut RuleBuckets,
) {
    for k in keys {
        match k {
            PrecomputedBucketKey::Id(id) => buckets.insert_id(id, ri_u32, quirks),
            PrecomputedBucketKey::Class(c) => buckets.insert_class(c, ri_u32, quirks),
            PrecomputedBucketKey::Attr(a) => buckets.insert_attr(a, ri_u32),
            PrecomputedBucketKey::Tag(t) => buckets.insert_tag(t, ri_u32),
            PrecomputedBucketKey::Root => buckets.insert_root(ri_u32),
            PrecomputedBucketKey::Unkeyed => buckets.unkeyed.push(ri_u32),
        }
    }
}

/// Bucket one compiled rule into `buckets` and optionally record its compact
/// precomputed bucket keys into `out_keys`, recognizing Servo's
/// `Component::Root` in addition to `PseudoClass::Root` so `:root` rules land
/// in `root_only` instead of polluting `unkeyed` on every element.
pub(in crate::selector::match_index) fn bucket_compiled_rule_recording(
    rule: &CompiledRule,
    ri_u32: u32,
    quirks: bool,
    buckets: &mut RuleBuckets,
    mut out_keys: Option<&mut Vec<PrecomputedBucketKey>>,
) {
    let mut bucketed = false;
    let mut has_any_sel = false;
    let mut has_unkeyed = false;
    rule.for_each_rightmost_key(|key| {
        has_any_sel = true;
        match key {
            Some(RuleKey::Id(id)) => {
                buckets.insert_id(id, ri_u32, quirks);
                if let Some(out) = out_keys.as_deref_mut() {
                    out.push(PrecomputedBucketKey::Id(id.into()));
                }
                bucketed = true;
            }
            Some(RuleKey::Class(class)) => {
                buckets.insert_class(class, ri_u32, quirks);
                if let Some(out) = out_keys.as_deref_mut() {
                    out.push(PrecomputedBucketKey::Class(class.into()));
                }
                bucketed = true;
            }
            Some(RuleKey::Attr(attr)) => {
                buckets.insert_attr(attr.as_ref(), ri_u32);
                if let Some(out) = out_keys.as_deref_mut() {
                    out.push(PrecomputedBucketKey::Attr(
                        attr.into_owned().into_boxed_str(),
                    ));
                }
                bucketed = true;
            }
            Some(RuleKey::Tag(tag)) => {
                buckets.insert_tag(tag, ri_u32);
                if let Some(out) = out_keys.as_deref_mut() {
                    out.push(PrecomputedBucketKey::Tag(tag.into()));
                }
                bucketed = true;
            }
            Some(RuleKey::Root) => {
                buckets.insert_root(ri_u32);
                if let Some(out) = out_keys.as_deref_mut() {
                    out.push(PrecomputedBucketKey::Root);
                }
                bucketed = true;
            }
            None => {
                has_unkeyed = true;
            }
        }
    });
    if !has_any_sel {
        return;
    }
    if has_unkeyed {
        let mut all_unkeyed_are_root = true;
        let mut any_root = false;
        rule.for_each_selector_list(|list| {
            for sel in list.slice() {
                if rightmost_key(sel).is_none() {
                    if selector_is_root_only(sel, 0) {
                        any_root = true;
                    } else {
                        all_unkeyed_are_root = false;
                    }
                }
            }
        });
        if all_unkeyed_are_root && any_root {
            buckets.insert_root(ri_u32);
            if let Some(out) = out_keys {
                out.push(PrecomputedBucketKey::Root);
            }
            return;
        }
    }
    if has_unkeyed || !bucketed {
        buckets.unkeyed.push(ri_u32);
        if let Some(out) = out_keys {
            out.push(PrecomputedBucketKey::Unkeyed);
        }
    }
}

/// Bucket one compiled rule into `buckets` without recording precomputed keys.
#[allow(dead_code)]
pub(in crate::selector::match_index) fn bucket_compiled_rule(
    rule: &CompiledRule,
    ri_u32: u32,
    quirks: bool,
    buckets: &mut RuleBuckets,
) {
    bucket_compiled_rule_recording(rule, ri_u32, quirks, buckets, None);
}

type SmallClassEntries = Box<[(Box<str>, Box<[u32]>)]>;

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
    /// Bitmask of byte lengths (`1 << len.min(63)`) present in `by_attr` / `by_tag` / `by_class` / `by_id`.
    /// ASCII lowercasing never changes byte length, so a 1-cycle shift+AND
    /// soundly rejects non-matching names with zero hashing.
    by_attr_len_mask: u64,
    by_tag_len_mask: u64,
    by_class_len_mask: u64,
    by_id_len_mask: u64,
    /// 128-bit ASCII-case-folded first-byte filter (`b | 0x20` for ASCII, bit 127
    /// for non-ASCII) for `by_attr` / `by_class` / `by_id`, rejecting misses in 2 cycles.
    by_attr_first_mask: [u64; 2],
    by_class_first_mask: [u64; 2],
    by_id_first_mask: [u64; 2],
    by_attr_has_class: bool,
    by_attr_has_id: bool,
    /// Interned `LocalName` lookup mirrors of `by_attr` / `by_tag` (zero string
    /// hashing via `PrecomputedHash` on lowercase HTML/SVG names).
    by_attr_local: FxHashMap<LocalName, Box<[u32]>>,
    by_tag_local: FxHashMap<LocalName, Box<[u32]>>,
    /// Inline fast-path tables when `by_attr` / `by_tag` / `by_class` have `1..=4`
    /// keys (common in `SubBuckets` & Complex-DOM), avoiding `FxHashMap` probes.
    by_attr_small: Box<[(LocalName, Box<[u32]>)]>,
    by_tag_small: Box<[(LocalName, Box<[u32]>)]>,
    by_class_small: SmallClassEntries,
}

#[inline(always)]
fn first_byte_mask_insert(mask: &mut [u64; 2], s: &str) {
    let bit = match s.as_bytes().first().copied() {
        Some(b) if b < 128 => (b | 0x20) as usize,
        _ => 127usize,
    };
    mask[bit >> 6] |= 1u64 << (bit & 63);
}

#[inline(always)]
fn first_byte_mask_hit(mask: [u64; 2], b: u8) -> bool {
    let bit = if b < 128 {
        (b | 0x20) as usize
    } else {
        127usize
    };
    (mask[bit >> 6] & (1u64 << (bit & 63))) != 0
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

        let mut attr_mask = 0u64;
        let mut attr_first = [0u64; 2];
        let mut attr_local = if self.by_attr.len() > 4 {
            FxHashMap::with_capacity_and_hasher(self.by_attr.len(), Default::default())
        } else {
            FxHashMap::default()
        };
        for (k, v) in &self.by_attr {
            attr_mask |= 1u64 << k.len().min(63);
            first_byte_mask_insert(&mut attr_first, k);
            if self.by_attr.len() > 4 {
                attr_local.insert(LocalName::from(k.as_str()), v.as_slice().into());
            }
        }
        attr_local.shrink_to_fit();
        self.by_attr_len_mask = attr_mask;
        self.by_attr_first_mask = attr_first;
        self.by_attr_has_class = self.by_attr.contains_key("class");
        self.by_attr_has_id = self.by_attr.contains_key("id");
        self.by_attr_small = if !self.by_attr.is_empty() && self.by_attr.len() <= 4 {
            self.by_attr
                .iter()
                .map(|(k, v)| (LocalName::from(k.as_str()), v.as_slice().into()))
                .collect::<Vec<_>>()
                .into_boxed_slice()
        } else {
            Box::default()
        };
        self.by_attr_local = attr_local;

        let mut tag_mask = 0u64;
        let mut tag_local = if self.by_tag.len() > 4 {
            FxHashMap::with_capacity_and_hasher(self.by_tag.len(), Default::default())
        } else {
            FxHashMap::default()
        };
        for (k, v) in &self.by_tag {
            tag_mask |= 1u64 << k.len().min(63);
            if self.by_tag.len() > 4 {
                tag_local.insert(LocalName::from(k.as_str()), v.as_slice().into());
            }
        }
        tag_local.shrink_to_fit();
        self.by_tag_len_mask = tag_mask;
        self.by_tag_small = if !self.by_tag.is_empty() && self.by_tag.len() <= 4 {
            self.by_tag
                .iter()
                .map(|(k, v)| (LocalName::from(k.as_str()), v.as_slice().into()))
                .collect::<Vec<_>>()
                .into_boxed_slice()
        } else {
            Box::default()
        };
        self.by_tag_local = tag_local;

        let mut class_mask = 0u64;
        let mut class_first = [0u64; 2];
        for k in self.by_class.keys() {
            class_mask |= 1u64 << k.len().min(63);
            first_byte_mask_insert(&mut class_first, k);
        }
        self.by_class_len_mask = class_mask;
        self.by_class_first_mask = class_first;
        self.by_class_small = if !self.by_class.is_empty() && self.by_class.len() <= 4 {
            self.by_class
                .iter()
                .map(|(k, v)| (k.as_str().into(), v.as_slice().into()))
                .collect::<Vec<_>>()
                .into_boxed_slice()
        } else {
            Box::default()
        };

        let mut id_mask = 0u64;
        let mut id_first = [0u64; 2];
        for k in self.by_id.keys() {
            id_mask |= 1u64 << k.len().min(63);
            first_byte_mask_insert(&mut id_first, k);
        }
        self.by_id_len_mask = id_mask;
        self.by_id_first_mask = id_first;
    }

    /// Lightweight compaction for temporary/MRU [`SubBuckets`]: deduplicates
    /// bucket vectors without `shrink_to_fit()` reallocation churn and moves
    /// small (`<= 4` keys) maps directly into `by_*_small` without retaining
    /// duplicate `HashMap` allocations.
    pub(in crate::selector) fn compact_sub(&mut self, quirks: bool) {
        for v in self.by_id.values_mut() {
            v.dedup();
        }
        for v in self.by_class.values_mut() {
            v.dedup();
        }
        for v in self.by_attr.values_mut() {
            v.dedup();
        }
        for v in self.by_tag.values_mut() {
            v.dedup();
        }
        self.root_only.dedup();
        self.unkeyed.dedup();

        let mut attr_mask = 0u64;
        let mut attr_first = [0u64; 2];
        self.by_attr_has_class = self.by_attr.contains_key("class");
        self.by_attr_has_id = self.by_attr.contains_key("id");
        if !self.by_attr.is_empty() && self.by_attr.len() <= 4 {
            let mut small = Vec::with_capacity(self.by_attr.len());
            for (k, v) in self.by_attr.drain() {
                attr_mask |= 1u64 << k.len().min(63);
                first_byte_mask_insert(&mut attr_first, &k);
                small.push((LocalName::from(k.as_str()), v.into_boxed_slice()));
            }
            self.by_attr_small = small.into_boxed_slice();
        } else if !self.by_attr.is_empty() {
            let mut attr_local =
                FxHashMap::with_capacity_and_hasher(self.by_attr.len(), Default::default());
            for (k, v) in &self.by_attr {
                attr_mask |= 1u64 << k.len().min(63);
                first_byte_mask_insert(&mut attr_first, k);
                attr_local.insert(LocalName::from(k.as_str()), v.as_slice().into());
            }
            self.by_attr_local = attr_local;
        }
        self.by_attr_len_mask = attr_mask;
        self.by_attr_first_mask = attr_first;

        let mut tag_mask = 0u64;
        if !self.by_tag.is_empty() && self.by_tag.len() <= 4 {
            let mut small = Vec::with_capacity(self.by_tag.len());
            for (k, v) in self.by_tag.drain() {
                tag_mask |= 1u64 << k.len().min(63);
                small.push((LocalName::from(k.as_str()), v.into_boxed_slice()));
            }
            self.by_tag_small = small.into_boxed_slice();
        } else if !self.by_tag.is_empty() {
            let mut tag_local =
                FxHashMap::with_capacity_and_hasher(self.by_tag.len(), Default::default());
            for (k, v) in &self.by_tag {
                tag_mask |= 1u64 << k.len().min(63);
                tag_local.insert(LocalName::from(k.as_str()), v.as_slice().into());
            }
            self.by_tag_local = tag_local;
        }
        self.by_tag_len_mask = tag_mask;

        let mut class_mask = 0u64;
        let mut class_first = [0u64; 2];
        if !quirks && !self.by_class.is_empty() && self.by_class.len() <= 4 {
            let mut small = Vec::with_capacity(self.by_class.len());
            for (k, v) in self.by_class.drain() {
                class_mask |= 1u64 << k.len().min(63);
                first_byte_mask_insert(&mut class_first, &k);
                small.push((k.into_boxed_str(), v.into_boxed_slice()));
            }
            self.by_class_small = small.into_boxed_slice();
        } else {
            for k in self.by_class.keys() {
                class_mask |= 1u64 << k.len().min(63);
                first_byte_mask_insert(&mut class_first, k);
            }
        }
        self.by_class_len_mask = class_mask;
        self.by_class_first_mask = class_first;

        let mut id_mask = 0u64;
        let mut id_first = [0u64; 2];
        for k in self.by_id.keys() {
            id_mask |= 1u64 << k.len().min(63);
            first_byte_mask_insert(&mut id_first, k);
        }
        self.by_id_len_mask = id_mask;
        self.by_id_first_mask = id_first;
    }

    pub(in crate::selector::match_index) fn partition_unkeyed(
        &mut self,
        rule_hashes: &[RuleAncestorHashes],
    ) {
        if self.unkeyed.is_empty() {
            return;
        }
        let mut kept = Vec::new();
        for ri_u32 in self.unkeyed.drain(..) {
            let Some(rh) = rule_hashes.get(ri_u32 as usize) else {
                kept.push(ri_u32);
                continue;
            };
            let Some((cum, parent, gp, full_state)) = rule_gate_masks_full(rh) else {
                continue;
            };
            let req_state = full_state & TREE_STATE_MASK;
            let subj_focus_only = (full_state & STATE_SUBJ_FOCUS) != 0;
            if !cum.is_empty() || !parent.is_empty() || !gp.is_empty() || req_state != 0 {
                self.unkeyed_gated.push(UnkeyedGatedEntry {
                    ri: ri_u32,
                    cum,
                    parent,
                    gp,
                    req_state,
                    subj_focus_only,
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
        let local_name = match &node.data {
            NodeData::Element { name, .. } if name.local.as_str() == local => name.local.clone(),
            _ => LocalName::from(local),
        };
        let mut buf: Vec<u32> = Vec::with_capacity(16);
        let need_sort = self
            .probe_element_with_attrs(
                &local_name,
                node.attrs().unwrap_or(&[]),
                quirks,
                is_root,
                &mut buf,
            )
            .0;
        let prev_last = candidates.last().copied();
        candidates.reserve(buf.len());
        let mut out_unsorted = need_sort;
        if let Some(last) = prev_last
            && let Some(&first) = buf.first()
            && (first as usize) <= last
        {
            out_unsorted = true;
        }
        for r in buf {
            candidates.push(r as usize);
        }
        out_unsorted
    }

    pub(in crate::selector::match_index) fn probe_element_with_attrs<'n>(
        &self,
        local_name: &LocalName,
        attrs: &'n [crate::tree::Attribute],
        quirks: bool,
        is_root: bool,
        candidates: &mut Vec<u32>,
    ) -> (bool, Option<&'n str>, Option<&'n str>) {
        let mut need_sort = false;
        let mut class_val: Option<&'n str> = None;
        let mut id_val: Option<&'n str> = None;
        #[inline(always)]
        fn push_slice(rules: &[u32], candidates: &mut Vec<u32>, need_sort: &mut bool) {
            match rules {
                [] => {}
                &[r] => {
                    if !*need_sort
                        && let Some(&last) = candidates.last()
                        && r <= last
                    {
                        *need_sort = true;
                    }
                    candidates.push(r);
                }
                _ => {
                    if !*need_sort
                        && let Some(&last) = candidates.last()
                        && rules[0] <= last
                    {
                        *need_sort = true;
                    }
                    candidates.extend_from_slice(rules);
                }
            }
        }
        if !self.unkeyed.is_empty() {
            push_slice(&self.unkeyed, candidates, &mut need_sort);
        }
        if is_root && !self.root_only.is_empty() {
            push_slice(&self.root_only, candidates, &mut need_sort);
        }
        if !self.by_tag_small.is_empty() || !self.by_tag.is_empty() {
            let local = local_name.as_str();
            if self.by_tag_len_mask == 0
                || (self.by_tag_len_mask & (1u64 << local.len().min(63))) != 0
            {
                if !self.by_tag_small.is_empty() {
                    for (k, rules) in self.by_tag_small.iter() {
                        if *local_name == *k
                            || (local.len() == k.len() && local.eq_ignore_ascii_case(k.as_str()))
                        {
                            push_slice(rules, candidates, &mut need_sort);
                            break;
                        }
                    }
                } else if let Some(rules) = self.by_tag_local.get(local_name) {
                    push_slice(rules, candidates, &mut need_sort);
                } else if self.by_tag_local.is_empty()
                    || local.as_bytes().iter().any(u8::is_ascii_uppercase)
                {
                    let mut probe = |bucket: &FxHashMap<String, Vec<u32>>, key: &str| {
                        if let Some(rules) = bucket.get(key) {
                            push_slice(rules, candidates, &mut need_sort);
                        }
                    };
                    probe_ascii_lower(&self.by_tag, local, &mut probe);
                }
            }
        }
        let check_attr = !self.by_attr_small.is_empty() || !self.by_attr.is_empty();
        let check_class = !self.by_class_small.is_empty() || !self.by_class.is_empty();
        let check_id = !self.by_id.is_empty();
        if !attrs.is_empty() && (!candidates.is_empty() || check_attr || check_class || check_id) {
            let attr_len_mask = self.by_attr_len_mask;
            let attr_first_mask = self.by_attr_first_mask;
            for attr in attrs {
                let al = &attr.name.local;
                let no_prefix =
                    attr.name.prefix.is_none() || attr.name.prefix.as_deref() == Some("");
                let is_class = class_val.is_none() && *al == local_name!("class") && no_prefix;
                let is_id = !is_class && id_val.is_none() && *al == local_name!("id") && no_prefix;
                if check_attr {
                    let skip_class_id = (is_class && !self.by_attr_has_class && attr_len_mask != 0)
                        || (is_id && !self.by_attr_has_id && attr_len_mask != 0);
                    let ab = al.as_bytes();
                    if !skip_class_id
                        && (attr_len_mask == 0
                            || ((attr_len_mask & (1u64 << ab.len().min(63))) != 0
                                && !ab.is_empty()
                                && first_byte_mask_hit(attr_first_mask, ab[0])))
                    {
                        if !self.by_attr_small.is_empty() {
                            let astr = al.as_str();
                            for (k, rules) in self.by_attr_small.iter() {
                                if *al == *k
                                    || (astr.len() == k.len()
                                        && astr.eq_ignore_ascii_case(k.as_str()))
                                {
                                    push_slice(rules, candidates, &mut need_sort);
                                    break;
                                }
                            }
                        } else if let Some(rules) = self.by_attr_local.get(al) {
                            push_slice(rules, candidates, &mut need_sort);
                        } else if self.by_attr_local.is_empty()
                            || ab.iter().any(u8::is_ascii_uppercase)
                        {
                            let mut probe = |bucket: &FxHashMap<String, Vec<u32>>, key: &str| {
                                if let Some(rules) = bucket.get(key) {
                                    push_slice(rules, candidates, &mut need_sort);
                                }
                            };
                            probe_ascii_lower(&self.by_attr, al.as_str(), &mut probe);
                        }
                    }
                }
                if is_class {
                    class_val = Some(attr.value.as_str());
                    if !check_attr && id_val.is_some() {
                        break;
                    }
                } else if is_id {
                    id_val = Some(attr.value.as_str());
                    if !check_attr && class_val.is_some() {
                        break;
                    }
                }
            }
            if check_id
                && let Some(id) = id_val
                && !id.is_empty()
            {
                let len_ok = self.by_id_len_mask == 0
                    || (self.by_id_len_mask & (1u64 << id.len().min(63))) != 0;
                if len_ok
                    && (self.by_id_len_mask == 0
                        || first_byte_mask_hit(self.by_id_first_mask, id.as_bytes()[0]))
                {
                    let mut probe = |bucket: &FxHashMap<String, Vec<u32>>, key: &str| {
                        if let Some(rules) = bucket.get(key) {
                            push_slice(rules, candidates, &mut need_sort);
                        }
                    };
                    probe(&self.by_id, id);
                    if quirks && id.as_bytes().iter().any(u8::is_ascii_uppercase) {
                        probe_ascii_lower(&self.by_id, id, &mut probe);
                    }
                }
            }
            if check_class
                && let Some(class) = class_val
                && !class.is_empty()
            {
                let class_len_mask = self.by_class_len_mask;
                let class_first_mask = self.by_class_first_mask;
                let small = &self.by_class_small;
                // ASCII whitespace only, same as has_class (takumi #2400).
                let cb = class.as_bytes();
                let clen = cb.len();
                let mut i = 0usize;
                while i < clen {
                    while i < clen && cb[i] <= b' ' && is_html_ascii_ws(cb[i]) {
                        i += 1;
                    }
                    let start = i;
                    loop {
                        while i < clen && cb[i] > b' ' {
                            i += 1;
                        }
                        if i >= clen || is_html_ascii_ws(cb[i]) {
                            break;
                        }
                        i += 1;
                    }
                    if start < i {
                        let tok_len = i - start;
                        if class_len_mask != 0
                            && ((class_len_mask & (1u64 << tok_len.min(63))) == 0
                                || !first_byte_mask_hit(class_first_mask, cb[start]))
                        {
                            continue;
                        }
                        let c = &class[start..i];
                        if !small.is_empty() && !quirks {
                            for (k, rules) in small.iter() {
                                if k.as_ref() == c {
                                    push_slice(rules, candidates, &mut need_sort);
                                    break;
                                }
                            }
                        } else {
                            if let Some(rules) = self.by_class.get(c) {
                                push_slice(rules, candidates, &mut need_sort);
                            }
                            if quirks && cb[start..i].iter().any(u8::is_ascii_uppercase) {
                                let mut probe =
                                    |bucket: &FxHashMap<String, Vec<u32>>, key: &str| {
                                        if let Some(rules) = bucket.get(key) {
                                            push_slice(rules, candidates, &mut need_sort);
                                        }
                                    };
                                probe_ascii_lower(&self.by_class, c, &mut probe);
                            }
                        }
                    }
                }
            }
        }
        (need_sort, class_val, id_val)
    }
}

#[cfg(test)]
mod tests {
    use crate::tree_sink::parse_html;

    #[test]
    fn root_selector_buckets_into_root_only_and_matches_only_root() {
        let tree = parse_html(
            r#"<html class="top"><body><div class="a"><span>hi</span></div></body></html>"#,
        );
        let html = tree.query_selector("html").unwrap().unwrap();
        let div = tree.query_selector("div").unwrap().unwrap();
        let sels = [
            ":root",
            ":root.top",
            ":root, .a",
            ":root:not(.nope)",
            ":is(:root, :root.top)",
            ":is(:root, .a)",
        ];
        let idx = tree.compile_rule_index(&sels);
        // Rules 0..=4 must NOT pollute `unkeyed`; rule 5 (`:is(:root, .a)`) must
        // stay in `unkeyed` so `.a` descendants are still matched soundly.
        assert_eq!(idx.buckets.unkeyed, vec![5]);
        assert!(idx.buckets.unkeyed_gated.is_empty());
        assert!(idx.buckets.root_only.contains(&0));
        assert!(
            idx.buckets
                .by_class
                .get("top")
                .is_some_and(|v| v.contains(&1))
        );
        assert!(idx.buckets.root_only.contains(&2));
        assert!(
            idx.buckets
                .by_class
                .get("a")
                .is_some_and(|v| v.contains(&2))
        );
        assert!(idx.buckets.root_only.contains(&3));
        assert!(idx.buckets.root_only.contains(&4));

        let sets = tree.rule_match_sets(&sels);
        for ri in [0usize, 1, 3, 4] {
            assert_eq!(
                sets.hits
                    .get(&ri)
                    .map(|v| v.iter().map(|&(i, _)| i).collect::<Vec<_>>()),
                Some(vec![html.index()]),
                "rule {ri} should match only root"
            );
        }
        for ri in [2usize, 5] {
            let mut hits: Vec<usize> = sets
                .hits
                .get(&ri)
                .map(|v| v.iter().map(|&(i, _)| i).collect())
                .unwrap_or_default();
            hits.sort_unstable();
            let mut want = vec![html.index(), div.index()];
            want.sort_unstable();
            assert_eq!(hits, want, "rule {ri} should match both root and .a");
        }
    }

    #[test]
    fn subject_focus_unkeyed_gated_tracks_focus_transitions() {
        let tree = parse_html(
            r#"<html><body><div class="panel"><input id="i1"><input id="i2"></div><input id="out"></body></html>"#,
        );
        let i1 = tree.get_element_by_id("i1").unwrap();
        let i2 = tree.get_element_by_id("i2").unwrap();
        let out = tree.get_element_by_id("out").unwrap();
        let sels = [
            ".panel :focus",
            ".panel :focus-visible",
            ".panel :focus-within",
        ];

        let idx = tree.compile_rule_index(&sels);
        assert_eq!(idx.buckets.unkeyed_gated.len(), 3);
        assert!(idx.buckets.unkeyed_gated[0].subj_focus_only);
        assert!(idx.buckets.unkeyed_gated[1].subj_focus_only);
        assert!(!idx.buckets.unkeyed_gated[2].subj_focus_only);

        let m0 = tree.rule_match_sets(&sels);
        assert!(!m0.hits.contains_key(&0));
        assert!(!m0.hits.contains_key(&1));

        tree.set_focused_node(Some(i1));
        let m1 = tree.rule_match_sets(&sels);
        assert_eq!(
            m1.hits
                .get(&0)
                .map(|v| v.iter().map(|&(i, _)| i).collect::<Vec<_>>()),
            Some(vec![i1.index()])
        );

        tree.set_focused_node(Some(i2));
        let m2 = tree.rule_match_sets(&sels);
        assert_eq!(
            m2.hits
                .get(&0)
                .map(|v| v.iter().map(|&(i, _)| i).collect::<Vec<_>>()),
            Some(vec![i2.index()])
        );

        tree.set_focused_node(Some(out));
        let m3 = tree.rule_match_sets(&sels);
        assert!(!m3.hits.contains_key(&0));

        tree.set_focused_node(None);
        let m4 = tree.rule_match_sets(&sels);
        assert!(!m4.hits.contains_key(&0));
    }

    #[test]
    fn fast_chain_rule_matches_descendant_and_child_combinators_with_bloom() {
        let tree = parse_html(
            r#"<html dir="ltr"><body>
                <section class="wrap"><div class="mid"><span id="hit1" class="leaf">a</span></div></section>
                <section class="wrap"><p><span id="miss1" class="leaf">b</span></p></section>
                <div class="other"><div class="mid"><span id="miss2" class="leaf">c</span></div></div>
            </body></html>"#,
        );
        let hit1 = tree.get_element_by_id("hit1").unwrap();
        let sels = [
            "[dir=ltr] .wrap > .mid .leaf",
            ".wrap > .mid > .leaf",
            "[dir=rtl] .wrap .leaf",
        ];
        let full = tree.rule_match_sets(&sels);
        assert_eq!(
            full.hits
                .get(&0)
                .map(|v| v.iter().map(|&(i, _)| i).collect::<Vec<_>>()),
            Some(vec![hit1.index()])
        );
        assert_eq!(
            full.hits
                .get(&1)
                .map(|v| v.iter().map(|&(i, _)| i).collect::<Vec<_>>()),
            Some(vec![hit1.index()])
        );
        assert!(!full.hits.contains_key(&2));
    }

    #[test]
    fn rule_buckets_len_and_first_byte_masks_and_small_tables_parity() {
        let long_cls = "c".repeat(72);
        let html = format!(
            r#"<html><body>
                <div id="Élite" class="Alpha {long_cls} café"></div>
                <span id="HeroBox" class="beta gamma delta epsilon zeta"></span>
            </body></html>"#
        );
        // Quirks mode (no doctype): ASCII uppercase classes/ids must still match lowercase rules;
        // non-ASCII first bytes (bit 127) must match exact case.
        let tree = parse_html(&html);
        // Small bucket path (1..=4 classes & tags).
        let small_sels = [
            ".alpha",
            &format!(".{long_cls}"),
            ".café",
            "#Élite",
            "#herobox",
            "div",
            "span",
        ];
        let sm = tree.rule_match_sets(&small_sels);
        let div = tree.query_selector("div").unwrap().unwrap();
        let span = tree.query_selector("span").unwrap().unwrap();
        assert_eq!(sm.hits.get(&0).map(|v| v[0].0), Some(div.index()));
        assert_eq!(sm.hits.get(&1).map(|v| v[0].0), Some(div.index()));
        assert_eq!(sm.hits.get(&2).map(|v| v[0].0), Some(div.index()));
        assert_eq!(sm.hits.get(&3).map(|v| v[0].0), Some(div.index()));
        assert_eq!(sm.hits.get(&4).map(|v| v[0].0), Some(span.index()));
        assert_eq!(sm.hits.get(&5).map(|v| v[0].0), Some(div.index()));
        assert_eq!(sm.hits.get(&6).map(|v| v[0].0), Some(span.index()));

        // Large bucket path (>4 classes -> FxHashMap + len/first-byte masks).
        let large_sels = [
            ".alpha",
            ".beta",
            ".gamma",
            ".delta",
            ".epsilon",
            ".zeta",
            ".café",
            &format!(".{long_cls}"),
        ];
        let lg = tree.rule_match_sets(&large_sels);
        assert_eq!(lg.hits.get(&0).map(|v| v[0].0), Some(div.index()));
        assert_eq!(lg.hits.get(&1).map(|v| v[0].0), Some(span.index()));
        assert_eq!(lg.hits.get(&5).map(|v| v[0].0), Some(span.index()));
        assert_eq!(lg.hits.get(&6).map(|v| v[0].0), Some(div.index()));
        assert_eq!(lg.hits.get(&7).map(|v| v[0].0), Some(div.index()));
    }
}
