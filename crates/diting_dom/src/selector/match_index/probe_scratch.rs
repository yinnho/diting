//! Thread-local scratch buffers and hit-map recording/compaction helpers
//! for [`super`] (`probe.rs`).
//!
//! Split out of `probe.rs` to keep `probe.rs` well under the 1,500-line
//! god-file cap (ARCHITECTURE.md §6 P2).

use std::cell::RefCell;
use std::collections::HashMap;

use diting_selectors::matching::MatchingContext;
use diting_selectors::parser::{Selector, SelectorList};

use super::super::super::bloom::AncestorBloom;
use super::super::super::{DitingSelector, DomElement};
use super::super::invalidation::{AncBlooms, FastAncestorBloom, SelectorBloomFilter};
use super::sibling_share::SiblingShareCache;

pub(in crate::selector::match_index) fn compact_hit_maps(
    hits: &mut HashMap<usize, Vec<(usize, u32)>>,
    pseudo_hits: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
) {
    for v in hits.values_mut() {
        v.shrink_to_fit();
    }
    hits.shrink_to_fit();
    for slots in pseudo_hits.values_mut() {
        for v in slots.iter_mut() {
            v.shrink_to_fit();
        }
    }
    pseudo_hits.shrink_to_fit();
}

pub(super) struct ProbeScratch {
    pub(super) caches: diting_selectors::context::SelectorCaches,
    pub(super) used_selector_caches: bool,
    pub(super) anc_bloom: AncestorBloom,
    pub(super) fast_anc_bloom: FastAncestorBloom,
    pub(super) candidates: Vec<usize>,
    pub(super) gated_hits: Vec<usize>,
    pub(super) seen_gen: Vec<u32>,
    pub(super) seen_epoch: u32,
    pub(super) hits_by_rule: Vec<Vec<(usize, u32)>>,
    pub(super) hits_unsorted: Vec<bool>,
    pub(super) touched_hits: Vec<usize>,
    pub(super) pseudo_by_rule: Vec<[Vec<(usize, u32)>; 2]>,
    pub(super) pseudo_unsorted: Vec<[bool; 2]>,
    pub(super) touched_pseudo: Vec<usize>,
    pub(super) sibling_share: SiblingShareCache,
}

impl ProbeScratch {
    fn new() -> Self {
        Self {
            caches: diting_selectors::context::SelectorCaches::default(),
            used_selector_caches: false,
            anc_bloom: AncestorBloom::new(),
            fast_anc_bloom: FastAncestorBloom::new(),
            candidates: Vec::with_capacity(32),
            gated_hits: Vec::with_capacity(8),
            seen_gen: Vec::new(),
            seen_epoch: 0,
            hits_by_rule: Vec::new(),
            hits_unsorted: Vec::new(),
            touched_hits: Vec::with_capacity(64),
            pseudo_by_rule: Vec::new(),
            pseudo_unsorted: Vec::new(),
            touched_pseudo: Vec::with_capacity(16),
            sibling_share: SiblingShareCache::new(),
        }
    }

    pub(super) fn prepare_rule_slots(&mut self, rule_count: usize) {
        if self.hits_by_rule.len() < rule_count {
            self.hits_by_rule.resize_with(rule_count, Vec::new);
            self.hits_unsorted.resize(rule_count, false);
            self.pseudo_by_rule
                .resize_with(rule_count, || [Vec::new(), Vec::new()]);
            self.pseudo_unsorted.resize(rule_count, [false, false]);
            self.seen_gen.resize(rule_count, 0);
        }
    }
}

thread_local! {
    static PROBE_SCRATCH: RefCell<Option<ProbeScratch>> = const { RefCell::new(None) };
}

pub(super) struct ScratchGuard(pub(super) Option<ProbeScratch>);

impl ScratchGuard {
    pub(super) fn take() -> Self {
        let s = PROBE_SCRATCH.with(|cell| cell.borrow_mut().take());
        Self(Some(s.unwrap_or_else(ProbeScratch::new)))
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        if let Some(mut s) = self.0.take() {
            if s.candidates.capacity() > 4096 {
                s.candidates = Vec::with_capacity(32);
            } else {
                s.candidates.clear();
            }
            for ri in s.touched_hits.drain(..) {
                s.hits_by_rule[ri].clear();
                s.hits_unsorted[ri] = false;
            }
            for ri in s.touched_pseudo.drain(..) {
                s.pseudo_by_rule[ri][0].clear();
                s.pseudo_by_rule[ri][1].clear();
                s.pseudo_unsorted[ri] = [false, false];
            }
            if s.hits_by_rule.len() > 4096 {
                s.hits_by_rule.truncate(4096);
                s.hits_by_rule.shrink_to_fit();
                s.hits_unsorted.truncate(4096);
                s.hits_unsorted.shrink_to_fit();
                s.pseudo_by_rule.truncate(4096);
                s.pseudo_by_rule.shrink_to_fit();
                s.pseudo_unsorted.truncate(4096);
                s.pseudo_unsorted.shrink_to_fit();
                s.seen_gen.truncate(4096);
                s.seen_gen.shrink_to_fit();
            }
            s.gated_hits.clear();
            s.fast_anc_bloom.clear();
            s.anc_bloom.clear();
            s.sibling_share.shrink_on_drop();
            if s.used_selector_caches {
                s.caches = diting_selectors::context::SelectorCaches::default();
                s.used_selector_caches = false;
            }
            PROBE_SCRATCH.with(|cell| {
                let mut slot = cell.borrow_mut();
                if slot.is_none() {
                    *slot = Some(s);
                }
            });
        }
    }
}

