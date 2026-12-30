//! Per-element cascade memo (#66 follow-up). x.com's compose page re-ran
//! the whole cascade 79 times in 45s (81ms each, ~2300 elements) while each
//! DOM epoch touched a handful of nodes. The memo hands an element its
//! previous `cascade_element` output when every input that function reads
//! is unchanged:
//!
//! - per run (any change clears every entry): the rule table itself, each
//!   rule's layer rank (per-thread parse state), the `@property` registry,
//!   the viewport — except that a changed rule table (insertRule) remaps
//!   entries onto equal rules at their new indexes instead of clearing;
//! - per element: tag, the full attribute list (inline style, lang, dir,
//!   href, the td/th presentational hints all live there), the matched
//!   rule indices + specificity after @container gating, the root font
//!   size, and the parent's face *version*.
//!
//! A face is the style an element hands its children (cascade output after
//! the animation sample). Its version stays put while the face compares
//! equal to the previous run's and takes a fresh, never-reused number
//! otherwise — so a child hits only when its parent handed down exactly
//! the value it saw last time, whatever happened in between (removal,
//! reinsertion, slot reuse). `dir=auto` reads the subtree's text and
//! slot-assigned children inherit from a post-processed style; both always
//! recompute. Pseudo-elements, counters, animation sampling, zoom scaling
//! and transitions run every pass on top of the (memoized) cascade output.

use std::sync::Arc;

use diting_css::{ComputedStyle, ParsedRule};
use diting_dom::tree::{Attribute, DomTree, NodeId};
use rustc_hash::{FxHashMap, FxHasher};

/// Maximum number of iframe subtree roots retained in `StyleMemo`'s LRU caches
/// (prevents single-slot thrashing on multi-iframe pages like `Perf-Dashboard`).
const IFRAME_LRU_CAP: usize = 4;

/// Parent version of a root element (no parent face). Real versions start
/// at 1.
pub(crate) const ROOT_PARENT: u64 = 0;
/// Recorded for elements whose parent face is not memo-tracked: no live
/// version ever equals it.
const UNTRACKED_PARENT: u64 = u64::MAX;

/// Slot-shifted flat CSR (with lazy copy-on-write overrides for mutated slots)
/// or sparse per-node normal rule bucket storage so cold builds allocate 2 flat
/// vectors instead of O(nodes) heap `Vec`s while incremental patches mutate
/// only touched slots in O(dirty).
pub(crate) enum NodeRuleStore {
    Empty,
    ShiftedCsr {
        base: usize,
        offsets: Vec<u32>,
        entries: Vec<(usize, u32)>,
        overrides: FxHashMap<u32, Vec<(usize, u32)>>,
    },
    Sparse(FxHashMap<u32, Vec<(usize, u32)>>),
}

impl NodeRuleStore {
    fn from_sets(
        rules_len: usize,
        sets: &diting_dom::selector::RuleMatchSets,
        rule_to_compact: Option<&[u32]>,
    ) -> Self {
        let mut min_slot = usize::MAX;
        let mut max_slot = 0usize;
        let mut total_normal = 0usize;
        let mult_vec: Vec<u32> = if let Some(r2c) = rule_to_compact {
            let max_ci = r2c
                .iter()
                .copied()
                .filter(|&c| c != u32::MAX)
                .max()
                .map_or(0, |m| m as usize + 1);
            let mut m = vec![0u32; max_ci];
            for &ci in r2c {
                if ci != u32::MAX {
                    m[ci as usize] += 1;
                }
            }
            m
        } else {
            Vec::new()
        };
        for (&ci, hits) in &sets.hits {
            let mult = if rule_to_compact.is_some() {
                mult_vec.get(ci).copied().unwrap_or(0) as usize
            } else {
                1
            };
            if mult == 0 || hits.is_empty() {
                continue;
            }
            total_normal += hits.len() * mult;
            for &(slot, _) in hits {
                min_slot = min_slot.min(slot);
                max_slot = max_slot.max(slot);
            }
        }
        if total_normal == 0 {
            return Self::Empty;
        }
        let lookup_key = |ri: usize| -> Option<usize> {
            match rule_to_compact {
                Some(r2c) => (r2c[ri] != u32::MAX).then_some(r2c[ri] as usize),
                None => Some(ri),
            }
        };
        let span = max_slot - min_slot + 1;
        if span <= total_normal.saturating_mul(8).max(1024) {
            let mut offsets = vec![0u32; span + 1];
            for (&ci, hits) in &sets.hits {
                let c = if rule_to_compact.is_some() {
                    mult_vec.get(ci).copied().unwrap_or(0)
                } else {
                    1
                };
                if c == 0 {
                    continue;
                }
                for &(slot, _) in hits {
                    offsets[slot - min_slot + 1] += c;
                }
            }
            for i in 0..span {
                offsets[i + 1] += offsets[i];
            }
            let mut cursor = offsets[..span].to_vec();
            let mut entries = vec![(0usize, 0u32); total_normal];
            for ri in 0..rules_len {
                if let Some(key) = lookup_key(ri)
                    && let Some(hits) = sets.hits.get(&key)
                {
                    for &(slot, spec) in hits {
                        let rel = slot - min_slot;
                        let at = cursor[rel] as usize;
                        entries[at] = (ri, spec);
                        cursor[rel] = (at + 1) as u32;
                    }
                }
            }
            Self::ShiftedCsr {
                base: min_slot,
                offsets,
                entries,
                overrides: FxHashMap::default(),
            }
        } else {
            let mut map: FxHashMap<u32, Vec<(usize, u32)>> =
                FxHashMap::with_capacity_and_hasher(total_normal.min(4096), Default::default());
            for ri in 0..rules_len {
                if let Some(key) = lookup_key(ri)
                    && let Some(hits) = sets.hits.get(&key)
                {
                    for &(slot, spec) in hits {
                        map.entry(slot as u32).or_default().push((ri, spec));
                    }
                }
            }
            Self::Sparse(map)
        }
    }

    #[inline]
    fn get(&self, slot: usize) -> &[(usize, u32)] {
        match self {
            Self::Empty => &[],
            Self::ShiftedCsr {
                base,
                offsets,
                entries,
                overrides,
            } => {
                if !overrides.is_empty()
                    && let Some(v) = overrides.get(&(slot as u32))
                {
                    return v.as_slice();
                }
                if slot < *base {
                    return &[];
                }
                let rel = slot - *base;
                if rel + 1 >= offsets.len() {
                    return &[];
                }
                &entries[offsets[rel] as usize..offsets[rel + 1] as usize]
            }
            Self::Sparse(map) => map.get(&(slot as u32)).map_or(&[], Vec::as_slice),
        }
    }

    #[inline]
    fn get_mut(&mut self, slot: usize) -> Option<&mut Vec<(usize, u32)>> {
        match self {
            Self::Empty => None,
            Self::ShiftedCsr {
                base,
                offsets,
                entries,
                overrides,
            } => {
                let k = slot as u32;
                if overrides.contains_key(&k) {
                    return overrides.get_mut(&k);
                }
                if slot < *base {
                    return None;
                }
                let rel = slot - *base;
                if rel + 1 >= offsets.len() {
                    return None;
                }
                let s = offsets[rel] as usize;
                let e = offsets[rel + 1] as usize;
                if s == e {
                    return None;
                }
                Some(overrides.entry(k).or_insert_with(|| entries[s..e].to_vec()))
            }
            Self::Sparse(map) => map.get_mut(&(slot as u32)),
        }
    }

    #[inline]
    fn clear_slot(&mut self, slot: usize) {
        match self {
            Self::Empty => {}
            Self::ShiftedCsr {
                base,
                offsets,
                overrides,
                ..
            } => {
                let k = slot as u32;
                if let Some(v) = overrides.get_mut(&k) {
                    v.clear();
                } else if slot >= *base {
                    let rel = slot - *base;
                    if rel + 1 < offsets.len() && offsets[rel] != offsets[rel + 1] {
                        overrides.insert(k, Vec::new());
                    }
                }
            }
            Self::Sparse(map) => {
                map.remove(&(slot as u32));
            }
        }
    }

    fn entry_mut(&mut self, slot: usize) -> &mut Vec<(usize, u32)> {
        if matches!(self, Self::Empty) {
            *self = Self::Sparse(FxHashMap::default());
        }
        match self {
            Self::ShiftedCsr {
                base,
                offsets,
                entries,
                overrides,
            } => overrides.entry(slot as u32).or_insert_with(|| {
                if slot >= *base {
                    let rel = slot - *base;
                    if rel + 1 < offsets.len() {
                        return entries[offsets[rel] as usize..offsets[rel + 1] as usize].to_vec();
                    }
                }
                Vec::new()
            }),
            Self::Sparse(map) => map.entry(slot as u32).or_default(),
            Self::Empty => unreachable!(),
        }
    }

    pub(crate) fn total_entries(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::ShiftedCsr {
                base,
                offsets,
                entries,
                overrides,
            } => {
                let mut total = entries.len();
                for (&k, v) in overrides {
                    let slot = k as usize;
                    let orig = if slot >= *base && slot - *base + 1 < offsets.len() {
                        let rel = slot - *base;
                        (offsets[rel + 1] - offsets[rel]) as usize
                    } else {
                        0
                    };
                    total = total + v.len() - orig;
                }
                total
            }
            Self::Sparse(map) => map.values().map(Vec::len).sum(),
        }
    }
}

