//! Thread-local scratch buffers and hit-map recording/compaction helpers
//! for [`super`] (`probe.rs`).
//!
//! Split out of `probe.rs` to keep `probe.rs` well under the 1,500-line
//! god-file cap (ARCHITECTURE.md §6 P2).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use diting_selectors::context::QuirksMode;
use diting_selectors::matching::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags,
};
use diting_selectors::parser::{Selector, SelectorList};
use rustc_hash::FxHashMap;

use super::super::super::bloom::AncestorBloom;
use super::super::super::rule_compile::CompiledRule;
use super::super::super::{DitingSelector, DomElement};
use super::super::fast_match::{ProbeLangCache, ProbeLiveState};
use super::super::invalidation::{AncBlooms, Bloom128, FastAncestorBloom, SelectorBloomFilter};
use super::RuleMatchSets;
use super::sibling_share::SiblingShareCache;
use crate::tree::{DomTree, DomTreeInner, NodeId};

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
    pub(super) candidates: Vec<u32>,
    pub(super) gated_hits: Vec<u32>,
    pub(super) seen_gen: Vec<u32>,
    pub(super) seen_epoch: u32,
    pub(super) hits_by_rule: Vec<Vec<(usize, u32)>>,
    pub(super) hits_unsorted: Vec<bool>,
    pub(super) touched_hits: Vec<usize>,
    pub(super) pseudo_by_rule: Vec<[Vec<(usize, u32)>; 2]>,
    pub(super) pseudo_unsorted: Vec<[bool; 2]>,
    pub(super) touched_pseudo: Vec<usize>,
    pub(super) sibling_share: SiblingShareCache,
    pub(super) live_state: ProbeLiveState,
    pub(super) lang_cache: ProbeLangCache,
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
            live_state: ProbeLiveState::default(),
            lang_cache: ProbeLangCache::new(),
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
            if s.hits_by_rule.len() > 16_384 {
                s.hits_by_rule.truncate(16_384);
                s.hits_by_rule.shrink_to_fit();
                s.hits_unsorted.truncate(16_384);
                s.hits_unsorted.shrink_to_fit();
                s.pseudo_by_rule.truncate(16_384);
                s.pseudo_by_rule.shrink_to_fit();
                s.pseudo_unsorted.truncate(16_384);
                s.pseudo_unsorted.shrink_to_fit();
                s.seen_gen.truncate(16_384);
                s.seen_gen.shrink_to_fit();
            }
            s.gated_hits.clear();
            s.fast_anc_bloom.clear();
            s.anc_bloom.clear();
            s.sibling_share.shrink_on_drop();
            s.live_state.clear();
            s.lang_cache.clear_on_drop();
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

