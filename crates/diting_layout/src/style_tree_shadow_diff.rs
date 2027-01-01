//! Shadow-range bucket diffing, nested-host specificity tagging, and
//! interaction/flag-scanning helpers for [`super::StyleTree::recalc_incremental_shadow_scoped`].
//!
//! Split out of `style_tree_shadow_inc.rs` to keep both modules cohesive and
//! well below the 1,500-line god-file cap.

use std::hash::{Hash as _, Hasher as _};

use diting_css::ParsedRule;
use diting_dom::DomReadView;
use diting_dom::selector::RuleMatchSets;
use diting_dom::tree::{
    DIRTY_MATCH_DESCENDANT, DIRTY_MATCH_SELF, DIRTY_STYLE_DESCENDANT, DIRTY_STYLE_SELF,
    DIRTY_STYLE_SUBTREE, DomTree, Node, NodeId,
};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};

use crate::style_memo::CachedNodeBuckets;
use crate::style_tree::SharedStyleMap;
use crate::style_tree_full::CompactRuleMap;
use crate::style_tree_meta::StyleMetaTable;

pub(super) type ShadowGroupId = (u64, u16);

pub(super) type ShadowSlotSnap = (
    usize,
    Vec<(usize, u32)>,
    Vec<(usize, u32)>,
    Vec<(usize, u32)>,
);

pub(super) struct PendingShadowDiff {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) old_snap: Vec<ShadowSlotSnap>,
    pub(super) new_slots: Vec<usize>,
}

pub(super) fn snapshot_shadow_range(
    buckets: &CachedNodeBuckets,
    slots: &[usize],
    start: usize,
    end: usize,
) -> Vec<ShadowSlotSnap> {
    let mut out = Vec::with_capacity(slots.len());
    for &s in slots {
        let norm: Vec<(usize, u32)> = buckets
            .get_normal(s)
            .iter()
            .copied()
            .filter(|&(ri, _)| ri >= start && ri < end)
            .collect();
        let bef: Vec<(usize, u32)> = buckets
            .get_pseudo(0, s)
            .iter()
            .copied()
            .filter(|&(ri, _)| ri >= start && ri < end)
            .collect();
        let aft: Vec<(usize, u32)> = buckets
            .get_pseudo(1, s)
            .iter()
            .copied()
            .filter(|&(ri, _)| ri >= start && ri < end)
            .collect();
        out.push((s, norm, bef, aft));
    }
    out
}

#[inline]
fn slot_shadow_range_changed(
    buckets: &CachedNodeBuckets,
    slot: usize,
    old_n: &[(usize, u32)],
    old_b: &[(usize, u32)],
    old_a: &[(usize, u32)],
    start: usize,
    end: usize,
) -> bool {
    !old_n.iter().copied().eq(buckets
        .get_normal(slot)
        .iter()
        .copied()
        .filter(|&(ri, _)| ri >= start && ri < end))
        || !old_b.iter().copied().eq(buckets
            .get_pseudo(0, slot)
            .iter()
            .copied()
            .filter(|&(ri, _)| ri >= start && ri < end))
        || !old_a.iter().copied().eq(buckets
            .get_pseudo(1, slot)
            .iter()
            .copied()
            .filter(|&(ri, _)| ri >= start && ri < end))
}

pub(super) fn flush_pending_shadow_diffs(
    buckets: &CachedNodeBuckets,
    diffs: &[PendingShadowDiff],
    patch_touched_slots: &mut Vec<usize>,
) {
    for d in diffs {
        let mut oi = 0usize;
        let mut ni = 0usize;
        while oi < d.old_snap.len() && ni < d.new_slots.len() {
            let os = d.old_snap[oi].0;
            let ns = d.new_slots[ni];
            if os < ns {
                let (_, ref on, ref ob, ref oa) = d.old_snap[oi];
                if !on.is_empty() || !ob.is_empty() || !oa.is_empty() {
                    patch_touched_slots.push(os);
                }
                oi += 1;
            } else if ns < os {
                patch_touched_slots.push(ns);
                ni += 1;
            } else {
                let (_, ref on, ref ob, ref oa) = d.old_snap[oi];
                if slot_shadow_range_changed(buckets, os, on, ob, oa, d.start, d.end) {
                    patch_touched_slots.push(os);
                }
                oi += 1;
                ni += 1;
            }
        }
        while oi < d.old_snap.len() {
            let (os, ref on, ref ob, ref oa) = d.old_snap[oi];
            if !on.is_empty() || !ob.is_empty() || !oa.is_empty() {
                patch_touched_slots.push(os);
            }
            oi += 1;
        }
        while ni < d.new_slots.len() {
            patch_touched_slots.push(d.new_slots[ni]);
            ni += 1;
        }
    }
}

pub(super) fn update_matched_slots_subset(
    matched: &mut Vec<usize>,
    probed_slots: &[usize],
    new_hit_slots: &[usize],
) {
    if !probed_slots.is_empty() {
        matched.retain(|s| probed_slots.binary_search(s).is_err());
    }
    if !new_hit_slots.is_empty() {
        matched.extend_from_slice(new_hit_slots);
        matched.sort_unstable();
        matched.dedup();
    }
}