/// Persistent per-node rule buckets cached on [`StyleMemo`] so incremental
/// cascades patch only the mutated node slots instead of iterating all
/// matched rules and rebuilding CSR buckets from scratch on every flush.
pub(crate) struct CachedNodeBuckets {
    pub(crate) css_key: u64,
    pub(crate) rules_len: usize,
    pub(crate) match_rev: u64,
    pub(crate) node_rules: NodeRuleStore,
    pub(crate) node_pseudo: [FxHashMap<u32, Vec<(usize, u32)>>; 2],
    pseudo_bloom: [[u64; 32]; 2],
    pub(crate) pseudo_content_rule: Vec<bool>,
    pub(crate) has_pseudo: bool,
    pub(crate) matched_rule_sets_len: usize,
    touched_normal: Vec<usize>,
    touched_pseudo: [Vec<u32>; 2],
}

fn rule_declares_content_or_counter_memo(rule: &ParsedRule) -> bool {
    rule.parsed_decls().iter().any(|d| {
        !d.is_custom
            && matches!(
                d.name.as_str(),
                "content" | "counter-reset" | "counter-increment"
            )
    })
}

impl CachedNodeBuckets {
    pub(crate) fn build_from_sets(
        css_key: u64,
        rules: &[ParsedRule],
        match_rev: u64,
        sets: &diting_dom::selector::RuleMatchSets,
    ) -> Self {
        Self::build_from_sets_mapped(css_key, rules, match_rev, sets, None)
    }

    pub(crate) fn build_from_sets_mapped(
        css_key: u64,
        rules: &[ParsedRule],
        match_rev: u64,
        sets: &diting_dom::selector::RuleMatchSets,
        rule_to_compact: Option<&[u32]>,
    ) -> Self {
        let node_rules = NodeRuleStore::from_sets(rules.len(), sets, rule_to_compact);
        let mut node_pseudo: [FxHashMap<u32, Vec<(usize, u32)>>; 2] =
            [FxHashMap::default(), FxHashMap::default()];
        let mut pseudo_bloom = [[0u64; 32]; 2];
        let mut pseudo_content_rule = Vec::new();
        let mut has_any_pseudo_hit = false;

        // Iterate rules in strictly ascending index order so each slot's vec
        // is already in exact cascade order with zero per-slot sorting.
        for ri in 0..rules.len() {
            let key = match rule_to_compact {
                Some(r2c) => {
                    let ci = r2c[ri];
                    if ci == u32::MAX {
                        continue;
                    }
                    ci as usize
                }
                None => ri,
            };
            if let Some(slots) = sets.pseudo_hits.get(&key) {
                for (kind, hits) in slots.iter().enumerate() {
                    if !hits.is_empty() {
                        has_any_pseudo_hit = true;
                        for &(slot, spec) in hits {
                            pseudo_bloom[kind][(slot >> 6) & 31] |= 1u64 << (slot & 63);
                            node_pseudo[kind]
                                .entry(slot as u32)
                                .or_default()
                                .push((ri, spec));
                        }
                    }
                }
            }
        }
        let mut has_pseudo = false;
        if has_any_pseudo_hit {
            let mut checked = vec![0u8; rules.len()];
            let mut any_content = false;
            // Retain all matched pseudo-element rules (even those without
            // `content`) so dynamic pseudo activation (e.g. `.box::before {
            // color: red }` cold + `.box.active::before { content: "hi" }`
            // incrementally patched later) keeps earlier non-content rules.
            // Cascade time gates pseudo-element generation on `pseudo_content_rule`.
            for map in &node_pseudo {
                for vec in map.values() {
                    for &(ri, _) in vec.iter() {
                        let h = match checked[ri] {
                            0 => {
                                let v = rule_declares_content_or_counter_memo(&rules[ri]);
                                checked[ri] = if v { 2 } else { 1 };
                                v
                            }
                            s => s == 2,
                        };
                        if h {
                            any_content = true;
                        }
                    }
                }
            }
            if any_content {
                has_pseudo = true;
                pseudo_content_rule = checked.into_iter().map(|s| s == 2).collect();
            }
        }
        Self {
            css_key,
            rules_len: rules.len(),
            match_rev,
            node_rules,
            node_pseudo,
            pseudo_bloom,
            pseudo_content_rule,
            has_pseudo,
            matched_rule_sets_len: sets.hits.len(),
            touched_normal: Vec::new(),
            touched_pseudo: [Vec::new(), Vec::new()],
        }
    }

    pub(crate) fn apply_patch_op_mapped(
        &mut self,
        opcode: u8,
        arg1: &[usize],
        arg2: &[usize],
        triples: &[(usize, usize, u32)],
        rules: &[ParsedRule],
        compact: &crate::style_tree_full::CompactRuleMap,
    ) {
        if compact.is_identity || opcode == 0 {
            self.apply_patch_op(opcode, arg1, arg2, triples, rules);
            return;
        }
        match opcode {
            1 => {
                let mut expanded = Vec::with_capacity(arg1.len());
                for &ci in arg1 {
                    expanded.extend_from_slice(compact.group_for(ci));
                }
                expanded.sort_unstable();
                self.apply_patch_op(1, &expanded, arg2, &[], rules);
            }
            2..=4 => {
                let mut expanded = Vec::with_capacity(triples.len());
                for &(slot, ci, spec) in triples {
                    for &ri in compact.group_for(ci) {
                        expanded.push((slot, ri, spec));
                    }
                }
                self.apply_patch_op(opcode, &[], &[], &expanded, rules);
            }
            _ => {}
        }
    }

    pub(crate) fn apply_patch_op(
        &mut self,
        opcode: u8,
        arg1: &[usize],
        arg2: &[usize],
        triples: &[(usize, usize, u32)],
        rules: &[ParsedRule],
    ) {
        match opcode {
            // 0: PurgeAll(slots)
            0 => {
                for &slot in arg1 {
                    self.node_rules.clear_slot(slot);
                    let k = slot as u32;
                    self.node_pseudo[0].remove(&k);
                    self.node_pseudo[1].remove(&k);
                }
            }
            // 1: PurgeRules(sorted_rules, slots)
            1 => {
                for &slot in arg2 {
                    if let Some(v) = self.node_rules.get_mut(slot) {
                        v.retain(|&(ri, _)| arg1.binary_search(&ri).is_err());
                    }
                    let k = slot as u32;
                    for map in &mut self.node_pseudo {
                        if let Some(v) = map.get_mut(&k) {
                            v.retain(|&(ri, _)| arg1.binary_search(&ri).is_err());
                            if v.is_empty() {
                                map.remove(&k);
                            }
                        }
                    }
                }
            }
            // 2: AddNormal((slot, ri, spec))
            2 => {
                for &(slot, ri, spec) in triples {
                    let v = self.node_rules.entry_mut(slot);
                    if v.last().is_some_and(|&(prev, _)| prev >= ri) {
                        self.touched_normal.push(slot);
                    }
                    v.push((ri, spec));
                }
            }
            // 3 / 4: AddPseudoBefore / AddPseudoAfter
            3 | 4 => {
                let kind = usize::from(opcode == 4);
                for &(slot, ri, spec) in triples {
                    if self.pseudo_content_rule.is_empty() {
                        self.pseudo_content_rule = vec![false; rules.len()];
                    }
                    if ri < rules.len() && !self.pseudo_content_rule[ri] {
                        self.pseudo_content_rule[ri] =
                            rule_declares_content_or_counter_memo(&rules[ri]);
                    }
                    let k = slot as u32;
                    self.pseudo_bloom[kind][(slot >> 6) & 31] |= 1u64 << (slot & 63);
                    let v = self.node_pseudo[kind].entry(k).or_default();
                    if v.last().is_some_and(|&(prev, _)| prev >= ri) {
                        self.touched_pseudo[kind].push(k);
                    }
                    v.push((ri, spec));
                }
            }
            _ => {}
        }
    }

    pub(crate) fn finalize_patched(&mut self, new_rev: u64, matched_rule_sets_len: usize) {
        self.match_rev = new_rev;
        self.matched_rule_sets_len = matched_rule_sets_len;
        if !self.touched_normal.is_empty() {
            self.touched_normal.sort_unstable();
            self.touched_normal.dedup();
            for slot in self.touched_normal.drain(..) {
                if let Some(v) = self.node_rules.get_mut(slot) {
                    v.sort_unstable_by_key(|&(ri, _)| ri);
                    v.dedup_by_key(|(ri, _)| *ri);
                }
            }
        }
        for kind in 0..2 {
            if !self.touched_pseudo[kind].is_empty() {
                self.touched_pseudo[kind].sort_unstable();
                self.touched_pseudo[kind].dedup();
                for k in self.touched_pseudo[kind].drain(..) {
                    if let Some(v) = self.node_pseudo[kind].get_mut(&k) {
                        v.sort_unstable_by_key(|&(ri, _)| ri);
                        v.dedup_by_key(|(ri, _)| *ri);
                    }
                }
            }
        }
        self.has_pseudo = !self.node_pseudo[0].is_empty() || !self.node_pseudo[1].is_empty();
    }

    #[inline]
    pub(crate) fn get_normal(&self, slot: usize) -> &[(usize, u32)] {
        self.node_rules.get(slot)
    }

    #[inline]
    pub(crate) fn total_matched_entries(&self) -> usize {
        self.node_rules.total_entries()
    }

    #[inline]
    pub(crate) fn estimated_node_count(&self) -> usize {
        match &self.node_rules {
            NodeRuleStore::Empty => 64,
            NodeRuleStore::ShiftedCsr { offsets, .. } => {
                offsets.len().saturating_sub(1).clamp(64, 32_768)
            }
            NodeRuleStore::Sparse(map) => map.len().clamp(64, 32_768),
        }
    }