#[inline]
pub(super) fn record_dense_hit(
    hits_by_rule: &mut [Vec<(usize, u32)>],
    hits_unsorted: &mut [bool],
    touched: &mut Vec<usize>,
    ri: usize,
    node_idx: usize,
    spec: u32,
) {
    let slot = &mut hits_by_rule[ri];
    if slot.is_empty() {
        touched.push(ri);
    } else if slot[slot.len() - 1].0 > node_idx {
        hits_unsorted[ri] = true;
    }
    slot.push((node_idx, spec));
}

/// Fast hit emitter for [`super::sibling_share::SiblingShareCache::try_emit_hit`]:
/// every `ri` cached in a share exemplar was already recorded (non-empty and in
/// `touched_hits`) earlier in this pass, so skip emptiness check and `touched` push.
#[inline(always)]
pub(super) fn record_dense_hit_known_touched(
    hits_by_rule: &mut [Vec<(usize, u32)>],
    hits_unsorted: &mut [bool],
    ri: usize,
    node_idx: usize,
    spec: u32,
) {
    debug_assert!(ri < hits_by_rule.len() && ri < hits_unsorted.len());
    // SAFETY: `ri` came from a cached exemplar recorded earlier in this pass
    // after `prepare_rule_slots` sized both slices identically.
    let slot = unsafe { hits_by_rule.get_unchecked_mut(ri) };
    debug_assert!(!slot.is_empty());
    // SAFETY: exemplar already pushed at least one entry into `slot`.
    let last_idx = unsafe { slot.get_unchecked(slot.len() - 1).0 };
    if last_idx > node_idx {
        // SAFETY: `ri < hits_unsorted.len()`.
        unsafe {
            *hits_unsorted.get_unchecked_mut(ri) = true;
        }
    }
    slot.push((node_idx, spec));
}

#[inline]
pub(super) fn record_dense_pseudo_hit(
    pseudo_by_rule: &mut [[Vec<(usize, u32)>; 2]],
    pseudo_unsorted: &mut [[bool; 2]],
    touched: &mut Vec<usize>,
    ri: usize,
    pslot: usize,
    node_idx: usize,
    spec: u32,
) {
    let pair = &mut pseudo_by_rule[ri];
    if pair[0].is_empty() && pair[1].is_empty() {
        touched.push(ri);
    }
    let vec = &mut pair[pslot];
    if !vec.is_empty() && vec[vec.len() - 1].0 > node_idx {
        pseudo_unsorted[ri][pslot] = true;
    }
    vec.push((node_idx, spec));
}

#[inline(always)]
pub(super) fn record_dense_pseudo_hit_known_touched(
    pseudo_by_rule: &mut [[Vec<(usize, u32)>; 2]],
    pseudo_unsorted: &mut [[bool; 2]],
    ri: usize,
    pslot: usize,
    node_idx: usize,
    spec: u32,
) {
    debug_assert!(ri < pseudo_by_rule.len() && ri < pseudo_unsorted.len() && pslot < 2);
    // SAFETY: `ri` came from a cached exemplar recorded earlier in this pass
    // after `prepare_rule_slots` sized both slices identically.
    let vec = unsafe {
        pseudo_by_rule
            .get_unchecked_mut(ri)
            .get_unchecked_mut(pslot)
    };
    debug_assert!(!vec.is_empty());
    // SAFETY: exemplar already pushed at least one entry into `vec`.
    let last_idx = unsafe { vec.get_unchecked(vec.len() - 1).0 };
    if last_idx > node_idx {
        // SAFETY: `ri < pseudo_unsorted.len()` and `pslot < 2`.
        unsafe {
            *pseudo_unsorted
                .get_unchecked_mut(ri)
                .get_unchecked_mut(pslot) = true;
        }
    }
    vec.push((node_idx, spec));
}

#[inline]
pub(super) fn insert_hit_vec(
    map: &mut HashMap<usize, Vec<(usize, u32)>>,
    ri: usize,
    v: Vec<(usize, u32)>,
) {
    if let Some(existing) = map.get_mut(&ri) {
        existing.extend(v);
        existing.sort_unstable_by_key(|&(i, _)| i);
    } else {
        map.insert(ri, v);
    }
}