/// Collect slots from two sorted `(slot, spec)` hit slices where membership or
/// specificity differs, returning `false` as soon as `changed_slots.len() > cap`.
#[inline]
fn diff_sorted_hit_slices(
    old: &[(usize, u32)],
    new: &[(usize, u32)],
    changed_slots: &mut FxHashSet<usize>,
    cap: usize,
) -> bool {
    if old == new {
        return true;
    }
    let (mut i, mut j) = (0usize, 0usize);
    while i < old.len() && j < new.len() {
        let (os, osp) = old[i];
        let (ns, nsp) = new[j];
        if os == ns {
            if osp != nsp {
                changed_slots.insert(os);
                if changed_slots.len() > cap {
                    return false;
                }
            }
            i += 1;
            j += 1;
        } else if os < ns {
            changed_slots.insert(os);
            if changed_slots.len() > cap {
                return false;
            }
            i += 1;
        } else {
            changed_slots.insert(ns);
            if changed_slots.len() > cap {
                return false;
            }
            j += 1;
        }
    }
    while i < old.len() {
        changed_slots.insert(old[i].0);
        if changed_slots.len() > cap {
            return false;
        }
        i += 1;
    }
    while j < new.len() {
        changed_slots.insert(new[j].0);
        if changed_slots.len() > cap {
            return false;
        }
        j += 1;
    }
    true
}

/// Incrementally recover outer-document buckets `[0..outer_len)` after
/// `rule_match_sets_*_incremental_patched` fell back to `outer_mode == 2`
/// (e.g. `WITHIN-REBUILD(wide-gate)` / `dirty.freed` during heavy shadow-DOM
/// churn in Lit/WebComponents) by diffing `old_sets` against `new_sets`.
///
/// When zero outer slots changed (the 100% common case for shadow-DOM-only
/// mutations), skips all bucket mutations, `CompactRuleMap::build`, and
/// `recalc_shadow_scoped_cold` in microseconds. Returns `false` only if more
/// than `max_outer_patch` outer slots actually changed.
#[allow(clippy::too_many_arguments)]
pub(super) fn diff_and_patch_outer_sets(
    old_sets: &RuleMatchSets,
    new_sets: &RuleMatchSets,
    outer_compact: &CompactRuleMap,
    combined_rules: &[ParsedRule],
    outer_len: usize,
    buckets: &mut CachedNodeBuckets,
    patch_touched_slots: &mut Vec<usize>,
    purged_slots: &mut Vec<usize>,
    outer_host_slots_changed: &mut Vec<usize>,
    max_outer_patch: usize,
) -> bool {
    let mut changed_slots: FxHashSet<usize> = FxHashSet::default();

    for (&ci, old_hits) in &old_sets.hits {
        let new_hits = new_sets.hits.get(&ci).map_or(&[][..], Vec::as_slice);
        if !diff_sorted_hit_slices(old_hits, new_hits, &mut changed_slots, max_outer_patch) {
            return false;
        }
    }
    for (&ci, new_hits) in &new_sets.hits {
        if !old_sets.hits.contains_key(&ci)
            && !diff_sorted_hit_slices(&[], new_hits, &mut changed_slots, max_outer_patch)
        {
            return false;
        }
    }
    for (&ci, [old_b, old_a]) in &old_sets.pseudo_hits {
        let (new_b, new_a) = match new_sets.pseudo_hits.get(&ci) {
            Some([nb, na]) => (nb.as_slice(), na.as_slice()),
            None => (&[][..], &[][..]),
        };
        if !diff_sorted_hit_slices(old_b, new_b, &mut changed_slots, max_outer_patch)
            || !diff_sorted_hit_slices(old_a, new_a, &mut changed_slots, max_outer_patch)
        {
            return false;
        }
    }
    for (&ci, [new_b, new_a]) in &new_sets.pseudo_hits {
        if !old_sets.pseudo_hits.contains_key(&ci)
            && (!diff_sorted_hit_slices(&[], new_b, &mut changed_slots, max_outer_patch)
                || !diff_sorted_hit_slices(&[], new_a, &mut changed_slots, max_outer_patch))
        {
            return false;
        }
    }

    if changed_slots.is_empty() {
        return true;
    }

    let mut slots: Vec<usize> = changed_slots.iter().copied().collect();
    slots.sort_unstable();
    buckets.purge_rule_range(&slots, 0, outer_len);

    let mut norm_triples: Vec<(usize, usize, u32)> = Vec::new();
    let mut bef_triples: Vec<(usize, usize, u32)> = Vec::new();
    let mut aft_triples: Vec<(usize, usize, u32)> = Vec::new();

    for (&ci, hits) in &new_sets.hits {
        if slots.len().saturating_mul(8) < hits.len() {
            for &s in &slots {
                if let Ok(idx) = hits.binary_search_by_key(&s, |&(hs, _)| hs) {
                    norm_triples.push((s, ci, hits[idx].1));
                }
            }
        } else {
            for &(s, spec) in hits {
                if changed_slots.contains(&s) {
                    norm_triples.push((s, ci, spec));
                }
            }
        }
    }
    for (&ci, [b_hits, a_hits]) in &new_sets.pseudo_hits {
        if slots.len().saturating_mul(8) < b_hits.len() {
            for &s in &slots {
                if let Ok(idx) = b_hits.binary_search_by_key(&s, |&(hs, _)| hs) {
                    bef_triples.push((s, ci, b_hits[idx].1));
                }
            }
        } else {
            for &(s, spec) in b_hits {
                if changed_slots.contains(&s) {
                    bef_triples.push((s, ci, spec));
                }
            }
        }
        if slots.len().saturating_mul(8) < a_hits.len() {
            for &s in &slots {
                if let Ok(idx) = a_hits.binary_search_by_key(&s, |&(hs, _)| hs) {
                    aft_triples.push((s, ci, a_hits[idx].1));
                }
            }
        } else {
            for &(s, spec) in a_hits {
                if changed_slots.contains(&s) {
                    aft_triples.push((s, ci, spec));
                }
            }
        }
    }

    if !norm_triples.is_empty() {
        buckets.apply_patch_op_mapped(2, &[], &[], &norm_triples, combined_rules, outer_compact);
    }
    if !bef_triples.is_empty() {
        buckets.apply_patch_op_mapped(3, &[], &[], &bef_triples, combined_rules, outer_compact);
    }
    if !aft_triples.is_empty() {
        buckets.apply_patch_op_mapped(4, &[], &[], &aft_triples, combined_rules, outer_compact);
    }
    purged_slots.extend_from_slice(&slots);
    patch_touched_slots.extend_from_slice(&slots);
    outer_host_slots_changed.extend_from_slice(&slots);
    true
}