    #[inline]
    pub(crate) fn get_pseudo(&self, kind: usize, slot: usize) -> &[(usize, u32)] {
        if (self.pseudo_bloom[kind][(slot >> 6) & 31] & (1u64 << (slot & 63))) == 0 {
            return &[];
        }
        self.node_pseudo[kind]
            .get(&(slot as u32))
            .map_or(&[], Vec::as_slice)
    }
}

/// SplitMix64 finalizer for order-independent 128-bit layout digests.
#[inline]
pub(crate) fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
pub(crate) fn style_layout_fields_hash(style: &ComputedStyle) -> u64 {
    use std::hash::Hasher;
    let mut h = FxHasher::with_seed(0x6c61_796f_7574_3131usize);
    style.hash_layout_fields(&mut h);
    h.finish()
}

#[inline]
pub(crate) fn layout_identity_contrib(id_raw: u32, fields_hash: u64) -> (u64, u64) {
    let k1 = mix64(fields_hash ^ (u64::from(id_raw).wrapping_mul(0x9e37_79b9_7f4a_7c15)));
    let k2 = mix64(
        fields_hash.rotate_left(29) ^ (u64::from(id_raw).wrapping_mul(0xd6e8_feb8_6659_fd93)),
    );
    (k1, k2)
}

/// Zero-sort O(N) deterministic 128-bit digest of the paint-stripped cascade,
/// matching the incremental accumulator inside [`MemoRun`] bit-for-bit.
pub fn compute_layout_identity<S: crate::solve_fixup::StyleLookup>(
    styles: &S,
) -> (usize, u64, u64) {
    let mut acc1 = 0u64;
    let mut acc2 = 0u64;
    styles.for_each_style(|id, style| {
        let fh = style_layout_fields_hash(style);
        let (k1, k2) = layout_identity_contrib(id.0, fh);
        acc1 = acc1.wrapping_add(k1);
        acc2 ^= k2;
    });
    (styles.style_len(), acc1, acc2)
}

#[derive(Default)]
struct StyleMemoExtra {
    cached_buckets: Option<CachedNodeBuckets>,
    iframe_cached_buckets: Vec<(NodeId, CachedNodeBuckets)>,
    last_layout_identity: Option<(usize, u64, u64)>,
    last_iframe_layout_identity: Vec<(NodeId, (usize, u64, u64))>,
    last_has_animation: Option<bool>,
}

#[derive(Default)]
struct StyleMemo {
    /// Single active memo face for the main document. Rule-table shifts
    /// (`insertRule`, shadow sheet attachment, `@container` extra-rule passes)
    /// remap surviving entries in place via [`FaceMemo::remap`] instead of
    /// holding two full copies alive simultaneously.
    face: Option<FaceMemo>,
    /// 4-slot LRU of memo faces for fabricated iframe subtree roots so
    /// multi-iframe dashboards (`Perf-Dashboard`) never thrash a single slot.
    /// Boxed so documents without iframes pay only 1 pointer in `StyleMemo`.
    #[allow(clippy::box_collection)]
    iframe_face: Option<Box<Vec<(NodeId, FaceMemo)>>>,
    /// Boxed auxiliary cache (persistent rule buckets + O(1) layout digest)
    /// keeping `size_of::<StyleMemo>()` compact.
    extra: Option<Box<StyleMemoExtra>>,
    next_version: u64,
    /// Monotonic generation stamped onto visited entries so removed/detached
    /// DOM nodes are pruned at [`MemoRun::finish`].
    run_gen: u32,
    /// (hits, misses) of the last finished run — test probe.
    last_stats: (usize, usize),
    /// (hits, misses) of pseudo-element lookups on the last finished run.
    last_pseudo_stats: (usize, usize),
}

struct FaceMemo {
    /// Last `css_key` that populated or validated `rule_hashes` (when
    /// supplied by the caller). Matching a non-None key plus `rules.len()`
    /// and baked layer ranks skips re-hashing all `ParsedRule` strings.
    css_key: Option<u64>,
    /// 128-bit per-rule fingerprints `(h1, h2)` — tracks rule-table identity
    /// and `insertRule` index remapping at 16 bytes/rule without cloning every
    /// `ParsedRule`'s selector and declaration strings.
    rule_hashes: Vec<(u64, u64)>,
    layer_ranks: Vec<u32>,
    registry: diting_css::props::RegistrySnapshot,
    viewport: (u32, u32),
    /// Sparse element-only map keyed by `NodeId::index() as u32` — skips
    /// text/comment/document slots and avoids dense power-of-2 Vec doubling.
    entries: FxHashMap<u32, Entry>,
}

pub(crate) fn layer_ranks_match(stored: &[u32], rules: &[ParsedRule]) -> bool {
    stored.len() == rules.len()
        && stored.iter().zip(rules).all(|(&rank, r)| {
            let baked = if r.layer == 0 { u32::MAX } else { r.layer - 1 };
            rank == baked
        })
}

/// Deterministic 128-bit fingerprint of an element's attribute list using two
/// independent word-at-a-time `FxHasher` streams over length-delimited
/// `(ns, prefix, local, value)` tuples in slice order.
fn attrs_fingerprint(attrs: &[Attribute]) -> (u64, u64) {
    if attrs.is_empty() {
        return (0, 0);
    }
    use std::hash::Hasher;

    let mut h1 = FxHasher::with_seed(0x6174_7472_5f6c_6131usize);
    let mut h2 = FxHasher::with_seed(0x9e37_79b9_7f4a_7c15usize);
    h1.write_usize(attrs.len());
    h2.write_usize(attrs.len() ^ 0x517c_c1b7_2722_0a95usize);

    for attr in attrs {
        let ns = attr.name.ns.as_str().as_bytes();
        let prefix = attr.name.prefix.as_deref().unwrap_or("").as_bytes();
        let local = attr.name.local.as_str().as_bytes();
        let value = attr.value.as_bytes();
        for b in [ns, prefix, local, value] {
            h1.write_usize(b.len());
            h1.write(b);
            h2.write(b);
            h2.write_usize(b.len().wrapping_mul(0x9e37_79b9usize));
        }
    }
    (h1.finish(), h2.finish())
}

fn pack_matched(matched: &[(usize, u32)]) -> Box<[(u32, u32)]> {
    matched
        .iter()
        .map(|&(ri, spec)| (u32::try_from(ri).unwrap_or(u32::MAX), spec))
        .collect()
}

fn matched_eq(stored: &[(u32, u32)], live: &[(usize, u32)]) -> bool {
    stored.len() == live.len()
        && stored
            .iter()
            .zip(live)
            .all(|(&(si, ss), &(li, ls))| si != u32::MAX && si as usize == li && ss == ls)
}

/// Deterministic 128-bit fingerprint of a `ParsedRule` (dual-seed `FxHasher`
/// over length-delimited `(layer, selector, declarations)`).
pub(crate) fn rule_fingerprint(r: &ParsedRule) -> (u64, u64) {
    use std::hash::Hasher;
    let mut h1 = FxHasher::with_seed(0x7275_6c65_5f66_7031usize);
    let mut h2 = FxHasher::with_seed(0xd6e8_feb8_6659_fd93usize);
    h1.write_u32(r.layer);
    h1.write_usize(r.selector.len());
    h1.write(r.selector.as_bytes());
    h1.write_usize(r.declarations.len());
    h1.write(r.declarations.as_bytes());

    h2.write(r.selector.as_bytes());
    h2.write_u32(r.layer ^ 0xa5a5_5a5a);
    h2.write(r.declarations.as_bytes());
    h2.write_usize(r.selector.len() ^ r.declarations.len().rotate_left(17));

    (h1.finish(), h2.finish())
}

impl FaceMemo {
    /// Carry the entries across a changed rule table (insertRule): each old
    /// rule index moves to a new index holding an equal rule (selector,
    /// declarations, layer id) at an equal layer rank. cascade_element sees
    /// only that content, in matched-list order, so an entry whose remapped
    /// list equals the new matched list cascades identically. An old rule
    /// with no such twin poisons the lists that name it (`usize::MAX` never
    /// equals a live index): those entries miss, but keep their face for
    /// the version comparison.
    fn remap(mut self, rule_hashes: Vec<(u64, u64)>, layer_ranks: Vec<u32>) -> FaceMemo {
        let mut new_pos: FxHashMap<(u64, u64), usize> =
            FxHashMap::with_capacity_and_hasher(rule_hashes.len(), Default::default());
        for (j, &fp) in rule_hashes.iter().enumerate() {
            new_pos.entry(fp).or_insert(j);
        }
        let map: Vec<u32> = self
            .rule_hashes
            .iter()
            .zip(&self.layer_ranks)
            .map(|(fp, rank)| match new_pos.get(fp) {
                Some(&j) if layer_ranks[j] == *rank => u32::try_from(j).unwrap_or(u32::MAX),
                _ => u32::MAX,
            })
            .collect();
        for e in self.entries.values_mut() {
            for m in e.matched.iter_mut() {
                m.0 = map.get(m.0 as usize).copied().unwrap_or(u32::MAX);
            }
            if let Some(pseudos) = e.pseudos.as_deref_mut() {
                for slot in pseudos.iter_mut() {
                    if let Some(p) = slot.as_mut() {
                        let mut poisoned = false;
                        for m in p.matched.iter_mut() {
                            let mapped = map.get(m.0 as usize).copied().unwrap_or(u32::MAX);
                            m.0 = mapped;
                            if mapped == u32::MAX {
                                poisoned = true;
                            }
                        }
                        if poisoned {
                            *slot = None;
                        }
                    }
                }
                if pseudos[0].is_none() && pseudos[1].is_none() {
                    e.pseudos = None;
                }
            }
        }
        self.rule_hashes = rule_hashes;
        self.layer_ranks = layer_ranks;
        self
    }
}

