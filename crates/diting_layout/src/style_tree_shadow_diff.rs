//! Shadow-range bucket diffing, nested-host specificity tagging, and
//! interaction/flag-scanning helpers for [`super::StyleTree::recalc_incremental_shadow_scoped`].
//!
//! Split out of `style_tree_shadow_inc.rs` to keep both modules cohesive and
//! well below the 1,500-line god-file cap.

use diting_css::ParsedRule;
use diting_dom::DomReadView;
use diting_dom::tree::{DIRTY_STYLE_MASK, DomTree, NodeId};
use rustc_hash::FxHashSet;

use crate::style_memo::CachedNodeBuckets;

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

pub(super) fn light_children_dirty_view(view: &DomReadView<'_>, host: NodeId) -> bool {
    let cap = view.node_slot_count().saturating_add(16);
    let mut cur = view.get(host).and_then(|n| n.first_child);
    for _ in 0..cap {
        let Some(cid) = cur else { break };
        if (view.dirty_bits(cid) & DIRTY_STYLE_MASK) != 0 {
            return true;
        }
        cur = view.get(cid).and_then(|n| n.next_sibling);
    }
    false
}

pub(super) fn scan_group_flags(rules: &[ParsedRule]) -> (bool, bool, bool) {
    let mut has_slotted = false;
    let mut has_host_context = false;
    let mut has_style_attr_sel = false;
    for r in rules {
        if !has_slotted && contains_ascii_ci(&r.selector, b"::slotted") {
            has_slotted = true;
        }
        if !has_host_context && contains_ascii_ci(&r.selector, b":host-context") {
            has_host_context = true;
        }
        if !has_style_attr_sel && contains_ascii_ci(&r.selector, b"[style") {
            has_style_attr_sel = true;
        }
        if has_slotted && has_host_context && has_style_attr_sel {
            break;
        }
    }
    (has_slotted, has_host_context, has_style_attr_sel)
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