/// Cold out-of-line general Servo selector matcher extracted from
/// `probe_elements_into_view_recording` so the hot fast-eval candidate loop
/// keeps minimal stack pressure and I-cache footprint.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn eval_fallback_general(
    tree: &DomTree,
    inner: &DomTreeInner,
    desc_id: NodeId,
    rules: &[CompiledRule],
    ri: usize,
    list_kind: u8,
    blooms: &[SelectorBloomFilter],
    common_mask: Bloom128,
    common_parent: Bloom128,
    common_gp: Bloom128,
    needs_servo_bloom: bool,
    common_state_mask: u8,
    elem_state: u8,
    recording: bool,
    in_shadow_from_outer_doc: bool,
    parent_elem: Option<NodeId>,
    quirks_mode: QuirksMode,
    elem_static_candidate: &mut bool,
    fast_anc_bloom: &mut FastAncestorBloom,
    fast_anc_opt: &mut Option<AncBlooms>,
    anc_bloom: &mut AncestorBloom,
    servo_bloom_parent: &mut Option<Option<NodeId>>,
    servo_synced_for_elem: &mut bool,
    caches: &mut diting_selectors::context::SelectorCaches,
    used_selector_caches: &mut bool,
) -> Option<u32> {
    if !recording && (common_state_mask & !elem_state) != 0 {
        return None;
    }
    let fa = if let Some(fa) = *fast_anc_opt {
        fa
    } else {
        let fa = fast_anc_bloom.sync_to_parent_blooms(inner, parent_elem);
        *fast_anc_opt = Some(fa);
        fa
    };
    if !fa.matches(common_mask, common_parent, common_gp) {
        return None;
    }
    let list = match list_kind {
        0 => rules[ri].plain.as_ref(),
        1 => rules[ri].routing.as_ref().and_then(|rt| rt.before.as_ref()),
        _ => rules[ri].routing.as_ref().and_then(|rt| rt.after.as_ref()),
    }?;
    let start_idx = if blooms.len() == 1 {
        if in_shadow_from_outer_doc && !blooms[0].has_part {
            return None;
        }
        if recording {
            *elem_static_candidate = true;
            if (common_state_mask & !elem_state) != 0 {
                return None;
            }
        }
        0
    } else {
        let mut any_static = false;
        let mut first_live: Option<usize> = None;
        for (bi, b) in blooms.iter().enumerate() {
            if in_shadow_from_outer_doc && !b.has_part {
                continue;
            }
            if !fa.matches(b.fast_mask, b.parent_mask, b.gp_mask) {
                continue;
            }
            any_static = true;
            if (b.req_state_mask & !elem_state) == 0 {
                first_live = Some(bi);
                break;
            }
        }
        if recording && any_static {
            *elem_static_candidate = true;
        }
        first_live?
    };
    let bloom_ref = if needs_servo_bloom {
        if !*servo_synced_for_elem {
            if *servo_bloom_parent != Some(parent_elem) {
                anc_bloom.sync_to_parent_inner(inner, parent_elem);
                *servo_bloom_parent = Some(parent_elem);
            }
            *servo_synced_for_elem = true;
        }
        Some(anc_bloom.filter())
    } else {
        None
    };
    *used_selector_caches = true;
    let element = DomElement::new(tree, desc_id);
    let mut context = MatchingContext::new(
        MatchingMode::Normal,
        bloom_ref,
        caches,
        quirks_mode,
        NeedsSelectorFlags::No,
        MatchingForInvalidation::No,
    );
    let slice = list.slice();
    if slice.len() == 1 {
        let bloom = &blooms[0];
        if !bloom.any_anc_hashes.is_empty()
            && let Some(bf) = context.bloom_filter
            && !bloom
                .any_anc_hashes
                .iter()
                .any(|&h| bf.might_contain_hash(h))
        {
            return None;
        }
        let anc_opt = (!bloom.crosses_shadow).then_some(&bloom.ancestor);
        diting_selectors::matching::matches_selector(&slice[0], 0, anc_opt, element, &mut context)
            .then_some(bloom.specificity)
    } else {
        matched_selector_specificity_fast(
            &slice[start_idx..],
            &blooms[start_idx..],
            fa,
            elem_state,
            element,
            &mut context,
            in_shadow_from_outer_doc,
        )
    }
}

