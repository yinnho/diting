//! Main-document incremental rule re-probing and zone builders for [`super`].
//!
//! Split out of `match_index.rs` to keep `match_index.rs` well below the
//! 1,500-line god-file cap (ARCHITECTURE.md §6 P2).

use std::collections::HashMap;

use rustc_hash::FxHashSet;

use super::super::dirty::{
    MatchDirty, emit_scoped_hit_adds, extend_rule_match_sets, partition_anchored_state_rules,
};
use super::fast_match::{STATE_ACTIVE, STATE_FOCUS, STATE_HOVER, active_tree_state};
use super::invalidation::{self, InvalidationSet};
use super::probe::{RuleIndex, RuleMatchSets, SubBucketsCache, probe_rule_subset};
use crate::tree::{DomTree, NodeId};

#[derive(Clone, Copy)]
pub(super) enum ZoneMask<'a> {
    Dense(&'a [bool]),
    Sparse(&'a FxHashSet<usize>),
}

impl ZoneMask<'_> {
    #[inline]
    fn contains(self, i: usize) -> bool {
        match self {
            Self::Dense(v) => i < v.len() && v[i],
            Self::Sparse(s) => s.contains(&i),
        }
    }
}

/// How far a zone reaches below its anchors — the per-rule choice is the whole
/// point of the side split.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum ZoneReach {
    /// The anchors only: a subject-side dep flip lands on the written element itself.
    Anchors,
    /// Anchor plus its children: sibling-position rules (`:first-child`, `.a + .b` subjects).
    Children,
    /// Anchor plus its subtree: descendant-side deps and sibling rules continuing downward.
    Subtree,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn reprobe_rules<F>(
    tree: &DomTree,
    cache_index: &RuleIndex,
    sub_cache: &mut SubBucketsCache,
    sets: &mut RuleMatchSets,
    rules: &[usize],
    document_wide: bool,
    zone_seen: ZoneMask<'_>,
    zone_ids: &[NodeId],
    isolate_outer_shadow: bool,
    emit_scoped: bool,
    on_patch: &mut F,
) where
    F: FnMut(u8, &[usize], &[usize], &[(usize, usize, u32)]),
{
    if rules.is_empty() || (!document_wide && zone_ids.is_empty()) {
        return;
    }
    if document_wide {
        type WideSnap = (usize, Vec<(usize, u32)>, [Vec<(usize, u32)>; 2]);
        let active_state = active_tree_state(tree);
        let mut live_req: Vec<(usize, u8)> = Vec::with_capacity(rules.len());
        let mut old_snaps: Vec<WideSnap> = Vec::new();
        if emit_scoped {
            old_snaps.reserve(rules.len());
        }
        for &r in rules {
            let old_n = sets.hits.remove(&r);
            let old_p = sets.pseudo_hits.remove(&r);
            let leader = cache_index.leader_of(r);
            let req_state = cache_index
                .rule_hashes
                .get(leader)
                .map_or(0, |rh| rh.rule_req_state);
            if (req_state & !active_state) != 0 {
                if emit_scoped && (old_n.is_some() || old_p.is_some()) {
                    let on = old_n.unwrap_or_default();
                    let [op0, op1] = old_p.unwrap_or_default();
                    invalidation::emit_wide_rule_diff(r, &on, &[], &op0, &[], &op1, &[], on_patch);
                }
                continue;
            }
            if emit_scoped {
                old_snaps.push((r, old_n.unwrap_or_default(), old_p.unwrap_or_default()));
            }
            let mut req_kinds = 0u8;
            if (req_state & STATE_FOCUS) != 0 {
                req_kinds |= MatchDirty::STATE_KIND_FOCUS;
            }
            if (req_state & STATE_ACTIVE) != 0 {
                req_kinds |= MatchDirty::STATE_KIND_ACTIVE;
            }
            if (req_state & STATE_HOVER) != 0 {
                req_kinds |= MatchDirty::STATE_KIND_HOVER;
            }
            live_req.push((r, req_kinds));
        }
        let budget = tree.node_slot_count().max(64) / 4;
        let (anchored, rem_wide) = partition_anchored_state_rules(
            tree,
            &live_req,
            &cache_index.rules,
            None,
            false,
            budget,
        );
        for (bucket_rules, cands) in anchored {
            if cands.is_empty() {
                continue;
            }
            let mut sh = HashMap::new();
            let mut sp = HashMap::new();
            probe_rule_subset(
                tree,
                cache_index,
                sub_cache,
                &bucket_rules,
                &cands,
                isolate_outer_shadow,
                &mut sh,
                &mut sp,
            );
            extend_rule_match_sets(sets, sh, sp);
        }
        if !rem_wide.is_empty() {
            let mut sub_hits = HashMap::new();
            let mut sub_pseudo = HashMap::new();
            let sub = sub_cache.get_or_build(cache_index, &rem_wide);
            let probe_ids = if isolate_outer_shadow && !sub.has_part_rules {
                tree.descendants(tree.document())
            } else {
                tree.match_probe_all_ids()
            };
            tree.probe_elements_into_view(
                &sub.as_probe(cache_index),
                probe_ids,
                isolate_outer_shadow,
                None,
                &mut sub_hits,
                &mut sub_pseudo,
            );
            extend_rule_match_sets(sets, sub_hits, sub_pseudo);
        }
        if emit_scoped {
            for (r, old_n, [old_p0, old_p1]) in old_snaps {
                let new_n = sets.hits.get(&r).map_or(&[][..], Vec::as_slice);
                let (new_p0, new_p1) = match sets.pseudo_hits.get(&r) {
                    Some([a, b]) => (a.as_slice(), b.as_slice()),
                    None => (&[][..], &[][..]),
                };
                invalidation::emit_wide_rule_diff(
                    r, &old_n, new_n, &old_p0, new_p0, &old_p1, new_p1, on_patch,
                );
            }
        }
        return;
    }
    let mut purged_slots: Vec<usize> = Vec::new();
    // Outside the zone the affected rules' hits cannot have moved (that is the
    // zone invariant) — keep them; inside, purge and re-probe.
    let mut in_zone = |v: &mut Vec<(usize, u32)>| {
        v.retain(|&(i, _)| {
            if zone_seen.contains(i) {
                if emit_scoped {
                    purged_slots.push(i);
                }
                false
            } else {
                true
            }
        });
    };
    for r in rules {
        if let Some(v) = sets.hits.get_mut(r) {
            in_zone(v);
        }
        if let Some(s) = sets.pseudo_hits.get_mut(r) {
            for v in s.iter_mut() {
                in_zone(v);
            }
        }
    }
    if emit_scoped && !purged_slots.is_empty() {
        purged_slots.sort_unstable();
        purged_slots.dedup();
        on_patch(1, rules, &purged_slots, &[]);
    }
    let mut sub_hits = HashMap::new();
    let mut sub_pseudo = HashMap::new();
    probe_rule_subset(
        tree,
        cache_index,
        sub_cache,
        rules,
        zone_ids,
        isolate_outer_shadow,
        &mut sub_hits,
        &mut sub_pseudo,
    );
    if emit_scoped {
        emit_scoped_hit_adds(&sub_hits, &sub_pseudo, on_patch);
    }
    extend_rule_match_sets(sets, sub_hits, sub_pseudo);
    // A cold build's hit vecs come in document order (the probe walks the tree);
    // the zone merge interleaves survivors with zone-order hits. Sort back.
    for r in rules {
        if let Some(v) = sets.hits.get_mut(r) {
            v.sort_unstable_by_key(|&(i, _)| i);
        }
        if let Some(s) = sets.pseudo_hits.get_mut(r) {
            for v in s.iter_mut() {
                v.sort_unstable_by_key(|&(i, _)| i);
            }
        }
    }
}