/// True iff any light-DOM node under `root_anchor` (NEVER descending into
/// shadow roots!) carries `DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE`.
///
/// Runs in O(dirty light nodes) — ~3 hops when all mutations occurred inside
/// shadow trees.
pub(super) fn has_dirty_light_dom_self(tree: &DomTree, root_anchor: NodeId) -> bool {
    let view = tree.read_view();
    let self_mask = DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE;
    let check_mask = self_mask | DIRTY_STYLE_DESCENDANT;
    if (view.dirty_bits(root_anchor) & check_mask) == 0 {
        return false;
    }
    let cap = view.node_slot_count().saturating_add(16);
    let mut stack = vec![root_anchor];
    let mut steps = 0usize;
    while let Some(id) = stack.pop() {
        steps += 1;
        if steps > cap {
            return true;
        }
        let bits = view.dirty_bits(id);
        if (bits & self_mask) != 0 {
            return true;
        }
        if (bits & DIRTY_STYLE_DESCENDANT) != 0
            && let Some(node) = view.get(id)
        {
            let mut c = node.last_child;
            while let Some(cid) = c {
                if (view.dirty_bits(cid) & check_mask) != 0 {
                    stack.push(cid);
                }
                c = view.get(cid).and_then(|cn| cn.prev_sibling);
            }
        }
    }
    false
}

/// Push arena slots for any styled node in `styles` that is no longer live or
/// no longer attached under `within_root` (used only after `outer_mode == 2`
/// recovery with structural light-DOM edits or after freeing a removed shadow
/// root).
pub(super) fn collect_detached_styled_slots(
    tree: &DomTree,
    within_root: Option<NodeId>,
    styles: &SharedStyleMap,
    out_purged: &mut Vec<usize>,
) {
    let view = tree.read_view();
    let cap = view.node_slot_count().saturating_add(16);
    for &nid in styles.keys() {
        let Some(_) = view.get(nid) else {
            out_purged.push(nid.index());
            continue;
        };
        let attached = match within_root {
            None => view.is_connected(nid),
            Some(root) => {
                let mut cur = Some(nid);
                let mut ok = false;
                for _ in 0..cap {
                    let Some(c) = cur else { break };
                    if c == root {
                        ok = true;
                        break;
                    }
                    cur = view
                        .get(c)
                        .and_then(|n| n.parent)
                        .or_else(|| view.shadow_host(c));
                }
                ok
            }
        };
        if !attached {
            out_purged.push(nid.index());
        }
    }
}

/// Collect slots of any styled node in `styles` whose generation is dead
/// (`view.get(nid).is_none()`), catching unmatched freed nodes inside a freed
/// removed ShadowRoot.
pub(super) fn collect_dead_styled_slots(
    tree: &DomTree,
    styles: &SharedStyleMap,
    out_purged: &mut Vec<usize>,
) {
    let view = tree.read_view();
    for &nid in styles.keys() {
        if view.get(nid).is_none() {
            out_purged.push(nid.index());
        }
    }
}

/// Advance `(idx, end)` to the contiguous subslice of sorted `triples` whose
/// slot equals `slot`.
#[inline]
fn take_slot_triples<'a>(
    triples: &'a [(usize, usize, u32)],
    cursor: &mut usize,
    slot: usize,
) -> &'a [(usize, usize, u32)] {
    while *cursor < triples.len() && triples[*cursor].0 < slot {
        *cursor += 1;
    }
    let start = *cursor;
    while *cursor < triples.len() && triples[*cursor].0 == slot {
        *cursor += 1;
    }
    &triples[start..*cursor]
}

#[inline]
fn bucket_range_eq_triples(
    existing: &[(usize, u32)],
    start: usize,
    end: usize,
    new_triples: &[(usize, usize, u32)],
) -> bool {
    existing
        .iter()
        .copied()
        .filter(|&(ri, _)| ri >= start && ri < end)
        .eq(new_triples.iter().map(|&(_, ri, spec)| (ri, spec)))
}