enum PseudoValue {
    /// Resolved `content: none` / `normal`: no generated box (zero `ComputedStyle`
    /// storage).
    NoContent,
    /// Shared box-generating pseudo style (`Arc` eliminates 1.7 KB memcpy on
    /// memo hits while staying 8 B inline).
    Style(Arc<ComputedStyle>),
}

/// Outcome of a pseudo-element memo lookup.
pub(crate) enum PseudoLookup {
    /// Memo hit with a shared box-generating pseudo style (zero memcpy).
    Style(Arc<ComputedStyle>),
    /// Memo hit confirming `content: none` / `normal` (no generated box).
    NoContent,
}

struct PseudoEntry {
    matched: Box<[(u32, u32)]>,
    host_version: u64,
    value: PseudoValue,
}

struct Entry {
    tag: Box<str>,
    nid_raw: u32,
    attr_rev: u32,
    attrs_hash: (u64, u64),
    matched: Box<[(u32, u32)]>,
    parent_version: u64,
    root_fs: u32,
    focus_visible: bool,
    last_seen: u32,
    cacheable: bool,
    raw: Arc<ComputedStyle>,
    /// Cached `style_layout_fields_hash(&raw)` when `zoom_accum == 1.0`,
    /// `pseudos.is_none()`, and `animation.is_none()`, avoiding re-hashing
    /// unchanged `ComputedStyle`s on memo hits.
    raw_layout_hash: Option<u64>,
    /// The face when the animation sample changed it; `None` = same as raw.
    face: Option<Arc<ComputedStyle>>,
    version: u64,
    /// Cacheable generated-content faces (`::before` slot 0, `::after` slot
    /// 1). Only counter/quote-free pseudos are stored; anything that can
    /// mutate or read the walk's counter/quote state recomputes every pass.
    pseudos: Option<Box<[Option<PseudoEntry>; 2]>>,
}

impl Entry {
    fn face(&self) -> &ComputedStyle {
        self.face.as_deref().unwrap_or(&self.raw)
    }
}

/// One cascade run's view of the memo; [`MemoRun::finish`] stores it back.
pub(crate) struct MemoRun {
    within_root: Option<NodeId>,
    face: FaceMemo,
    next_version: u64,
    run_gen: u32,
    pub(crate) hits: usize,
    pub(crate) misses: usize,
    pub(crate) pseudo_hits: usize,
    pub(crate) pseudo_misses: usize,
    pub(crate) layout_count: usize,
    pub(crate) layout_acc1: u64,
    pub(crate) layout_acc2: u64,
    pub(crate) has_animation: bool,
}

/// Element-level inputs gathered by the visit before it cascades.
pub(crate) struct ElemKey<'a> {
    pub(crate) nid: NodeId,
    pub(crate) tag: &'a str,
    pub(crate) matched: &'a [(usize, u32)],
    /// `None` when the parent face is not memo-tracked (slot inheritance).
    pub(crate) parent_version: Option<u64>,
    pub(crate) root_fs: f32,
    pub(crate) focus_visible: bool,
}

impl MemoRun {
    pub(crate) fn begin(
        tree: &DomTree,
        rules: &[ParsedRule],
        viewport: (f32, f32),
        css_key: Option<u64>,
        within_root: Option<NodeId>,
    ) -> MemoRun {
        let mut memo = tree
            .take_style_memo()
            .and_then(|b| b.downcast::<StyleMemo>().ok())
            .map(|b| *b)
            .unwrap_or_default();
        let registry = diting_css::props::registry_snapshot();
        let viewport = (viewport.0.to_bits(), viewport.1.to_bits());
        let mut run_gen = memo.run_gen.wrapping_add(1);
        if run_gen == 0 {
            run_gen = 1;
        }
        let prev_face = match within_root {
            None => memo.face.take(),
            Some(root) => memo.iframe_face.as_deref_mut().and_then(|lru| {
                lru.iter()
                    .position(|(r, _)| *r == root)
                    .map(|pos| lru.remove(pos).1)
            }),
        };
        let face = match prev_face {
            Some(mut f) if f.viewport == viewport && f.registry == registry => {
                let fast_same =
                    css_key.is_some() && f.css_key == css_key && f.rule_hashes.len() == rules.len();
                let same_rules = fast_same
                    || (layer_ranks_match(&f.layer_ranks, rules)
                        && f.rule_hashes.len() == rules.len()
                        && f.rule_hashes
                            .iter()
                            .zip(rules)
                            .all(|(&fp, r)| fp == rule_fingerprint(r)));
                if same_rules {
                    f.css_key = css_key;
                    f
                } else {
                    let rule_hashes = rules.iter().map(rule_fingerprint).collect();
                    let layer_ranks = diting_css::rule_layer_ranks(rules);
                    let mut remapped = f.remap(rule_hashes, layer_ranks);
                    remapped.css_key = css_key;
                    remapped
                }
            }
            _ => FaceMemo {
                css_key,
                rule_hashes: rules.iter().map(rule_fingerprint).collect(),
                layer_ranks: diting_css::rule_layer_ranks(rules),
                registry,
                viewport,
                entries: FxHashMap::with_capacity_and_hasher(64, Default::default()),
            },
        };
        let run = MemoRun {
            within_root,
            face,
            next_version: memo.next_version.max(1),
            run_gen,
            hits: 0,
            misses: 0,
            pseudo_hits: 0,
            pseudo_misses: 0,
            layout_count: 0,
            layout_acc1: 0,
            layout_acc2: 0,
            has_animation: false,
        };
        memo.run_gen = run_gen;
        tree.set_style_memo(Box::new(memo));
        run
    }

    pub(crate) fn finish(mut self, tree: &DomTree, record_layout_summary: bool) {
        let run_gen = self.run_gen;
        self.face.entries.retain(|_, e| e.last_seen == run_gen);
        // Only shrink after major DOM contractions so steady-state updates do
        // not reallocate a multi-MB HashMap on every style run.
        if self.face.entries.capacity()
            > self
                .face
                .entries
                .len()
                .saturating_mul(4)
                .saturating_add(256)
        {
            self.face.entries.shrink_to_fit();
        }
        let mut memo = tree
            .take_style_memo()
            .and_then(|b| b.downcast::<StyleMemo>().ok())
            .map(|b| *b)
            .unwrap_or_default();
        match self.within_root {
            None => {
                memo.face = Some(self.face);
                if record_layout_summary {
                    let ex = memo.extra.get_or_insert_with(Default::default);
                    ex.last_layout_identity =
                        Some((self.layout_count, self.layout_acc1, self.layout_acc2));
                    ex.last_has_animation = Some(self.has_animation);
                } else if let Some(ex) = memo.extra.as_deref_mut() {
                    ex.last_layout_identity = None;
                    ex.last_has_animation = None;
                }
            }
            Some(root) => {
                let lru = memo.iframe_face.get_or_insert_with(|| Box::new(Vec::new()));
                lru.retain(|(r, _)| *r != root);
                if lru.len() >= IFRAME_LRU_CAP {
                    lru.remove(0);
                }
                lru.push((root, self.face));
                if record_layout_summary {
                    let ex = memo.extra.get_or_insert_with(Default::default);
                    ex.last_iframe_layout_identity.retain(|(r, _)| *r != root);
                    if ex.last_iframe_layout_identity.len() >= IFRAME_LRU_CAP {
                        ex.last_iframe_layout_identity.remove(0);
                    }
                    ex.last_iframe_layout_identity.push((
                        root,
                        (self.layout_count, self.layout_acc1, self.layout_acc2),
                    ));
                } else if let Some(ex) = memo.extra.as_deref_mut() {
                    ex.last_iframe_layout_identity.retain(|(r, _)| *r != root);
                }
            }
        }
        memo.next_version = self.next_version;
        memo.run_gen = run_gen;
        memo.last_stats = (self.hits, self.misses);
        memo.last_pseudo_stats = (self.pseudo_hits, self.pseudo_misses);
        tree.set_style_memo(Box::new(memo));
    }

    #[inline]
    pub(crate) fn entry_count(&self) -> usize {
        self.face.entries.len()
    }

    /// Fused memo lookup + hit-touch fast path for non-animated elements when
    /// `anim_custom` is absent: performs a single `entries.get_mut(&idx)`
    /// lookup instead of separate `lookup_with_view` + `record_with_view`
    /// lookups. Returns `Some((raw, version, cached_raw_layout_hash))` on a
    /// non-animated hit; returns `None` on miss OR when animation sampling is
    /// required (in which case the caller falls back to the general path).
    pub(crate) fn lookup_and_touch_fast(
        &mut self,
        view: &diting_dom::DomReadView<'_>,
        k: &ElemKey,
        has_pseudo_in_sheet: bool,
    ) -> Option<(Arc<ComputedStyle>, u64, Option<u64>)> {
        let pv = k.parent_version?;
        let e = self.face.entries.get_mut(&(k.nid.index() as u32))?;
        if !(e.cacheable
            && e.parent_version == pv
            && e.root_fs == k.root_fs.to_bits()
            && e.focus_visible == k.focus_visible
            && e.raw.animation.is_none()
            && e.face.is_none()
            && &*e.tag == k.tag
            && matched_eq(&e.matched, k.matched))
        {
            return None;
        }
        let live_attr_rev = view.attr_rev(k.nid);
        let attrs_same = (e.nid_raw == k.nid.raw() && e.attr_rev == live_attr_rev)
            || view
                .get(k.nid)
                .and_then(|n| n.attrs())
                .is_some_and(|a| attrs_fingerprint(a) == e.attrs_hash);
        if !attrs_same {
            return None;
        }
        self.hits += 1;
        e.nid_raw = k.nid.raw();
        e.attr_rev = live_attr_rev;
        e.last_seen = self.run_gen;
        if !has_pseudo_in_sheet && e.pseudos.is_some() {
            e.pseudos = None;
            e.raw_layout_hash = None;
        }
        Some((Arc::clone(&e.raw), e.version, e.raw_layout_hash))
    }