pub(super) fn build_zone(
    tree: &DomTree,
    anchors: &FxHashSet<NodeId>,
    always_include: &FxHashSet<NodeId>,
    inv_filter: Option<&InvalidationSet>,
    slots: usize,
    reach: ZoneReach,
) -> Option<(Vec<bool>, Vec<NodeId>)> {
    // The demotion gate is ids.len()*4 > slots: walking a huge zone just to
    // demote it afterwards wastes the walk, so the budget comes in here — bail
    // the moment it is crossed.
    let budget = slots / 4;
    let mut seen = vec![false; slots];
    let mut ids = Vec::new();
    let mark = |c: NodeId, seen: &mut Vec<bool>, ids: &mut Vec<NodeId>| {
        if ids.len() > budget {
            return;
        }
        if c.index() < seen.len() && !seen[c.index()] {
            seen[c.index()] = true;
            ids.push(c);
        }
    };
    for &a in anchors {
        // Attachment is inherited downward: a detached anchor's subtree is
        // detached with it, so skip it wholesale — probing it would add hits
        // a cold build (attached-only) never produces, while its stale hits
        // already died in pass 1's purge.
        if !tree.match_probe_attached(a) {
            continue;
        }
        mark(a, &mut seen, &mut ids);
        if ids.len() > budget {
            return None;
        }
        match reach {
            ZoneReach::Anchors => {}
            ZoneReach::Children => {
                let inner = tree.borrow_inner();
                let mut child = inner
                    .nodes
                    .get(a.index())
                    .and_then(Option::as_ref)
                    .and_then(|n| n.first_child);
                let mut steps = 0usize;
                while let Some(c) = child {
                    steps += 1;
                    if steps > slots {
                        break;
                    }
                    mark(c, &mut seen, &mut ids);
                    if ids.len() > budget {
                        return None;
                    }
                    child = inner
                        .nodes
                        .get(c.index())
                        .and_then(Option::as_ref)
                        .and_then(|n| n.next_sibling);
                }
            }
            ZoneReach::Subtree => {
                let inner = tree.borrow_inner();
                let mut stack: Vec<NodeId> = Vec::with_capacity(32);
                let mut child = inner
                    .nodes
                    .get(a.index())
                    .and_then(Option::as_ref)
                    .and_then(|n| n.last_child);
                let mut steps = 0usize;
                while let Some(c) = child {
                    steps += 1;
                    if steps > slots {
                        break;
                    }
                    stack.push(c);
                    child = inner
                        .nodes
                        .get(c.index())
                        .and_then(Option::as_ref)
                        .and_then(|n| n.prev_sibling);
                }
                let mut visited = 0usize;
                while let Some(d) = stack.pop() {
                    visited += 1;
                    if visited > slots {
                        break;
                    }
                    let Some(dn) = inner.nodes.get(d.index()).and_then(Option::as_ref) else {
                        continue;
                    };
                    let include = match inv_filter {
                        Some(inv) => always_include.contains(&d) || inv.matches_node(dn),
                        None => true,
                    };
                    if include {
                        mark(d, &mut seen, &mut ids);
                        if ids.len() > budget {
                            return None;
                        }
                    }
                    let mut c = dn.last_child;
                    let mut csteps = 0usize;
                    while let Some(cid) = c {
                        csteps += 1;
                        if csteps > slots {
                            break;
                        }
                        stack.push(cid);
                        c = inner
                            .nodes
                            .get(cid.index())
                            .and_then(Option::as_ref)
                            .and_then(|n| n.prev_sibling);
                    }
                }
            }
        }
    }
    Some((seen, ids))
}