/// Zero-allocation pre-mutation shadow-root bucket diff: compares sorted new
/// hits against `buckets[start..end)` BEFORE mutating `buckets`, purging and
/// re-inserting ONLY the slots whose shadow rule matches actually changed or
/// disappeared (avoiding 3×N `Vec` snapshots and untouched-slot churn on
/// shadow roots like `ChartPane` in Perf-Dashboard).
#[allow(clippy::too_many_arguments)]
pub(super) fn diff_and_apply_shadow_root_hits(
    tree: &DomTree,
    meta: &StyleMetaTable,
    buckets: &mut CachedNodeBuckets,
    combined_rules: &[ParsedRule],
    start: usize,
    end: usize,
    old_matched: &[usize],
    new_matched: &[usize],
    normal_sorted: &[(usize, usize, u32)],
    before_sorted: &[(usize, usize, u32)],
    after_sorted: &[(usize, usize, u32)],
    purged_slots: &mut Vec<usize>,
    patch_touched_slots: &mut Vec<usize>,
) {
    let mut slots_to_purge: Vec<usize> = Vec::new();
    let mut ins_norm: Vec<(usize, usize, u32)> = Vec::new();
    let mut ins_bef: Vec<(usize, usize, u32)> = Vec::new();
    let mut ins_aft: Vec<(usize, usize, u32)> = Vec::new();

    let (mut oi, mut ni) = (0usize, 0usize);
    let (mut nc, mut bc, mut ac) = (0usize, 0usize, 0usize);
    let view = tree.read_view();

    while oi < old_matched.len() && ni < new_matched.len() {
        let os = old_matched[oi];
        let ns = new_matched[ni];
        if os < ns {
            slots_to_purge.push(os);
            purged_slots.push(os);
            patch_touched_slots.push(os);
            oi += 1;
        } else if ns < os {
            let nt = take_slot_triples(normal_sorted, &mut nc, ns);
            let bt = take_slot_triples(before_sorted, &mut bc, ns);
            let at = take_slot_triples(after_sorted, &mut ac, ns);
            ins_norm.extend_from_slice(nt);
            ins_bef.extend_from_slice(bt);
            ins_aft.extend_from_slice(at);
            patch_touched_slots.push(ns);
            ni += 1;
        } else {
            let nt = take_slot_triples(normal_sorted, &mut nc, ns);
            let bt = take_slot_triples(before_sorted, &mut bc, ns);
            let at = take_slot_triples(after_sorted, &mut ac, ns);
            // Catch slot-reuse aliasing where a freed node was replaced by a
            // new occupant matching the exact same shadow rules.
            if let Some(old_nid) = meta.node_at_slot(os)
                && view.get(old_nid).is_none()
            {
                purged_slots.push(os);
            }
            let same = bucket_range_eq_triples(buckets.get_normal(os), start, end, nt)
                && bucket_range_eq_triples(buckets.get_pseudo(0, os), start, end, bt)
                && bucket_range_eq_triples(buckets.get_pseudo(1, os), start, end, at);
            if !same {
                slots_to_purge.push(os);
                ins_norm.extend_from_slice(nt);
                ins_bef.extend_from_slice(bt);
                ins_aft.extend_from_slice(at);
                patch_touched_slots.push(os);
            }
            oi += 1;
            ni += 1;
        }
    }
    while oi < old_matched.len() {
        let os = old_matched[oi];
        slots_to_purge.push(os);
        purged_slots.push(os);
        patch_touched_slots.push(os);
        oi += 1;
    }
    while ni < new_matched.len() {
        let ns = new_matched[ni];
        let nt = take_slot_triples(normal_sorted, &mut nc, ns);
        let bt = take_slot_triples(before_sorted, &mut bc, ns);
        let at = take_slot_triples(after_sorted, &mut ac, ns);
        ins_norm.extend_from_slice(nt);
        ins_bef.extend_from_slice(bt);
        ins_aft.extend_from_slice(at);
        patch_touched_slots.push(ns);
        ni += 1;
    }
    drop(view);

    if !slots_to_purge.is_empty() {
        buckets.purge_rule_range(&slots_to_purge, start, end);
    }
    if !ins_norm.is_empty() {
        buckets.apply_patch_op(2, &[], &[], &ins_norm, combined_rules);
    }
    if !ins_bef.is_empty() {
        buckets.apply_patch_op(3, &[], &[], &ins_bef, combined_rules);
    }
    if !ins_aft.is_empty() {
        buckets.apply_patch_op(4, &[], &[], &ins_aft, combined_rules);
    }
}

#[inline]
pub(super) fn contains_ascii_ci(hay: &str, needle: &[u8]) -> bool {
    hay.len() >= needle.len()
        && hay
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
}