    /// Confirm that `nid` has no generated box for pseudo slot `kind` on this
    /// run. Returns `true` if the stored pseudo slot already agreed (absent or
    /// `NoContent`), or `false` if a previously cached `Style` had to be
    /// evicted (also clearing `raw_layout_hash`).
    #[inline]
    pub(crate) fn confirm_no_pseudo(&mut self, nid: NodeId, kind: usize) -> bool {
        let Some(entry) = self.face.entries.get_mut(&(nid.index() as u32)) else {
            return true;
        };
        let Some(pair) = entry.pseudos.as_deref_mut() else {
            return true;
        };
        let had_style = matches!(
            pair.get(kind).and_then(Option::as_ref),
            Some(PseudoEntry {
                value: PseudoValue::Style(_),
                ..
            })
        );
        if had_style {
            pair[kind] = None;
            if pair[0].is_none() && pair[1].is_none() {
                entry.pseudos = None;
            }
            entry.raw_layout_hash = None;
            return false;
        }
        true
    }

    /// The previous cascade output when every input matches, using a single
    /// borrowed `DomReadView` and O(1) `(nid_raw, attr_rev)` verification before
    /// falling back to full attribute fingerprinting.
    pub(crate) fn lookup_with_view(
        &self,
        view: &diting_dom::DomReadView<'_>,
        k: &ElemKey,
    ) -> Option<Arc<ComputedStyle>> {
        let pv = k.parent_version?;
        let e = self.face.entries.get(&(k.nid.index() as u32))?;
        if !(e.cacheable
            && e.parent_version == pv
            && e.root_fs == k.root_fs.to_bits()
            && e.focus_visible == k.focus_visible
            && &*e.tag == k.tag
            && matched_eq(&e.matched, k.matched))
        {
            return None;
        }
        let attrs_same = (e.nid_raw == k.nid.raw() && e.attr_rev == view.attr_rev(k.nid))
            || view
                .get(k.nid)
                .and_then(|n| n.attrs())
                .is_some_and(|a| attrs_fingerprint(a) == e.attrs_hash);
        attrs_same.then(|| Arc::clone(&e.raw))
    }

    /// Record this run's result and return `(version, cached_raw_layout_hash)`.
    /// `raw` is `Some` on a miss (the fresh cascade output), `None` on a hit.
    pub(crate) fn record_with_view(
        &mut self,
        view: &diting_dom::DomReadView<'_>,
        k: &ElemKey,
        raw: Option<Arc<ComputedStyle>>,
        face: &Arc<ComputedStyle>,
    ) -> (u64, Option<u64>) {
        let idx = k.nid.index() as u32;
        let live_attr_rev = view.attr_rev(k.nid);
        match raw {
            None => {
                self.hits += 1;
                let e = self
                    .face
                    .entries
                    .get_mut(&idx)
                    .expect("memo hit without an entry");
                e.nid_raw = k.nid.raw();
                e.attr_rev = live_attr_rev;
                let stable = if face.animation.is_none() && e.face.is_none() {
                    true
                } else {
                    face.as_ref() == e.face()
                };
                e.face = if face.animation.is_some()
                    && !Arc::ptr_eq(face, &e.raw)
                    && face.as_ref() != e.raw.as_ref()
                {
                    Some(Arc::clone(face))
                } else {
                    None
                };
                if !stable {
                    let v = self.next_version;
                    self.next_version += 1;
                    e.version = v;
                }
                e.last_seen = self.run_gen;
                (e.version, e.raw_layout_hash)
            }
            Some(raw) => {
                self.misses += 1;
                let (old_version, stable) = match self.face.entries.get(&idx) {
                    Some(e) => (Some(e.version), e.face() == face.as_ref()),
                    None => (None, false),
                };
                let (attrs_hash, cacheable) = view
                    .get(k.nid)
                    .map(|n| {
                        let dir_auto = n
                            .get_attribute("dir")
                            .is_some_and(|d| d.trim().eq_ignore_ascii_case("auto"));
                        // A popover's UA display and a `<dialog>`'s UA `:modal`
                        // rules flip with tree state outside the attribute list.
                        let popover = n.get_attribute("popover").is_some();
                        let is_dialog = k.tag.eq_ignore_ascii_case("dialog");
                        (
                            n.attrs().map(attrs_fingerprint).unwrap_or_default(),
                            !dir_auto && !popover && !is_dialog,
                        )
                    })
                    .unwrap_or_default();
                let face_copy = (face.animation.is_some()
                    && !Arc::ptr_eq(face, &raw)
                    && face.as_ref() != raw.as_ref())
                .then(|| Arc::clone(face));
                let version = match (stable, old_version) {
                    (true, Some(v)) => v,
                    _ => {
                        let v = self.next_version;
                        self.next_version += 1;
                        v
                    }
                };
                self.face.entries.insert(
                    idx,
                    Entry {
                        tag: Box::from(k.tag),
                        nid_raw: k.nid.raw(),
                        attr_rev: live_attr_rev,
                        attrs_hash,
                        matched: pack_matched(k.matched),
                        parent_version: k.parent_version.unwrap_or(UNTRACKED_PARENT),
                        root_fs: k.root_fs.to_bits(),
                        focus_visible: k.focus_visible,
                        last_seen: self.run_gen,
                        cacheable,
                        raw,
                        raw_layout_hash: None,
                        face: face_copy,
                        version,
                        pseudos: None,
                    },
                );
                (version, None)
            }
        }
    }

    /// Accumulate one finalized element style into the run's incremental
    /// 128-bit `LayoutIdentity`, caching `style_layout_fields_hash` on the
    /// `StyleMemo` entry so untouched elements skip re-hashing on subsequent runs.
    #[inline]
    pub(crate) fn record_final_layout_hash(
        &mut self,
        nid: NodeId,
        cs: &ComputedStyle,
        cached_raw_hash: Option<u64>,
        is_plain_raw: bool,
    ) {
        if cs.animation.is_some() {
            self.has_animation = true;
        }
        let fh = if is_plain_raw {
            if let Some(h) = cached_raw_hash {
                h
            } else {
                let h = style_layout_fields_hash(cs);
                if let Some(e) = self.face.entries.get_mut(&(nid.index() as u32)) {
                    e.raw_layout_hash = Some(h);
                }
                h
            }
        } else {
            style_layout_fields_hash(cs)
        };
        let (k1, k2) = layout_identity_contrib(nid.0, fh);
        self.layout_count += 1;
        self.layout_acc1 = self.layout_acc1.wrapping_add(k1);
        self.layout_acc2 ^= k2;
    }

    /// Previous pseudo-element cascade when the host face version and the
    /// gated pseudo-rule list are unchanged. `kind` is 0 for ::before and 1
    /// for ::after.
    pub(crate) fn lookup_pseudo(
        &self,
        nid: NodeId,
        kind: usize,
        matched: &[(usize, u32)],
        host_version: u64,
    ) -> Option<PseudoLookup> {
        let p = self
            .face
            .entries
            .get(&(nid.index() as u32))?
            .pseudos
            .as_deref()?
            .get(kind)?
            .as_ref()?;
        if p.host_version != host_version || !matched_eq(&p.matched, matched) {
            return None;
        }
        Some(match &p.value {
            PseudoValue::NoContent => PseudoLookup::NoContent,
            PseudoValue::Style(style) => PseudoLookup::Style(Arc::clone(style)),
        })
    }

    /// Store or invalidate one pseudo-element face. `style = None` records a
    /// zero-style `NoContent` sentinel when `cacheable` is true. Uncacheable
    /// pseudos are explicitly cleared so a previously cacheable shape cannot go
    /// stale.
    pub(crate) fn record_pseudo(
        &mut self,
        nid: NodeId,
        kind: usize,
        matched: &[(usize, u32)],
        host_version: u64,
        style: Option<&Arc<ComputedStyle>>,
        cacheable: bool,
    ) {
        let Some(entry) = self.face.entries.get_mut(&(nid.index() as u32)) else {
            return;
        };
        entry.raw_layout_hash = None;
        if cacheable {
            let value = match style {
                Some(s) => PseudoValue::Style(Arc::clone(s)),
                None => PseudoValue::NoContent,
            };
            let pair = entry.pseudos.get_or_insert_with(Box::default);
            if let Some(slot) = pair.get_mut(kind) {
                *slot = Some(PseudoEntry {
                    matched: pack_matched(matched),
                    host_version,
                    value,
                });
            }
        } else {
            let drop_box = if let Some(pair) = entry.pseudos.as_deref_mut() {
                if let Some(slot) = pair.get_mut(kind) {
                    *slot = None;
                }
                pair[0].is_none() && pair[1].is_none()
            } else {
                false
            };
            if drop_box {
                entry.pseudos = None;
            }
        }
    }
}

/// Take the persistent main-document rule buckets out of `DomTree`'s `StyleMemo`.
pub(crate) fn take_cached_buckets(tree: &DomTree) -> Option<CachedNodeBuckets> {
    let mut memo = tree
        .take_style_memo()
        .and_then(|b| b.downcast::<StyleMemo>().ok())
        .map(|b| *b)?;
    let buckets = memo
        .extra
        .as_deref_mut()
        .and_then(|e| e.cached_buckets.take());
    tree.set_style_memo(Box::new(memo));
    buckets
}