#[inline]
pub(super) fn insert_pseudo_vec(
    map: &mut HashMap<usize, [Vec<(usize, u32)>; 2]>,
    ri: usize,
    v: [Vec<(usize, u32)>; 2],
) {
    if let Some(existing) = map.get_mut(&ri) {
        for (slot, part) in v.into_iter().enumerate() {
            if !part.is_empty() {
                existing[slot].extend(part);
                existing[slot].sort_unstable_by_key(|&(i, _)| i);
            }
        }
    } else {
        map.insert(ri, v);
    }
}

pub(super) fn matched_selector_specificity_fast(
    selectors: &[Selector<DitingSelector>],
    hashes: &[SelectorBloomFilter],
    fast_anc: AncBlooms,
    active_state: u8,
    element: DomElement<'_>,
    context: &mut MatchingContext<DitingSelector>,
    in_shadow_from_outer_doc: bool,
) -> Option<u32> {
    let mut best: Option<u32> = None;
    for (selector, bloom) in selectors.iter().zip(hashes.iter()) {
        if in_shadow_from_outer_doc && !bloom.has_part {
            continue;
        }
        if (bloom.req_state_mask & !active_state) != 0 {
            continue;
        }
        let spec = bloom.specificity;
        if best.is_some_and(|b| spec <= b) {
            continue;
        }
        if !fast_anc.matches(bloom.fast_mask, bloom.parent_mask, bloom.gp_mask) {
            continue;
        }
        if !bloom.any_anc_hashes.is_empty()
            && let Some(bf) = context.bloom_filter
            && !bloom
                .any_anc_hashes
                .iter()
                .any(|&h| bf.might_contain_hash(h))
        {
            continue;
        }
        let anc_opt = (!bloom.crosses_shadow).then_some(&bloom.ancestor);
        if diting_selectors::matching::matches_selector(selector, 0, anc_opt, element, context) {
            best = Some(spec);
        }
    }
    best
}

/// CSS Selectors §16: a comma-separated selector list carries the highest
/// specificity among the sub-selectors that actually matched `element`, NEVER
/// the specificity of an unrelated sibling selector in the same list.
pub(in crate::selector) fn matched_selector_specificity(
    selector_list: &SelectorList<DitingSelector>,
    hashes: &[SelectorBloomFilter],
    element: DomElement<'_>,
    context: &mut MatchingContext<DitingSelector>,
    in_shadow_from_outer_doc: bool,
) -> Option<u32> {
    let mut best: Option<u32> = None;
    for (selector, bloom) in selector_list.slice().iter().zip(hashes.iter()) {
        if in_shadow_from_outer_doc && !bloom.has_part {
            continue;
        }
        let spec = bloom.specificity;
        if best.is_some_and(|b| spec <= b) {
            continue;
        }
        if !bloom.any_anc_hashes.is_empty()
            && let Some(bf) = context.bloom_filter
            && !bloom
                .any_anc_hashes
                .iter()
                .any(|&h| bf.might_contain_hash(h))
        {
            continue;
        }
        let anc_opt = (!bloom.crosses_shadow).then_some(&bloom.ancestor);
        if diting_selectors::matching::matches_selector(selector, 0, anc_opt, element, context) {
            best = Some(spec);
        }
    }
    best
}

pub(super) fn is_in_shadow_tree(
    inner: &crate::tree::DomTreeInner,
    node: crate::tree::NodeId,
) -> bool {
    let mut cur = node;
    for _ in 0..=inner.nodes.len() {
        let Some(n) = inner.nodes.get(cur.index()).and_then(|n| n.as_ref()) else {
            return false;
        };
        match n.parent {
            Some(p) => cur = p,
            None => return inner.shadow_roots.contains_key(&cur),
        }
    }
    false
}

/// O(1) amortized outer-shadow check for `n.parent` using a 1-entry parent cache
/// plus single-hop child->parent propagation (since `ShadowRoot` nodes always
/// have `parent == None`).
#[inline(always)]
pub(super) fn parent_in_shadow_tree_cached(
    inner: &crate::tree::DomTreeInner,
    nodes: &[Option<crate::tree::Node>],
    slot_cap: usize,
    parent: Option<crate::tree::NodeId>,
    last_shadow_parent: &mut Option<(crate::tree::NodeId, bool)>,
) -> bool {
    match parent {
        None => false,
        Some(p) if p == inner.document => false,
        Some(p) => match *last_shadow_parent {
            Some((lp, cached)) if lp == p => cached,
            Some((lp, cached))
                if p.index() < slot_cap
                    // SAFETY: `p.index() < slot_cap <= nodes.len()`.
                    && unsafe { nodes.get_unchecked(p.index()) }
                        .as_ref()
                        .is_some_and(|pn| pn.parent == Some(lp)) =>
            {
                *last_shadow_parent = Some((p, cached));
                cached
            }
            _ => {
                let res = is_in_shadow_tree(inner, p);
                *last_shadow_parent = Some((p, res));
                res
            }
        },
    }
}