#[inline]
pub(super) fn slot_has_outer_hit(
    buckets: &CachedNodeBuckets,
    outer_len: usize,
    slot: usize,
) -> bool {
    buckets
        .get_normal(slot)
        .iter()
        .any(|&(ri, _)| ri < outer_len)
        || buckets
            .get_pseudo(0, slot)
            .iter()
            .any(|&(ri, _)| ri < outer_len)
        || buckets
            .get_pseudo(1, slot)
            .iter()
            .any(|&(ri, _)| ri < outer_len)
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn tag_shadow_spec_view(
    view: &DomReadView<'_>,
    rules: &[ParsedRule],
    sr: NodeId,
    abs_ri: usize,
    hi: usize,
    spec: u32,
    nested_host_check: bool,
    outer_has_hit: impl FnOnce() -> bool,
) -> u32 {
    if nested_host_check
        && let Some(nid) = view.live_node_id_at_slot(hi)
        && let Some(inner_sr) = view.shadow_root(nid)
        && !outer_has_hit()
    {
        let sel = rules[abs_ri].selector.as_str();
        if !contains_ascii_ci(sel, b"::slotted")
            && (inner_sr != sr || !contains_ascii_ci(sel, b":host"))
        {
            return spec;
        }
    }
    spec | diting_css::SHADOW_ENCAPSULATED_SPEC_BIT
}

pub(super) fn collect_interaction_shadow_roots(
    tree: &DomTree,
    prev: (
        Option<NodeId>,
        Option<NodeId>,
        Option<NodeId>,
        Option<NodeId>,
    ),
    cur: (
        Option<NodeId>,
        Option<NodeId>,
        Option<NodeId>,
        Option<NodeId>,
    ),
    prev_target: &str,
    cur_target: &str,
) -> FxHashSet<NodeId> {
    let mut dirty_srs = FxHashSet::default();
    let mut seeds: Vec<NodeId> = Vec::new();
    let pairs = [
        (prev.0, cur.0),
        (prev.1, cur.1),
        (prev.2, cur.2),
        (prev.3, cur.3),
    ];
    for (a, b) in pairs {
        if a != b {
            if let Some(id) = a {
                seeds.push(id);
            }
            if let Some(id) = b {
                seeds.push(id);
            }
        }
    }
    if prev_target != cur_target {
        if !prev_target.is_empty()
            && let Some(id) = tree.get_element_by_id(prev_target)
        {
            seeds.push(id);
        }
        if !cur_target.is_empty()
            && let Some(id) = tree.get_element_by_id(cur_target)
        {
            seeds.push(id);
        }
    }
    if seeds.is_empty() {
        return dirty_srs;
    }
    let view = tree.read_view();
    let cap = view.node_slot_count().saturating_add(16);
    for start in seeds {
        let mut cur_id = Some(start);
        for _ in 0..cap {
            let Some(id) = cur_id else { break };
            if let Some(sr) = view.shadow_root(id) {
                dirty_srs.insert(sr);
            }
            if let Some(host) = view.shadow_host(id) {
                dirty_srs.insert(id);
                cur_id = Some(host);
                continue;
            }
            cur_id = view.get(id).and_then(|n| n.parent);
        }
    }
    dirty_srs
}

#[derive(Clone, Copy, Default)]
pub(super) struct ShadowGroupFlags {
    pub(super) has_slotted: bool,
    pub(super) has_slotted_complex: bool,
    pub(super) has_host_context: bool,
    pub(super) has_host_context_complex: bool,
    pub(super) has_host_has: bool,
    pub(super) has_host_structural: bool,
    pub(super) has_style_attr_sel: bool,
    pub(super) has_part: bool,
    pub(super) has_empty_or_live_text: bool,
}

impl ShadowGroupFlags {
    #[inline]
    pub(super) fn self_match_mask(self) -> u8 {
        if self.has_style_attr_sel {
            DIRTY_MATCH_SELF | DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE
        } else {
            DIRTY_MATCH_SELF
        }
    }

    #[inline]
    pub(super) fn desc_match_mask(self) -> u8 {
        if self.has_style_attr_sel {
            DIRTY_MATCH_DESCENDANT | DIRTY_STYLE_DESCENDANT
        } else {
            DIRTY_MATCH_DESCENDANT
        }
    }
}

pub(super) enum SrOwnScopeDirty {
    /// Zero nodes inside `sr`'s own tree-scope carry `self_mask` (any
    /// descendant bit on `sr` came strictly from a nested shadow root).
    Clean,
    /// 1..=8 element nodes inside `sr`'s own tree-scope carry `self_mask`
    /// (`sr` itself is NOT self-dirty).
    SmallSelfDirty(Vec<NodeId>),
    /// `sr` itself is self-dirty, or >8 nodes / a non-element node is dirty.
    GeneralDirty,
}

const MAX_SMALL_SELF_DIRTY: usize = 8;

/// Walk `sr`'s own tree scope following `desc_mask` without ever crossing into
/// nested shadow roots (`view.shadow_root(id)` is NOT descended into).
pub(super) fn inspect_sr_own_scope_dirty(
    view: &DomReadView<'_>,
    sr: NodeId,
    self_mask: u8,
    desc_mask: u8,
) -> SrOwnScopeDirty {
    let check_mask = self_mask | desc_mask;
    let sr_bits = view.dirty_bits(sr);
    if (sr_bits & check_mask) == 0 {
        return SrOwnScopeDirty::Clean;
    }
    if (sr_bits & self_mask) != 0 {
        return SrOwnScopeDirty::GeneralDirty;
    }
    let Some(sr_node) = view.get(sr) else {
        return SrOwnScopeDirty::Clean;
    };
    let cap = view.node_slot_count().saturating_add(16);
    let mut stack: Vec<NodeId> = Vec::with_capacity(16);
    let mut dirty_elems: Vec<NodeId> = Vec::new();
    let mut c = sr_node.last_child;
    while let Some(cid) = c {
        if (view.dirty_bits(cid) & check_mask) != 0 {
            stack.push(cid);
        }
        c = view.get(cid).and_then(|n| n.prev_sibling);
    }
    let mut steps = 0usize;
    while let Some(id) = stack.pop() {
        steps += 1;
        if steps > cap {
            return SrOwnScopeDirty::GeneralDirty;
        }
        let bits = view.dirty_bits(id);
        if (bits & check_mask) == 0 {
            continue;
        }
        let Some(node) = view.get(id) else {
            continue;
        };
        if (bits & self_mask) != 0 {
            if node.is_element() {
                if !dirty_elems.contains(&id) {
                    if dirty_elems.len() >= MAX_SMALL_SELF_DIRTY {
                        return SrOwnScopeDirty::GeneralDirty;
                    }
                    dirty_elems.push(id);
                }
            } else if node.is_text()
                && let Some(parent_id) = node.parent
                && parent_id != sr
                && view.get(parent_id).is_some_and(Node::is_element)
            {
                // A dirty `Text` node cannot match CSS selectors directly;
                // attribute the dirtiness to its owning element so `:empty`
                // and `<style>`/`<textarea>` still reprobe while pure leaf
                // text edits on `<span>`/`<div>` take the zero-probe fast path.
                if !dirty_elems.contains(&parent_id) {
                    if dirty_elems.len() >= MAX_SMALL_SELF_DIRTY {
                        return SrOwnScopeDirty::GeneralDirty;
                    }
                    dirty_elems.push(parent_id);
                }
            } else {
                return SrOwnScopeDirty::GeneralDirty;
            }
        }
        if (bits & desc_mask) != 0 {
            // Stay strictly inside `sr`'s tree scope (do NOT enter nested shadow roots).
            let mut kc = node.last_child;
            while let Some(kcid) = kc {
                if (view.dirty_bits(kcid) & check_mask) != 0 {
                    stack.push(kcid);
                }
                kc = view.get(kcid).and_then(|n| n.prev_sibling);
            }
        }
    }
    if dirty_elems.is_empty() {
        SrOwnScopeDirty::Clean
    } else {
        SrOwnScopeDirty::SmallSelfDirty(dirty_elems)
    }
}

/// Check whether any light-tree descendant of `root` (WITHOUT crossing into
/// `root`'s shadow root or any nested shadow root) carries `self_mask`.
pub(super) fn host_has_light_desc_dirty_view(
    view: &DomReadView<'_>,
    root: NodeId,
    self_mask: u8,
    desc_mask: u8,
) -> bool {
    let check_mask = self_mask | desc_mask;
    if (view.dirty_bits(root) & desc_mask) == 0 {
        return false;
    }
    let Some(rnode) = view.get(root) else {
        return false;
    };
    let cap = view.node_slot_count().saturating_add(16);
    let mut stack: Vec<NodeId> = Vec::new();
    let mut c = rnode.first_child;
    while let Some(cid) = c {
        if (view.dirty_bits(cid) & check_mask) != 0 {
            stack.push(cid);
        }
        c = view.get(cid).and_then(|n| n.next_sibling);
    }
    let mut steps = 0usize;
    while let Some(id) = stack.pop() {
        steps += 1;
        if steps > cap {
            return true;
        }
        let bits = view.dirty_bits(id);
        if (bits & self_mask) != 0 {
            return true;
        }
        if (bits & desc_mask) != 0
            && let Some(node) = view.get(id)
        {
            let mut kc = node.first_child;
            while let Some(kcid) = kc {
                if (view.dirty_bits(kcid) & check_mask) != 0 {
                    stack.push(kcid);
                }
                kc = view.get(kcid).and_then(|n| n.next_sibling);
            }
        }
    }
    false
}

/// Walk shadow-including ancestors starting from `host` (inclusive) and return
/// `true` iff any **element** ancestor carries `self_mask`.
///
/// Non-element roots (`Document`, `ShadowRoot`) are never checked because
/// `:host-context(...)` only matches `Element` ancestors, and a rooted
/// `clear_style_dirty(html)` leaves `Document` dirty bits untouched.
pub(super) fn host_context_ancestors_dirty_view(
    view: &DomReadView<'_>,
    host: NodeId,
    self_mask: u8,
) -> bool {
    let cap = view.node_slot_count().saturating_add(16);
    let mut cur = Some(host);
    for _ in 0..cap {
        let Some(id) = cur else { break };
        let Some(node) = view.get(id) else { break };
        if node.is_element() && (view.dirty_bits(id) & self_mask) != 0 {
            return true;
        }
        cur = node.parent.or_else(|| view.shadow_host(id));
    }
    false
}

/// True iff `host`'s direct parent carries `self_mask` (catching sibling
/// structural insertions/removals for `:host(:first-child)` / `:host(:nth-child)`).
#[inline]
pub(super) fn host_parent_self_dirty_view(
    view: &DomReadView<'_>,
    host: NodeId,
    self_mask: u8,
) -> bool {
    view.get(host)
        .and_then(|n| n.parent)
        .is_some_and(|p| (view.dirty_bits(p) & self_mask) != 0)
}

fn containing_shadow_host_view(view: &DomReadView<'_>, id: NodeId) -> Option<NodeId> {
    let cap = view.node_slot_count().saturating_add(16);
    let mut cur = Some(id);
    for _ in 0..cap {
        let c = cur?;
        if let Some(h) = view.shadow_host(c) {
            return Some(h);
        }
        cur = view.get(c).and_then(|n| n.parent);
    }
    None
}

/// Scoped `::slotted(...)` dirtiness check for `host`: inspects ONLY direct
/// light-DOM children of `host` for `self_mask` (never triggered by
/// `DIRTY_*_DESCENDANT` propagated out of a light child's own shadow tree!),
/// recursing through nested `<slot>` forwarding chains up to 16 levels deep.
pub(super) fn host_slotted_dirty_view(
    view: &DomReadView<'_>,
    host: NodeId,
    self_mask: u8,
    desc_mask: u8,
    has_slotted_complex: bool,
    manual_slot_structural: bool,
) -> bool {
    host_slotted_dirty_rec(
        view,
        host,
        self_mask,
        desc_mask,
        has_slotted_complex,
        manual_slot_structural,
        0,
    )
}

fn host_slotted_dirty_rec(
    view: &DomReadView<'_>,
    host: NodeId,
    self_mask: u8,
    desc_mask: u8,
    has_slotted_complex: bool,
    manual_slot_structural: bool,
    depth: usize,
) -> bool {
    if depth >= 16 {
        return true;
    }
    if has_slotted_complex && host_context_ancestors_dirty_view(view, host, self_mask) {
        return true;
    }
    let cap = view.node_slot_count().saturating_add(16);
    let mut cur = view.get(host).and_then(|n| n.first_child);
    for _ in 0..cap {
        let Some(cid) = cur else { break };
        let cbits = view.dirty_bits(cid);
        if (cbits & self_mask) != 0 {
            return true;
        }
        if has_slotted_complex
            && (cbits & desc_mask) != 0
            && host_has_light_desc_dirty_view(view, cid, self_mask, desc_mask)
        {
            return true;
        }
        // Nested `<slot>` forwarding: if a light child of `host` is itself a
        // `<slot>` inside an outer shadow tree, check the outer host's light
        // children as well.
        if view.is_html_slot_element(cid) {
            if manual_slot_structural {
                return true;
            }
            if let Some(outer_host) = containing_shadow_host_view(view, cid)
                && ((view.dirty_bits(outer_host) & self_mask) != 0
                    || host_slotted_dirty_rec(
                        view,
                        outer_host,
                        self_mask,
                        desc_mask,
                        has_slotted_complex,
                        manual_slot_structural,
                        depth + 1,
                    ))
            {
                return true;
            }
        }
        cur = view.get(cid).and_then(|n| n.next_sibling);
    }
    false
}

/// True for elements whose CSS selector matching cannot flip due to live-form,
/// `<slot>`, `<style>`, or open-state mutations without an attribute change.
#[inline]
pub(super) fn is_pure_leaf_text_tag(tag: &str) -> bool {
    !matches!(
        tag,
        "slot"
            | "style"
            | "input"
            | "textarea"
            | "select"
            | "option"
            | "optgroup"
            | "details"
            | "dialog"
            | "fieldset"
            | "form"
            | "meter"
            | "progress"
            | "output"
            | "button"
            | "a"
            | "area"
    )
}

#[inline]
pub(super) fn elem_has_element_child_view(view: &DomReadView<'_>, id: NodeId) -> bool {
    let mut cur = view.get(id).and_then(|n| n.first_child);
    let mut steps = 0usize;
    while let Some(cid) = cur {
        steps += 1;
        if steps > 64 {
            return true;
        }
        let Some(cn) = view.get(cid) else {
            break;
        };
        if cn.is_element() {
            return true;
        }
        cur = cn.next_sibling;
    }
    false
}

/// 64-bit fingerprint of an element's tag and all non-`style` attributes.
/// Inline `style="..."` edits keep this fingerprint 100% invariant while any
/// `class`, `id`, `slot`, `part`, `dir`, `lang`, or `data-*` edit flips it.
#[inline]
pub(super) fn non_style_attrs_fp_view(node: &Node) -> u64 {
    let mut h = FxHasher::default();
    if let diting_dom::NodeData::Element { name, attrs, .. } = &node.data {
        name.local.as_str().hash(&mut h);
        (*name.ns).hash(&mut h);
        let mut count = 0u32;
        for a in attrs {
            if a.name.ns.is_empty() && a.name.local.as_str().eq_ignore_ascii_case("style") {
                continue;
            }
            count += 1;
            (*a.name.ns).hash(&mut h);
            a.name.local.as_str().hash(&mut h);
            a.value.as_str().hash(&mut h);
        }
        count.hash(&mut h);
    }
    h.finish()
}

pub(super) fn seed_shadow_leaf_fps(
    view: &DomReadView<'_>,
    sr: NodeId,
    host: NodeId,
    matched_slots: &[usize],
    leaf_fps: &mut FxHashMap<(NodeId, NodeId), (u64, bool)>,
) {
    for &slot in matched_slots {
        let Some(nid) = view.live_node_id_at_slot(slot) else {
            continue;
        };
        if nid == host {
            continue;
        }
        let Some(node) = view.get(nid) else {
            continue;
        };
        let Some(el) = node.as_element() else {
            continue;
        };
        if !is_pure_leaf_text_tag(el.local.as_str()) {
            continue;
        }
        if elem_has_element_child_view(view, nid) {
            continue;
        }
        leaf_fps.insert((sr, nid), (non_style_attrs_fp_view(node), false));
    }
}

pub(super) fn record_shadow_leaf_fps_for_nodes(
    view: &DomReadView<'_>,
    sr: NodeId,
    nodes: &[NodeId],
    leaf_fps: &mut FxHashMap<(NodeId, NodeId), (u64, bool)>,
) {
    for &nid in nodes {
        let Some(node) = view.get(nid) else {
            leaf_fps.remove(&(sr, nid));
            continue;
        };
        let Some(el) = node.as_element() else {
            leaf_fps.remove(&(sr, nid));
            continue;
        };
        if !is_pure_leaf_text_tag(el.local.as_str()) {
            leaf_fps.remove(&(sr, nid));
            continue;
        }
        let has_ec = elem_has_element_child_view(view, nid);
        if has_ec {
            leaf_fps.insert((sr, nid), (0, true));
        } else {
            leaf_fps.insert((sr, nid), (non_style_attrs_fp_view(node), false));
        }
    }
}

/// True iff every dirty node in `dirty_nodes` (within `sr`'s own scope) was
/// previously a leaf element with 0 element children, STILL has 0 element
/// children, is a pure leaf-text tag, and has 100% unchanged non-`style`
/// attributes — proving zero CSS selector rule in `sr` can flip when
/// `!flags.has_empty_or_live_text && !flags.has_style_attr_sel`.
pub(super) fn all_pure_leaf_text_or_style_edits(
    view: &DomReadView<'_>,
    meta: &StyleMetaTable,
    leaf_fps: &FxHashMap<(NodeId, NodeId), (u64, bool)>,
    sr: NodeId,
    dirty_nodes: &[NodeId],
) -> bool {
    if dirty_nodes.is_empty() {
        return false;
    }
    for &d in dirty_nodes {
        if !meta.contains(d) {
            return false;
        }
        let Some(&(old_fp, had_elem_child)) = leaf_fps.get(&(sr, d)) else {
            return false;
        };
        if had_elem_child {
            return false;
        }
        let Some(node) = view.get(d) else {
            return false;
        };
        let Some(el) = node.as_element() else {
            return false;
        };
        if !is_pure_leaf_text_tag(el.local.as_str()) {
            return false;
        }
        if elem_has_element_child_view(view, d) {
            return false;
        }
        if non_style_attrs_fp_view(node) != old_fp {
            return false;
        }
    }
    true
}

/// True iff every dirty node in `dirty_nodes` was previously a leaf element
/// with 0 element children and STILL has 0 element children (proving no element
/// child was added/removed/reordered inside `sr`, even if an attribute on `d`
/// changed alongside `textContent`).
pub(super) fn all_sr_nodes_elem_structure_unchanged(
    view: &DomReadView<'_>,
    meta: &StyleMetaTable,
    leaf_fps: &FxHashMap<(NodeId, NodeId), (u64, bool)>,
    sr: NodeId,
    dirty_nodes: &[NodeId],
) -> bool {
    if dirty_nodes.is_empty() {
        return false;
    }
    for &d in dirty_nodes {
        if !meta.contains(d) {
            return false;
        }
        let Some(&(_, had_elem_child)) = leaf_fps.get(&(sr, d)) else {
            return false;
        };
        if had_elem_child {
            return false;
        }
        if elem_has_element_child_view(view, d) {
            return false;
        }
    }
    true
}

fn contains_any_ci(hay: &str, needles: &[&[u8]]) -> bool {
    needles.iter().any(|n| contains_ascii_ci(hay, n))
}

pub(super) fn scan_group_flags(rules: &[ParsedRule]) -> ShadowGroupFlags {
    let mut f = ShadowGroupFlags::default();
    for r in rules {
        let sel = r.selector.as_str();
        if contains_ascii_ci(sel, b"::slotted") {
            f.has_slotted = true;
            if !f.has_slotted_complex
                && contains_any_ci(
                    sel,
                    &[
                        b":has(",
                        b":dir(",
                        b":lang(",
                        b":valid",
                        b":invalid",
                        b":in-range",
                        b":out-of-range",
                    ],
                )
            {
                f.has_slotted_complex = true;
            }
        }
        if contains_ascii_ci(sel, b":host-context") {
            f.has_host_context = true;
            if !f.has_host_context_complex
                && (sel.contains('+')
                    || sel.contains('~')
                    || contains_any_ci(
                        sel,
                        &[
                            b":has(", b":nth-", b":first-", b":last-", b":only-", b":empty",
                        ],
                    ))
            {
                f.has_host_context_complex = true;
            }
        }
        if contains_ascii_ci(sel, b":host") {
            if !f.has_host_has && contains_ascii_ci(sel, b":has(") {
                f.has_host_has = true;
            }
            if !f.has_host_structural
                && contains_ascii_ci(sel, b":host(")
                && contains_any_ci(
                    sel,
                    &[b":first-", b":last-", b":nth-", b":only-", b":empty"],
                )
            {
                f.has_host_structural = true;
            }
        }
        if !f.has_style_attr_sel && contains_ascii_ci(sel, b"[style") {
            f.has_style_attr_sel = true;
        }
        if !f.has_part && contains_ascii_ci(sel, b"::part") {
            f.has_part = true;
        }
        if !f.has_empty_or_live_text
            && contains_any_ci(
                sel,
                &[
                    b":empty",
                    b":blank",
                    b":placeholder-shown",
                    b":valid",
                    b":invalid",
                    b":user-valid",
                    b":user-invalid",
                    b":state(",
                    b":popover-open",
                    b":fullscreen",
                    b":modal",
                    b":open",
                    b":defined",
                ],
            )
        {
            f.has_empty_or_live_text = true;
        }
    }
    f
}

pub(super) fn rule_slice_has_relative_url(rules: &[ParsedRule]) -> bool {
    for r in rules {
        for d in r.parsed_decls() {
            let v = d.value.as_str();
            if v.len() >= 5 && contains_ascii_ci(v, b"url(") {
                return true;
            }
        }
    }
    false
}