/// Store the persistent main-document rule buckets back into `DomTree`'s `StyleMemo`.
pub(crate) fn put_cached_buckets(tree: &DomTree, buckets: CachedNodeBuckets) {
    let mut memo = tree
        .take_style_memo()
        .and_then(|b| b.downcast::<StyleMemo>().ok())
        .map(|b| *b)
        .unwrap_or_default();
    memo.extra
        .get_or_insert_with(Default::default)
        .cached_buckets = Some(buckets);
    tree.set_style_memo(Box::new(memo));
}

/// Take the persistent iframe subtree rule buckets out of `DomTree`'s `StyleMemo`
/// (4-slot LRU).
pub(crate) fn take_cached_buckets_within(
    tree: &DomTree,
    root: NodeId,
) -> Option<CachedNodeBuckets> {
    let mut memo = tree
        .take_style_memo()
        .and_then(|b| b.downcast::<StyleMemo>().ok())
        .map(|b| *b)?;
    let buckets = memo.extra.as_deref_mut().and_then(|e| {
        e.iframe_cached_buckets
            .iter()
            .position(|(r, _)| *r == root)
            .map(|pos| e.iframe_cached_buckets.remove(pos).1)
    });
    tree.set_style_memo(Box::new(memo));
    buckets
}

/// Store the persistent iframe subtree rule buckets back into `DomTree`'s
/// `StyleMemo` (4-slot LRU).
pub(crate) fn put_cached_buckets_within(tree: &DomTree, root: NodeId, buckets: CachedNodeBuckets) {
    let mut memo = tree
        .take_style_memo()
        .and_then(|b| b.downcast::<StyleMemo>().ok())
        .map(|b| *b)
        .unwrap_or_default();
    let ex = memo.extra.get_or_insert_with(Default::default);
    ex.iframe_cached_buckets.retain(|(r, _)| *r != root);
    if ex.iframe_cached_buckets.len() >= IFRAME_LRU_CAP {
        ex.iframe_cached_buckets.remove(0);
    }
    ex.iframe_cached_buckets.push((root, buckets));
    tree.set_style_memo(Box::new(memo));
}

/// Drop the tree's cascade memo (the next run recomputes every element).
pub fn clear_style_memo(tree: &DomTree) {
    drop(tree.take_style_memo());
}

/// Clear any cached layout summary on `StyleMemo` (used when a cascade ran
/// without `MemoRun`, e.g. with animations/transitions or unkeyed rules).
pub(crate) fn clear_last_layout_summary(tree: &DomTree) {
    if let Some(mut memo) = tree
        .take_style_memo()
        .and_then(|b| b.downcast::<StyleMemo>().ok())
        .map(|b| *b)
    {
        if let Some(ex) = memo.extra.as_deref_mut() {
            ex.last_layout_identity = None;
            ex.last_has_animation = None;
        }
        tree.set_style_memo(Box::new(memo));
    }
}

/// Clear any cached iframe subtree layout summary for `root`.
pub(crate) fn clear_last_layout_summary_within(tree: &DomTree, root: NodeId) {
    if let Some(mut memo) = tree
        .take_style_memo()
        .and_then(|b| b.downcast::<StyleMemo>().ok())
        .map(|b| *b)
    {
        if let Some(ex) = memo.extra.as_deref_mut() {
            ex.last_iframe_layout_identity.retain(|(r, _)| *r != root);
        }
        tree.set_style_memo(Box::new(memo));
    }
}

/// Return the O(1) incremental 128-bit layout digest recorded by the last
/// main-document `compute_styles*` call, if valid.
pub fn last_cascade_layout_identity(tree: &DomTree) -> Option<(usize, u64, u64)> {
    let memo = tree.take_style_memo()?;
    let val = memo
        .downcast_ref::<StyleMemo>()
        .and_then(|m| m.extra.as_deref())
        .and_then(|e| e.last_layout_identity);
    tree.set_style_memo(memo);
    val
}

/// Return the O(1) incremental 128-bit layout digest recorded by the last
/// iframe-subtree `compute_styles_timed_within_cached` call for `root`, if valid.
pub fn last_cascade_layout_identity_within(
    tree: &DomTree,
    root: NodeId,
) -> Option<(usize, u64, u64)> {
    let memo = tree.take_style_memo()?;
    let val = memo
        .downcast_ref::<StyleMemo>()
        .and_then(|m| m.extra.as_deref())
        .and_then(|e| {
            e.last_iframe_layout_identity
                .iter()
                .find(|(r, _)| *r == root)
                .map(|&(_, ident)| ident)
        });
    tree.set_style_memo(memo);
    val
}

/// Return whether the last main-document `compute_styles*` saw any element
/// carrying an active CSS `animation`.
pub fn last_cascade_has_animation(tree: &DomTree) -> Option<bool> {
    let memo = tree.take_style_memo()?;
    let val = memo
        .downcast_ref::<StyleMemo>()
        .and_then(|m| m.extra.as_deref())
        .and_then(|e| e.last_has_animation);
    tree.set_style_memo(memo);
    val
}

/// (hits, misses) of the tree's last memoized cascade run.
#[cfg(test)]
pub(crate) fn last_stats(tree: &DomTree) -> (usize, usize) {
    let memo = tree.take_style_memo();
    let stats = memo
        .as_ref()
        .and_then(|b| b.downcast_ref::<StyleMemo>())
        .map_or((0, 0), |m| m.last_stats);
    if let Some(b) = memo {
        tree.set_style_memo(b);
    }
    stats
}

