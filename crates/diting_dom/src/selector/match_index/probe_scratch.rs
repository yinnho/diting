//! Thread-local scratch buffers and hit-map recording/compaction helpers
//! for [`super`] (`probe.rs`).
//!
//! Split out of `probe.rs` to keep `probe.rs` well under the 1,500-line
//! god-file cap (ARCHITECTURE.md §6 P2).

use std::cell::RefCell;
use std::collections::HashMap;

use super::super::super::bloom::AncestorBloom;
use super::super::invalidation::FastAncestorBloom;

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