/// Move carried rule hit sets from `old_sets` into remapped `(hits, pseudo_hits)`
/// without cloning when `old_sets` is uniquely owned (`Arc::try_unwrap`), and
/// return the list of newly-added rule indices that require probing.
#[allow(clippy::type_complexity)]
pub(in crate::selector::match_index) fn remap_carried_sets(
    old_sets: Arc<RuleMatchSets>,
    old_pos: &HashMap<(u64, u64), usize>,
    new_hashes: &[(u64, u64)],
    skip_probe: bool,
) -> (
    HashMap<usize, Vec<(usize, u32)>>,
    HashMap<usize, [Vec<(usize, u32)>; 2]>,
    Vec<usize>,
) {
    let mut fresh: Vec<usize> = Vec::new();
    if skip_probe {
        for (j, h) in new_hashes.iter().enumerate() {
            if !old_pos.contains_key(h) {
                fresh.push(j);
            }
        }
        return (HashMap::new(), HashMap::new(), fresh);
    }
    match Arc::try_unwrap(old_sets) {
        Ok(mut owned) => {
            let mut hits = HashMap::with_capacity(owned.hits.len());
            let mut pseudo_hits = HashMap::with_capacity(owned.pseudo_hits.len());
            let mut moved_hit: FxHashMap<usize, usize> = FxHashMap::default();
            let mut moved_pseudo: FxHashMap<usize, usize> = FxHashMap::default();
            for (j, h) in new_hashes.iter().enumerate() {
                match old_pos.get(h) {
                    Some(&i) => {
                        if let Some(v) = owned.hits.remove(&i) {
                            hits.insert(j, v);
                            moved_hit.insert(i, j);
                        } else if let Some(&prev_j) = moved_hit.get(&i)
                            && let Some(v) = hits.get(&prev_j)
                        {
                            let cloned = v.clone();
                            hits.insert(j, cloned);
                        }
                        if let Some(p) = owned.pseudo_hits.remove(&i) {
                            pseudo_hits.insert(j, p);
                            moved_pseudo.insert(i, j);
                        } else if let Some(&prev_j) = moved_pseudo.get(&i)
                            && let Some(p) = pseudo_hits.get(&prev_j)
                        {
                            let cloned = p.clone();
                            pseudo_hits.insert(j, cloned);
                        }
                    }
                    None => fresh.push(j),
                }
            }
            (hits, pseudo_hits, fresh)
        }
        Err(shared) => {
            let mut hits = HashMap::with_capacity(shared.hits.len());
            let mut pseudo_hits = HashMap::with_capacity(shared.pseudo_hits.len());
            for (j, h) in new_hashes.iter().enumerate() {
                match old_pos.get(h) {
                    Some(&i) => {
                        if let Some(v) = shared.hits.get(&i) {
                            hits.insert(j, v.clone());
                        }
                        if let Some(p) = shared.pseudo_hits.get(&i) {
                            pseudo_hits.insert(j, p.clone());
                        }
                    }
                    None => fresh.push(j),
                }
            }
            (hits, pseudo_hits, fresh)
        }
    }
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

/// True iff every selector list in `rh` (`plain`, `::before`, `::after`) is
/// provably rejected by the ancestor Bloom filter `fa` alone. Since `fa` is
/// identical across all direct siblings and all structurally equivalent
/// cousins, a Bloom-rejected rule cannot match the exemplar or any sharing
/// sibling/cousin and therefore cannot contribute hazards to `entry_haz`.
#[inline]
pub(super) fn rule_bloom_rejected(rh: &super::RuleAncestorHashes, fa: super::AncBlooms) -> bool {
    #[inline]
    fn list_rejected(
        blooms: &[super::SelectorBloomFilter],
        common: super::Bloom128,
        parent: super::Bloom128,
        gp: super::Bloom128,
        fa: super::AncBlooms,
    ) -> bool {
        if blooms.is_empty() {
            return true;
        }
        if !fa.matches(common, parent, gp) {
            return true;
        }
        blooms
            .iter()
            .all(|b| !fa.matches(b.fast_mask, b.parent_mask, b.gp_mask))
    }
    if !list_rejected(
        &rh.plain,
        rh.plain_common_mask,
        rh.plain_parent_mask,
        rh.plain_gp_mask,
        fa,
    ) {
        return false;
    }
    if let Some(pp) = rh.pseudo_plans.as_deref()
        && (!list_rejected(
            &rh.before,
            pp.before_common_mask,
            pp.before_parent_mask,
            pp.before_gp_mask,
            fa,
        ) || !list_rejected(
            &rh.after,
            pp.after_common_mask,
            pp.after_parent_mask,
            pp.after_gp_mask,
            fa,
        ))
    {
        return false;
    }
    true
}

pub(super) fn wide_cache_attr_touched(
    deps: &super::RuleDepTables,
    wc_rules: &[usize],
    dirty: &super::MatchDirty,
) -> (bool, bool) {
    let mut subj = false;
    let mut desc = false;
    let scan = |map: &HashMap<Box<str>, Box<[u32]>>, keys: &[String], flag: &mut bool| {
        if *flag || map.is_empty() || keys.is_empty() {
            return;
        }
        for k in keys {
            if let Some(list) = map.get(k.as_str())
                && list
                    .iter()
                    .any(|&r| wc_rules.binary_search(&(r as usize)).is_ok())
            {
                *flag = true;
                return;
            }
        }
    };
    scan(&deps.dep_class_desc, &dirty.classes, &mut desc);
    scan(&deps.dep_id_desc, &dirty.ids, &mut desc);
    scan(&deps.dep_attr_desc, &dirty.attrs, &mut desc);
    if desc {
        return (true, true);
    }
    scan(&deps.dep_class, &dirty.classes, &mut subj);
    scan(&deps.dep_id, &dirty.ids, &mut subj);
    scan(&deps.dep_attr, &dirty.attrs, &mut subj);
    (subj, false)
}