/// (hits, misses) of pseudo-element memo lookups on the last cascade run.
#[cfg(test)]
pub(crate) fn last_pseudo_stats(tree: &DomTree) -> (usize, usize) {
    let memo = tree.take_style_memo();
    let stats = memo
        .as_ref()
        .and_then(|b| b.downcast_ref::<StyleMemo>())
        .map_or((0, 0), |m| m.last_pseudo_stats);
    if let Some(b) = memo {
        tree.set_style_memo(b);
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compute_styles_timed;
    use diting_css::{CssMediaType, parse_stylesheet_full};
    use diting_dom::tree_sink::parse_html;
    use diting_html5ever::{LocalName, Namespace, Prefix, QualName, ns};

    fn mk_attr(ns: Namespace, prefix: Option<&str>, local: &str, value: &str) -> Attribute {
        Attribute {
            name: QualName {
                prefix: prefix.map(Prefix::from),
                ns,
                local: LocalName::from(local),
            },
            value: value.to_string(),
        }
    }

    #[test]
    fn entry_size_stays_compact() {
        let entry_sz = std::mem::size_of::<Entry>();
        let style_sz = std::mem::size_of::<ComputedStyle>();
        let pseudo_entry_sz = std::mem::size_of::<PseudoEntry>();
        assert!(
            entry_sz <= 1920,
            "Entry must stay compact (one inline ComputedStyle + boxed optional fields), got {entry_sz} B"
        );
        assert!(
            entry_sz <= style_sz + 160,
            "Entry ({entry_sz} B) must not embed extra inline ComputedStyle fields over ComputedStyle ({style_sz} B)"
        );
        assert!(
            pseudo_entry_sz <= 40,
            "PseudoEntry must stay compact (boxed ComputedStyle / NoContent sentinel), got {pseudo_entry_sz} B"
        );
    }

    #[test]
    fn sparse_storage_skips_text_and_comment_nodes() {
        let html = r#"<html><body><!-- c1 -->t1<!-- c2 --><div id="a">t2<!-- c3 --><span>t3</span></div><!-- c4 -->t4</body></html>"#;
        let tree = parse_html(html);
        let vp = (800.0, 600.0);
        let (rules, kf, _) = parse_stylesheet_full(
            "div { color: rgb(1, 2, 3); }",
            vp,
            CssMediaType::Screen,
            &Default::default(),
        );
        let _ = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));

        // Count element nodes vs non-element slots in the DOM.
        let mut elem_indices = std::collections::HashSet::new();
        let mut stack = vec![tree.document()];
        while let Some(nid) = stack.pop() {
            if tree.with_node(nid, |n| n.is_element()).unwrap_or(false) {
                elem_indices.insert(nid.index() as u32);
            }
            stack.extend(tree.children(nid));
        }
        assert!(
            tree.node_slot_count() > elem_indices.len() + 5,
            "fixture must contain non-element (text/comment/doc) slots"
        );

        let boxed = tree.take_style_memo().expect("style memo stored");
        let memo = boxed.downcast_ref::<StyleMemo>().expect("StyleMemo type");
        let face = memo.face.as_ref().expect("active face populated");
        assert_eq!(
            face.entries.len(),
            elem_indices.len(),
            "sparse map must store only element entries, zero text/comment slots"
        );
        for &k in face.entries.keys() {
            assert!(
                elem_indices.contains(&k),
                "non-element node index {k} must not appear in StyleMemo"
            );
        }
        tree.set_style_memo(boxed);
    }

    #[test]
    fn attrs_hash_detects_name_value_prefix_and_order_changes() {
        let base = vec![
            mk_attr(ns!(), None, "data-a", "1"),
            mk_attr(ns!(), None, "data-b", "2"),
        ];
        let same = vec![
            mk_attr(ns!(), None, "data-a", "1"),
            mk_attr(ns!(), None, "data-b", "2"),
        ];
        let val_diff = vec![
            mk_attr(ns!(), None, "data-a", "9"),
            mk_attr(ns!(), None, "data-b", "2"),
        ];
        let name_diff = vec![
            mk_attr(ns!(), None, "data-x", "1"),
            mk_attr(ns!(), None, "data-b", "2"),
        ];
        let ns_diff = vec![
            mk_attr(ns!(xml), None, "data-a", "1"),
            mk_attr(ns!(), None, "data-b", "2"),
        ];
        let pfx_diff = vec![
            mk_attr(ns!(), Some("xml"), "data-a", "1"),
            mk_attr(ns!(), None, "data-b", "2"),
        ];
        let reordered = vec![
            mk_attr(ns!(), None, "data-b", "2"),
            mk_attr(ns!(), None, "data-a", "1"),
        ];
        let sep_a = vec![mk_attr(ns!(), None, "ab", "c")];
        let sep_b = vec![mk_attr(ns!(), None, "a", "bc")];

        assert_eq!(attrs_fingerprint(&base), attrs_fingerprint(&same));
        assert_ne!(attrs_fingerprint(&base), attrs_fingerprint(&val_diff));
        assert_ne!(attrs_fingerprint(&base), attrs_fingerprint(&name_diff));
        assert_ne!(attrs_fingerprint(&base), attrs_fingerprint(&ns_diff));
        assert_ne!(attrs_fingerprint(&base), attrs_fingerprint(&pfx_diff));
        assert_ne!(attrs_fingerprint(&base), attrs_fingerprint(&reordered));
        assert_ne!(attrs_fingerprint(&sep_a), attrs_fingerprint(&sep_b));

        // End-to-end memo invalidation on attribute mutation with identical matched rules.
        let tree = parse_html(
            r#"<html><body><div id="t" style="color: rgb(10, 0, 0)">x</div></body></html>"#,
        );
        let t = tree.get_element_by_id("t").unwrap();
        let vp = (800.0, 600.0);
        let (rules, kf, _) = parse_stylesheet_full(
            "div { margin: 1px; }",
            vp,
            CssMediaType::Screen,
            &Default::default(),
        );
        let s1 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));
        assert_eq!(s1[&t].color, Some(diting_css::Color(10, 0, 0, 255)));

        // Unchanged attribute hits cleanly.
        let _ = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));
        let (hits, misses) = last_stats(&tree);
        assert!(
            hits > 0 && misses == 0,
            "expected full hit: {hits}/{misses}"
        );

        // Changing inline style attribute mutates attrs_hash with identical matched rule list.
        tree.set_attribute_noted(t, "style", "color: rgb(0, 20, 0)");
        let s2 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));
        assert_eq!(s2[&t].color, Some(diting_css::Color(0, 20, 0, 255)));
        let (_, misses_after) = last_stats(&tree);
        assert_eq!(
            misses_after, 1,
            "inline style attribute edit must invalidate only target"
        );
    }

    #[test]
    fn pseudo_entries_box_lazily_and_hit_cleanly() {
        let html =
            r#"<html><body><div id="plain">a</div><div id="deco" class="d">b</div></body></html>"#;
        let tree = parse_html(html);
        let plain = tree.get_element_by_id("plain").unwrap();
        let deco = tree.get_element_by_id("deco").unwrap();
        let vp = (800.0, 600.0);
        let css = r#"
            .d::before { content: "B"; color: rgb(1, 2, 3); }
            .d::after { content: "A"; color: rgb(4, 5, 6); }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());

        let s1 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));
        assert_eq!(last_pseudo_stats(&tree), (0, 2));

        let s2 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));
        assert_eq!(last_pseudo_stats(&tree), (2, 0));
        assert_eq!(s1[&deco], s2[&deco]);

        let boxed = tree.take_style_memo().expect("memo stored");
        let memo = boxed.downcast_ref::<StyleMemo>().expect("StyleMemo");
        let face = memo.face.as_ref().expect("active face");
        assert!(
            face.entries[&(plain.index() as u32)].pseudos.is_none(),
            "element without pseudos must not allocate pseudo box"
        );
        let deco_pseudos = face.entries[&(deco.index() as u32)]
            .pseudos
            .as_deref()
            .expect("decorated element must cache pseudos");
        assert!(deco_pseudos[0].is_some() && deco_pseudos[1].is_some());
        tree.set_style_memo(boxed);

        // Clearing both pseudo slots as uncacheable frees the outer Box back to None.
        let mut run = MemoRun::begin(&tree, &rules, vp, Some(1), None);
        run.record_pseudo(deco, 0, &[], 0, None, false);
        run.record_pseudo(deco, 1, &[], 0, None, false);
        assert!(
            run.face.entries[&(deco.index() as u32)].pseudos.is_none(),
            "clearing all pseudo slots must drop the boxed pair"
        );
        run.finish(&tree, false);
    }

    #[test]
    fn reset_only_and_content_none_pseudos_elide_pseudo_pair_and_memo_style() {
        let html = r#"<html><body>
            <div id="a">plain</div>
            <div id="b" class="none-pseudo">none</div>
            <div id="c" class="real-pseudo">real</div>
        </body></html>"#;
        let tree = parse_html(html);
        let a = tree.get_element_by_id("a").unwrap();
        let b = tree.get_element_by_id("b").unwrap();
        let c = tree.get_element_by_id("c").unwrap();
        let vp = (800.0, 600.0);
        let css = r#"
            *, ::before, ::after { box-sizing: border-box; }
            .none-pseudo::before { content: none; color: rgb(1, 2, 3); }
            .real-pseudo::before { content: "hi"; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());

        let s1 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));
        assert!(
            s1[&a].pseudos.is_none(),
            "reset-only `*, ::before, ::after` must not attach PseudoPair"
        );
        assert!(
            s1[&b].pseudos.is_none(),
            "`content: none` must not attach PseudoPair"
        );
        let c_before = s1[&c]
            .pseudos
            .as_deref()
            .and_then(|p| p.before.as_ref())
            .expect("real content pseudo must still attach");
        assert_eq!(c_before.content_resolved.as_deref(), Some("hi"));
        assert_eq!(
            c_before.box_sizing,
            Some(diting_css::BoxSizing::BorderBox),
            "content-generating pseudo must still inherit `*, ::before, ::after` reset rules"
        );
        // Only the 2 content-bearing rule elements (b::before, c::before) evaluated on pass 1.
        assert_eq!(last_pseudo_stats(&tree), (0, 2));

        // Pass 2: both `NoContent` sentinel (b) and real style (c) hit cleanly.
        let s2 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));
        assert_eq!(last_pseudo_stats(&tree), (2, 0));
        assert_eq!(s1[&a], s2[&a]);
        assert_eq!(s1[&b], s2[&b]);
        assert_eq!(s1[&c], s2[&c]);

        // Verify memo storage: `a` has no pseudos box, `b` stores compact NoContent, `c` stores Style.
        let boxed = tree.take_style_memo().expect("memo stored");
        let memo = boxed.downcast_ref::<StyleMemo>().expect("StyleMemo");
        let face = memo.face.as_ref().expect("active face");
        assert!(face.entries[&(a.index() as u32)].pseudos.is_none());
        assert!(matches!(
            face.entries[&(b.index() as u32)]
                .pseudos
                .as_deref()
                .and_then(|p| p[0].as_ref())
                .map(|pe| &pe.value),
            Some(PseudoValue::NoContent)
        ));
        assert!(matches!(
            face.entries[&(c.index() as u32)]
                .pseudos
                .as_deref()
                .and_then(|p| p[0].as_ref())
                .map(|pe| &pe.value),
            Some(PseudoValue::Style(_))
        ));
        tree.set_style_memo(boxed);
    }

    #[test]
    fn removed_nodes_are_pruned_and_shadow_scoped_shares_single_face() {
        let html = r#"<html><body>
            <div id="keep">a</div>
            <div id="drop">b</div>
            <div id="host"><template shadowrootmode="open"><span class="in">s</span></template></div>
        </body></html>"#;
        let tree = parse_html(html);
        let keep = tree.get_element_by_id("keep").unwrap();
        let drop_id = tree.get_element_by_id("drop").unwrap();
        let host = tree.get_element_by_id("host").unwrap();
        let sr = tree.shadow_root(host).expect("shadow root");
        let vp = (800.0, 600.0);
        let (outer_rules, kf, _) = parse_stylesheet_full(
            "*, ::before, ::after { box-sizing: border-box; } #keep { color: rgb(1, 2, 3); }",
            vp,
            CssMediaType::Screen,
            &Default::default(),
        );
        let (shadow_rules, _, _) = parse_stylesheet_full(
            ".in { color: rgb(9, 8, 7); } .in::before { content: \"S\"; }",
            vp,
            CssMediaType::Screen,
            &Default::default(),
        );

        // Pass 1: plain document pass populates the single active face.
        let _ = compute_styles_timed(&tree, &outer_rules, &kf, None, &[], vp, Some(1));
        {
            let boxed = tree.take_style_memo().expect("memo stored");
            let memo = boxed.downcast_ref::<StyleMemo>().expect("StyleMemo");
            assert!(
                memo.face
                    .as_ref()
                    .unwrap()
                    .entries
                    .contains_key(&(drop_id.index() as u32))
            );
            tree.set_style_memo(boxed);
        }

        // Remove `#drop`, then run shadow-scoped pass with combined rules:
        // single face remaps surviving light entries, prunes `#drop`, and styles
        // the shadow rule's `::before` accurately without allocating resets.
        tree.remove(drop_id);
        let mut all_rules = outer_rules.clone();
        let start = all_rules.len();
        all_rules.extend(shadow_rules);
        let end = all_rules.len();
        let ranges = [(start, end, vec![sr])];
        let scoped = crate::compute_styles_shadow_scoped_cached(
            &tree,
            &all_rules,
            &kf,
            None,
            &[],
            &ranges,
            None,
            vp,
            Some(1),
        );
        assert!(scoped[&keep].pseudos.is_none());
        let inner_span = tree.children(sr)[0];
        assert_eq!(
            scoped[&inner_span].color,
            Some(diting_css::Color(9, 8, 7, 255))
        );
        assert_eq!(
            scoped[&inner_span]
                .pseudos
                .as_deref()
                .and_then(|p| p.before.as_ref())
                .and_then(|b| b.content_resolved.as_deref()),
            Some("S")
        );
        let boxed = tree.take_style_memo().expect("memo stored");
        let memo = boxed.downcast_ref::<StyleMemo>().expect("StyleMemo");
        let face = memo.face.as_ref().expect("single active face");
        assert!(
            !face.entries.contains_key(&(drop_id.index() as u32)),
            "removed element must be pruned from StyleMemo at finish"
        );
        assert!(face.entries.contains_key(&(keep.index() as u32)));
        assert!(
            std::mem::size_of::<StyleMemo>() <= 200,
            "StyleMemo must hold only one active face slot, got {} B",
            std::mem::size_of::<StyleMemo>()
        );
        tree.set_style_memo(boxed);
    }

    #[test]
    fn css_key_fast_path_reuses_face_and_finish_avoids_churn_shrinking() {
        let mut items = String::new();
        for i in 0..40 {
            items.push_str(&format!("<div id=\"n{i}\" class=\"a\">x</div>"));
        }
        let tree = parse_html(&format!("<html><body>{items}</body></html>"));
        let vp = (800.0, 600.0);
        let css = "@layer base { .a { color: rgb(1, 2, 3); } } .b { color: rgb(9, 8, 7); }";
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());

        let s1 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(77));
        {
            let mut boxed = tree.take_style_memo().expect("memo stored");
            let memo = boxed.downcast_mut::<StyleMemo>().expect("StyleMemo");
            let face = memo.face.as_mut().expect("active face");
            assert_eq!(face.css_key, Some(77));
            // Reserve modest slack under the 4*len + 256 shrink threshold.
            face.entries.reserve(180);
            assert!(face.entries.capacity() >= 180);
            tree.set_style_memo(boxed);
        }

        // Mutate one node and remove one node with the same css_key: fast path
        // keeps existing hits, updates only the mutated node, prunes the
        // removed node, and does not shrink `entries` while below 4*len + 256.
        let n0 = tree.get_element_by_id("n0").unwrap();
        let n1 = tree.get_element_by_id("n1").unwrap();
        tree.set_attribute_noted(n0, "class", "b");
        tree.remove(n1);
        let s2 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(77));
        assert_eq!(s2[&n0].color, Some(diting_css::Color(9, 8, 7, 255)));
        let (hits, misses) = last_stats(&tree);
        assert!(
            hits >= 38 && misses == 1,
            "expected fast-path reuse: {hits}/{misses}"
        );
        assert_eq!(
            s1[&tree.get_element_by_id("n2").unwrap()],
            s2[&tree.get_element_by_id("n2").unwrap()]
        );

        {
            let mut boxed = tree.take_style_memo().expect("memo stored");
            let memo = boxed.downcast_mut::<StyleMemo>().expect("StyleMemo");
            let face = memo.face.as_mut().expect("active face");
            assert!(!face.entries.contains_key(&(n1.index() as u32)));
            assert!(
                face.entries.capacity() >= 180,
                "steady-state removal below 4*len+256 must not trigger shrink_to_fit (cap={})",
                face.entries.capacity()
            );
            // Excess slack above 4*len + 256 must still reclaim on finish.
            face.entries.reserve(800);
            assert!(face.entries.capacity() >= 800);
            tree.set_style_memo(boxed);
        }
        let _ = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(77));
        {
            let boxed = tree.take_style_memo().expect("memo stored");
            let memo = boxed.downcast_ref::<StyleMemo>().expect("StyleMemo");
            let face = memo.face.as_ref().expect("active face");
            assert!(
                face.entries.capacity() < 200,
                "major contraction above 4*len+256 must reclaim entries capacity (cap={})",
                face.entries.capacity()
            );
            tree.set_style_memo(boxed);
        }
    }

    #[test]
    fn attr_rev_fast_path_and_iterative_cascade_match_cold_under_mutations_and_slots() {
        let html = r#"<html><body>
            <div id="host"><span id="slotted" class="a">hi</span></div>
            <div id="sib" class="b" style="color: rgb(1, 2, 3)"><p id="deep">x</p></div>
        </body></html>"#;
        let tree = parse_html(html);
        let host = tree.get_element_by_id("host").unwrap();
        let slotted = tree.get_element_by_id("slotted").unwrap();
        let sib = tree.get_element_by_id("sib").unwrap();
        let deep = tree.get_element_by_id("deep").unwrap();
        let sr = tree
            .attach_shadow_root(host, diting_dom::ShadowRootMode::Open)
            .unwrap();
        let slot_el = tree.new_node(diting_dom::NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from("slot")),
            attrs: vec![mk_attr(ns!(), None, "style", "color: rgb(9, 8, 7)")],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        tree.append_child(sr, slot_el);

        let vp = (800.0, 600.0);
        let (rules, kf, _) = parse_stylesheet_full(
            ".a { font-size: 18px; } .b { padding: 4px; } .c { color: rgb(20, 30, 40); }",
            vp,
            CssMediaType::Screen,
            &Default::default(),
        );

        let s1 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(55));
        assert_eq!(s1[&slotted].color, Some(diting_css::Color(9, 8, 7, 255)));
        assert_eq!(s1[&sib].color, Some(diting_css::Color(1, 2, 3, 255)));

        // Second pass hits the O(1) (nid_raw, attr_rev) fast path.
        let s2 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(55));
        assert_eq!(s1, s2);
        let (hits, _) = last_stats(&tree);
        assert!(hits >= 4, "expected attr_rev memo hits, got {hits}");

        // Mutating style attr bumps attr_rev and recomputes exact cold cascade.
        tree.set_attribute_noted(sib, "style", "color: rgb(44, 55, 66)");
        tree.set_attribute_noted(deep, "class", "c");
        let warm = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(55));
        clear_style_memo(&tree);
        let cold = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);
        assert_eq!(warm, cold);
        assert_eq!(warm[&sib].color, Some(diting_css::Color(44, 55, 66, 255)));
        assert_eq!(warm[&deep].color, Some(diting_css::Color(20, 30, 40, 255)));
    }

    #[test]
    fn four_slot_iframe_lru_avoids_thrashing_across_four_roots() {
        let tree = parse_html("<html><body><div>host</div></body></html>");
        let vp = (400.0, 300.0);
        let (rules, kf, _) = parse_stylesheet_full(
            ".item { color: rgb(1, 2, 3); }",
            vp,
            CssMediaType::Screen,
            &Default::default(),
        );
        let mut roots = Vec::new();
        for _ in 0..4 {
            let r = tree.new_plain_html_element(LocalName::from("div"), false);
            let c = tree.new_plain_html_element(LocalName::from("span"), false);
            tree.set_attribute_noted(c, "class", "item");
            tree.append_child(r, c);
            tree.set_subdoc_root(r, true);
            roots.push(r);
        }
        // Cold pass across all 4 iframe roots.
        for (i, &r) in roots.iter().enumerate() {
            let _ = crate::compute_styles_timed_within_cached(
                &tree,
                &rules,
                &kf,
                None,
                r,
                &[],
                vp,
                Some(100 + i as u64),
            );
        }
        // Round-robin across all 4 roots must get 100% memo hits (zero thrashing!).
        for (i, &r) in roots.iter().enumerate() {
            let _ = crate::compute_styles_timed_within_cached(
                &tree,
                &rules,
                &kf,
                None,
                r,
                &[],
                vp,
                Some(100 + i as u64),
            );
            let (hits, misses) = last_stats(&tree);
            assert!(
                hits >= 2 && misses == 0,
                "iframe {i} should stay warm in 4-slot LRU (hits={hits}, misses={misses})"
            );
        }
    }

    #[test]
    fn p1_28_dynamic_pseudo_activation_preserves_cold_non_content_rules() {
        let html = r#"<html><body><div id="b" class="box">x</div></body></html>"#;
        let tree = parse_html(html);
        let b = tree.get_element_by_id("b").unwrap();
        let vp = (800.0, 600.0);
        let css = r#"
            .box::before { color: rgb(255, 0, 0); }
            .box.active::before { content: "hi"; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());

        // Cold build: only non-content `.box::before` matches; no pseudo generated yet.
        let s1 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(28));
        assert!(s1[&b].pseudos.is_none());

        // Dynamically add `.active` -> incremental patch adds `content: "hi"` rule.
        // Cold `.box::before { color: red }` MUST NOT have been pruned from CachedNodeBuckets.
        tree.set_attribute_noted(b, "class", "box active");
        let s2 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(28));
        let before = s2[&b]
            .pseudos
            .as_deref()
            .and_then(|p| p.before.as_ref())
            .expect("activating .active must generate ::before");
        assert_eq!(before.content_resolved.as_deref(), Some("hi"));
        assert_eq!(
            before.color,
            Some(diting_css::Color(255, 0, 0, 255)),
            "cold non-content ::before rule must survive incremental pseudo activation"
        );

        // Toggle off and back on: still preserves color: red and matches cold oracle.
        tree.set_attribute_noted(b, "class", "box");
        let s3 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(28));
        assert!(s3[&b].pseudos.is_none());

        tree.set_attribute_noted(b, "class", "box active");
        let s4 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(28));
        clear_style_memo(&tree);
        let cold = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);
        assert_eq!(s4[&b], cold[&b]);
    }
}
