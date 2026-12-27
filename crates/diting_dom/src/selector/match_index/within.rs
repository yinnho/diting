//! Incremental compiled selector index for subtree-scoped rule matching
//! ([`DomTree::rule_match_sets_within_incremental`]), used by fabricated
//! `<iframe>` subdocuments.
//!
//! Kept isolated from the main document's `match_cache` / `match_dirty` so
//! main-document cascades never steal iframe dirty stamps and vice versa, and
//! sized O(iframe subtree) using sparse `FxHashSet<usize>` tracking instead of
//! O(total arena slots) dense `Vec<bool>` tables.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rustc_hash::FxHashSet;

use super::super::dirty::MatchDirty;
use super::probe::{RuleIndex, RuleMatchSets, SubBuckets, compact_hit_maps};
use super::{MatchCacheBox, selector_hashes_box, selectors_fingerprint};
use crate::tree::{DomTree, DomTreeInner, NodeId, WithinMatchCache};

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WithinSyncPath {
    /// Cache miss: compiled a fresh [`RuleIndex`] and probed `root`.
    ColdBuild,
    /// Zero dirty stamps: returned `Arc::clone` in O(1).
    ZeroDirtyHit,
    /// All dirty stamps belonged strictly outside detached `root`: returned `Arc::clone`.
    OutsideSkipHit,
    /// Incremental sync (Pass 1 / Pass 2) with the cached [`RuleIndex`] preserved.
    Incremental(usize),
    /// Full subtree re-probe reusing the compiled [`RuleIndex`] (zero selector recompilation).
    RebuildReuseIndex,
}

#[cfg(test)]
thread_local! {
    pub(crate) static LAST_WITHIN_PATH: std::cell::Cell<Option<WithinSyncPath>> =
        const { std::cell::Cell::new(None) };
}

#[inline]
fn is_live_inner(inner: &DomTreeInner, nid: NodeId) -> bool {
    let i = nid.index();
    inner.generations.get(i).copied() == Some(nid.generation())
        && inner.nodes.get(i).is_some_and(Option::is_some)
}

#[inline]
fn is_detached_root(inner: &DomTreeInner, root: NodeId) -> bool {
    if !is_live_inner(inner, root) || inner.shadow_roots.contains_key(&root) {
        return false;
    }
    inner
        .nodes
        .get(root.index())
        .and_then(|n| n.as_ref())
        .is_some_and(|n| n.parent.is_none() && n.prev_sibling.is_none() && n.next_sibling.is_none())
}

fn push_children_rev_inner(
    inner: &DomTreeInner,
    parent_id: NodeId,
    stack: &mut Vec<NodeId>,
    max_nodes: usize,
) {
    let mut child = inner
        .nodes
        .get(parent_id.index())
        .and_then(|n| n.as_ref())
        .and_then(|n| n.last_child);
    let mut count = 0usize;
    while let Some(child_id) = child {
        stack.push(child_id);
        count += 1;
        if count > max_nodes {
            break;
        }
        child = inner
            .nodes
            .get(child_id.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.prev_sibling);
    }
}

/// Collect all probeable node IDs in `root`'s inclusive subtree, crossing
/// shadow-root host edges iteratively so arbitrarily nested shadow DOM inside
/// an iframe subdocument is covered identically by both uncached
/// `rule_match_sets_within` and incremental `rule_match_sets_within_incremental`.
///
/// When `all_nodes` is `Some`, inserts `root`, every light descendant, every
/// visited shadow root, and every shadow descendant into `all_nodes`.
pub(super) fn collect_within_probe_ids_inner(
    inner: &DomTreeInner,
    root: NodeId,
    probe_ids: &mut Vec<NodeId>,
    mut all_nodes: Option<&mut FxHashSet<NodeId>>,
) {
    if !is_live_inner(inner, root) {
        return;
    }
    let max_nodes = inner.nodes.len();
    let mut visited_sr: FxHashSet<NodeId> = FxHashSet::default();
    let mut shadow_queue: Vec<NodeId> = Vec::new();
    let mut stack: Vec<NodeId> = Vec::new();

    if let Some(ref mut set) = all_nodes {
        set.insert(root);
    }
    if let Some(Some(n)) = inner.nodes.get(root.index()) {
        if n.is_element() {
            probe_ids.push(root);
            if let Some(&sr) = inner.shadow_roots_by_host.get(&root) {
                shadow_queue.push(sr);
            }
        }
        push_children_rev_inner(inner, root, &mut stack, max_nodes);
    }

    let mut steps = 0usize;
    loop {
        while let Some(cur) = stack.pop() {
            steps += 1;
            if steps > max_nodes {
                return;
            }
            if let Some(ref mut set) = all_nodes {
                set.insert(cur);
            }
            probe_ids.push(cur);
            if let Some(&sr) = inner.shadow_roots_by_host.get(&cur) {
                shadow_queue.push(sr);
            }
            push_children_rev_inner(inner, cur, &mut stack, max_nodes);
        }
        let Some(sr) = shadow_queue.pop() else {
            break;
        };
        if !visited_sr.insert(sr) || !is_live_inner(inner, sr) {
            continue;
        }
        if let Some(ref mut set) = all_nodes {
            set.insert(sr);
        }
        push_children_rev_inner(inner, sr, &mut stack, max_nodes);
    }
}

/// Collect strict descendants of `start` including any shadow trees hosted by
/// `start` or its descendants, stopping once `out.len() > cap`.
fn collect_descendants_inclusive_inner(
    inner: &DomTreeInner,
    start: NodeId,
    cap: usize,
    out: &mut Vec<NodeId>,
) {
    if !is_live_inner(inner, start) {
        return;
    }
    let max_nodes = inner.nodes.len();
    let mut visited_sr: FxHashSet<NodeId> = FxHashSet::default();
    let mut shadow_queue: Vec<NodeId> = Vec::new();
    let mut stack: Vec<NodeId> = Vec::new();

    if let Some(&sr) = inner.shadow_roots_by_host.get(&start) {
        shadow_queue.push(sr);
    }
    push_children_rev_inner(inner, start, &mut stack, max_nodes);

    loop {
        while let Some(cur) = stack.pop() {
            out.push(cur);
            if out.len() > cap {
                return;
            }
            if let Some(&sr) = inner.shadow_roots_by_host.get(&cur) {
                shadow_queue.push(sr);
            }
            push_children_rev_inner(inner, cur, &mut stack, max_nodes);
        }
        let Some(sr) = shadow_queue.pop() else {
            break;
        };
        if !visited_sr.insert(sr) || !is_live_inner(inner, sr) {
            continue;
        }
        out.push(sr);
        if out.len() > cap {
            return;
        }
        push_children_rev_inner(inner, sr, &mut stack, max_nodes);
    }
}

/// Whether `nid` is live and reachable from `root` through parent and
/// shadow-root-to-host edges — verifying generation at every step.
fn match_probe_attached_within(inner: &DomTreeInner, nid: NodeId, root: NodeId) -> bool {
    let mut current = Some(nid);
    for _ in 0..=inner.nodes.len() {
        let Some(c) = current else { return false };
        if inner.generations.get(c.index()).copied() != Some(c.generation()) {
            return false;
        }
        let Some(node) = inner.nodes.get(c.index()).and_then(|n| n.as_ref()) else {
            return false;
        };
        if c == root {
            return true;
        }
        if let Some(p) = node.parent {
            current = Some(p);
        } else if let Some(sr) = inner.shadow_roots.get(&c) {
            current = Some(sr.host);
        } else {
            return false;
        }
    }
    false
}

#[derive(Clone, Copy, PartialEq)]
enum ZoneReach {
    Anchors,
    Children,
    Subtree,
}

fn build_zone_within(
    tree: &DomTree,
    anchors: &HashSet<NodeId>,
    root: NodeId,
    root_is_detached: bool,
    budget: usize,
    reach: ZoneReach,
) -> Option<(FxHashSet<usize>, Vec<NodeId>)> {
    let inner = tree.borrow_inner();
    let mut seen: FxHashSet<usize> = FxHashSet::default();
    let mut ids: Vec<NodeId> = Vec::new();
    let max_nodes = inner.nodes.len();

    let mark = |c: NodeId, seen: &mut FxHashSet<usize>, ids: &mut Vec<NodeId>| -> bool {
        if seen.insert(c.index()) {
            ids.push(c);
            if ids.len() > budget {
                return false;
            }
        }
        true
    };

    let root_parent = if root_is_detached {
        None
    } else {
        inner
            .nodes
            .get(root.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.parent)
    };

    for &a in anchors {
        if !match_probe_attached_within(&inner, a, root) {
            // If `root` itself sits inside a larger connected tree and an
            // ancestor of `root` mutated, demote descendant/parent zones to a
            // subtree-wide re-probe of `root`.
            if !root_is_detached && match_probe_attached_within(&inner, root, a) {
                match reach {
                    ZoneReach::Anchors => continue,
                    ZoneReach::Children => {
                        if root_parent == Some(a) {
                            return None;
                        }
                        continue;
                    }
                    ZoneReach::Subtree => return None,
                }
            }
            continue;
        }
        if !mark(a, &mut seen, &mut ids) {
            return None;
        }
        match reach {
            ZoneReach::Anchors => {}
            ZoneReach::Children => {
                let mut child = inner
                    .nodes
                    .get(a.index())
                    .and_then(|n| n.as_ref())
                    .and_then(|n| n.first_child);
                let mut steps = 0usize;
                while let Some(c) = child {
                    steps += 1;
                    if steps > max_nodes {
                        break;
                    }
                    if !mark(c, &mut seen, &mut ids) {
                        return None;
                    }
                    child = inner
                        .nodes
                        .get(c.index())
                        .and_then(|n| n.as_ref())
                        .and_then(|n| n.next_sibling);
                }
            }
            ZoneReach::Subtree => {
                let mut desc = Vec::new();
                collect_descendants_inclusive_inner(&inner, a, budget, &mut desc);
                if desc.len() > budget {
                    return None;
                }
                for d in desc {
                    if !mark(d, &mut seen, &mut ids) {
                        return None;
                    }
                }
            }
        }
    }
    Some((seen, ids))
}

/// Remove sorted `purge_sorted` node indices from sorted `rule_hits` using
/// range-skip + binary search when the purge set is small (avoids scanning
/// hundreds of thousands of entries on single-element edits).
#[inline]
fn purge_sorted_small(rule_hits: &mut Vec<(usize, u32)>, purge_sorted: &[usize]) {
    if rule_hits.is_empty() || purge_sorted.is_empty() {
        return;
    }
    let min_p = purge_sorted[0];
    let max_p = purge_sorted[purge_sorted.len() - 1];
    if rule_hits[rule_hits.len() - 1].0 < min_p || rule_hits[0].0 > max_p {
        return;
    }
    for &p in purge_sorted.iter().rev() {
        if let Ok(mut pos) = rule_hits.binary_search_by_key(&p, |&(i, _)| i) {
            while pos > 0 && rule_hits[pos - 1].0 == p {
                pos -= 1;
            }
            let mut end = pos + 1;
            while end < rule_hits.len() && rule_hits[end].0 == p {
                end += 1;
            }
            rule_hits.drain(pos..end);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn reprobe_rules_within<F>(
    tree: &DomTree,
    cache_index: &RuleIndex,
    sets: &mut RuleMatchSets,
    root: NodeId,
    rules: &[usize],
    subtree_wide: bool,
    zone_seen: &FxHashSet<usize>,
    zone_ids: &[NodeId],
    emit_scoped: bool,
    on_patch: &mut F,
) where
    F: FnMut(u8, &[usize], &[usize], &[(usize, usize, u32)]),
{
    if rules.is_empty() || (!subtree_wide && zone_ids.is_empty()) {
        return;
    }
    if subtree_wide {
        for r in rules {
            sets.hits.remove(r);
            sets.pseudo_hits.remove(r);
        }
    } else {
        if emit_scoped {
            let zslots: Vec<usize> = zone_ids.iter().map(|id| id.index()).collect();
            on_patch(1, rules, &zslots, &[]);
        }
        if zone_seen.len() <= 16 {
            let mut zone_sorted: Vec<usize> = zone_seen.iter().copied().collect();
            zone_sorted.sort_unstable();
            for r in rules {
                if let Some(v) = sets.hits.get_mut(r) {
                    purge_sorted_small(v, &zone_sorted);
                }
                if let Some(s) = sets.pseudo_hits.get_mut(r) {
                    for v in s.iter_mut() {
                        purge_sorted_small(v, &zone_sorted);
                    }
                }
            }
        } else {
            let in_zone = |v: &mut Vec<(usize, u32)>| v.retain(|&(i, _)| !zone_seen.contains(&i));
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
        }
    }
    let mut sub_hits = HashMap::new();
    let mut sub_pseudo = HashMap::new();
    if !subtree_wide && zone_ids.len() <= 16 && rules.len() > zone_ids.len() * 4 {
        tree.probe_elements_into_view(
            &cache_index.as_probe(),
            zone_ids.iter().copied(),
            false,
            Some(rules),
            &mut sub_hits,
            &mut sub_pseudo,
        );
    } else {
        let sub = SubBuckets::build(cache_index, rules);
        let probe_ids = if subtree_wide {
            let mut ids = Vec::new();
            let inner = tree.borrow_inner();
            collect_within_probe_ids_inner(&inner, root, &mut ids, None);
            ids
        } else {
            zone_ids.to_vec()
        };
        tree.probe_elements_into_view(
            &sub.as_probe(cache_index),
            probe_ids,
            false,
            None,
            &mut sub_hits,
            &mut sub_pseudo,
        );
    }
    if !subtree_wide && emit_scoped {
        let mut add_norm: Vec<(usize, usize, u32)> = Vec::new();
        for (&ri, v) in &sub_hits {
            for &(hi, spec) in v {
                add_norm.push((hi, ri, spec));
            }
        }
        if !add_norm.is_empty() {
            on_patch(2, &[], &[], &add_norm);
        }
        let mut add_p0: Vec<(usize, usize, u32)> = Vec::new();
        let mut add_p1: Vec<(usize, usize, u32)> = Vec::new();
        for (&ri, [a, b]) in &sub_pseudo {
            for &(hi, spec) in a {
                add_p0.push((hi, ri, spec));
            }
            for &(hi, spec) in b {
                add_p1.push((hi, ri, spec));
            }
        }
        if !add_p0.is_empty() {
            on_patch(3, &[], &[], &add_p0);
        }
        if !add_p1.is_empty() {
            on_patch(4, &[], &[], &add_p1);
        }
    }
    for (ri, v) in sub_hits {
        sets.hits.entry(ri).or_default().extend(v);
    }
    for (ri, [a, b]) in sub_pseudo {
        let t = sets.pseudo_hits.entry(ri).or_default();
        t[0].extend(a);
        t[1].extend(b);
    }
    if !subtree_wide {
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
}

fn collect_affected_rules(
    idx: &RuleIndex,
    dirty: &MatchDirty,
) -> (Vec<usize>, Vec<bool>, Vec<bool>) {
    let mut affected: Vec<usize> = Vec::new();
    if dirty.structure {
        affected.extend(idx.deps.struct_rules.iter().map(|&r| r as usize));
        affected.extend(idx.deps.zone_unsafe_rules.iter().map(|&r| r as usize));
    }
    if dirty.state {
        affected.extend(idx.deps.state_rules.iter().map(|&r| r as usize));
    }
    let mut fired_desc = vec![false; idx.rules.len()];
    let mut fired_sib = vec![false; idx.rules.len()];
    for (subj, desc, sib, keys) in [
        (
            &idx.deps.dep_class,
            &idx.deps.dep_class_desc,
            &idx.deps.dep_class_sib,
            &dirty.classes,
        ),
        (
            &idx.deps.dep_id,
            &idx.deps.dep_id_desc,
            &idx.deps.dep_id_sib,
            &dirty.ids,
        ),
        (
            &idx.deps.dep_attr,
            &idx.deps.dep_attr_desc,
            &idx.deps.dep_attr_sib,
            &dirty.attrs,
        ),
    ] {
        for k in keys {
            let k = k.as_str();
            if let Some(rules) = desc.get(k) {
                for &r in rules.iter() {
                    let r = r as usize;
                    fired_desc[r] = true;
                    affected.push(r);
                }
            }
            if let Some(rules) = sib.get(k) {
                for &r in rules.iter() {
                    let r = r as usize;
                    fired_sib[r] = true;
                    affected.push(r);
                }
            }
            if let Some(rules) = subj.get(k) {
                affected.extend(rules.iter().map(|&r| r as usize));
            }
        }
    }
    if dirty.live || !dirty.classes.is_empty() || !dirty.ids.is_empty() || !dirty.attrs.is_empty() {
        affected.extend(idx.deps.wild_rules.iter().map(|&r| r as usize));
    }
    affected.sort_unstable();
    affected.dedup();
    (affected, fired_desc, fired_sib)
}

impl DomTree {
    /// Incremental subtree-scoped rule matching for fabricated iframe
    /// subdocuments (`within_root`): caches the compiled [`RuleIndex`] and live
    /// hit sets in an isolated `within_match_cache` slot so repeated iframe
    /// style passes skip selector recompilation and re-probe only mutated nodes
    /// inside `root`.
    ///
    /// Bit-for-bit identical to [`DomTree::rule_match_sets_within`] for `[root]`.
    pub fn rule_match_sets_within_incremental(
        &self,
        rule_selectors: &[&str],
        root: NodeId,
        sheet_sig: u64,
    ) -> Arc<RuleMatchSets> {
        self.rule_match_sets_within_incremental_patched(
            rule_selectors,
            root,
            sheet_sig,
            |_, _, _, _| {},
        )
        .0
    }

    /// Patched variant of [`Self::rule_match_sets_within_incremental`] matching
    /// the exact `(sets, prev_rev, new_rev, mode)` and opcode `0..=4` contract
    /// of [`Self::rule_match_sets_incremental_patched`] so iframe cascades can
    /// maintain persistent per-node rule buckets in O(dirty) without rebuilding
    /// CSR buckets over hundreds of thousands of matched entries.
    pub fn rule_match_sets_within_incremental_patched<F>(
        &self,
        rule_selectors: &[&str],
        root: NodeId,
        sheet_sig: u64,
        mut on_patch: F,
    ) -> (Arc<RuleMatchSets>, u64, u64, u8)
    where
        F: FnMut(u8, &[usize], &[usize], &[(usize, usize, u32)]),
    {
        let trace = std::env::var("DITING_MATCH_TRACE").is_ok();
        let dirty = self.take_within_match_dirty();
        let current_quirks = self.is_quirks();
        let existing = self.take_within_match_cache();
        let fast_hit = existing.as_ref().is_some_and(|c| {
            sheet_sig != 0
                && c.root == root
                && c.cache.index.quirks == current_quirks
                && c.cache.css_key == Some(sheet_sig)
                && c.cache.selectors_fp.0 == rule_selectors.len()
                && (rule_selectors.is_empty()
                    || (c.cache.selector_hashes.first().copied()
                        == rule_selectors.first().map(|s| super::hash_selector_pair(s))
                        && c.cache.selector_hashes.last().copied()
                            == rule_selectors.last().map(|s| super::hash_selector_pair(s))))
        });

        let mut cached = if fast_hit {
            existing.expect("checked Some above")
        } else {
            let incoming_fp = selectors_fingerprint(rule_selectors);
            match existing {
                Some(mut c)
                    if c.root == root
                        && c.cache.selectors_fp == incoming_fp
                        && c.cache.index.quirks == current_quirks =>
                {
                    c.cache.css_key = (sheet_sig != 0).then_some(sheet_sig);
                    c
                }
                Some(_) | None => {
                    let index = self.compile_rule_index(rule_selectors);
                    let mut probe_ids = Vec::new();
                    let mut cached_nodes = FxHashSet::default();
                    {
                        let inner = self.borrow_inner();
                        collect_within_probe_ids_inner(
                            &inner,
                            root,
                            &mut probe_ids,
                            Some(&mut cached_nodes),
                        );
                    }
                    let subtree_count = cached_nodes.len();
                    let mut hits = HashMap::new();
                    let mut pseudo_hits = HashMap::new();
                    self.probe_elements_into(&index, probe_ids, &mut hits, &mut pseudo_hits);
                    compact_hit_maps(&mut hits, &mut pseudo_hits);
                    let sets = Arc::new(RuleMatchSets {
                        hits,
                        specificity: index.specificity.clone(),
                        pseudo_hits,
                    });
                    let rev = super::next_match_set_rev();
                    self.set_within_match_cache(Box::new(WithinMatchCache {
                        root,
                        subtree_count,
                        cached_nodes,
                        cache: MatchCacheBox {
                            css_key: (sheet_sig != 0).then_some(sheet_sig),
                            rev,
                            selectors_fp: incoming_fp,
                            selector_hashes: selector_hashes_box(rule_selectors),
                            isolate_outer_shadow: false,
                            index,
                            sets: sets.clone(),
                        },
                    }));
                    #[cfg(test)]
                    LAST_WITHIN_PATH.with(|c| c.set(Some(WithinSyncPath::ColdBuild)));
                    if trace {
                        eprintln!(
                            "[match-trace] WITHIN-COLD root={} sig={sheet_sig:#x} rules={} nodes={subtree_count}",
                            root.index(),
                            rule_selectors.len()
                        );
                    }
                    return (sets, 0, rev, 2);
                }
            }
        };

        let prev_rev = cached.cache.rev;

        // Fast path 1: zero dirty mutations -> O(1) Arc clone.
        if !dirty.any() {
            let out = Arc::clone(&cached.cache.sets);
            self.set_within_match_cache(cached);
            #[cfg(test)]
            LAST_WITHIN_PATH.with(|c| c.set(Some(WithinSyncPath::ZeroDirtyHit)));
            return (out, prev_rev, prev_rev, 0);
        }

        let rebuild = |tree: &Self,
                       mut cached: Box<WithinMatchCache>|
         -> (Arc<RuleMatchSets>, u64, u64, u8) {
            let mut probe_ids = Vec::new();
            cached.cached_nodes.clear();
            {
                let inner = tree.borrow_inner();
                collect_within_probe_ids_inner(
                    &inner,
                    root,
                    &mut probe_ids,
                    Some(&mut cached.cached_nodes),
                );
            }
            cached.subtree_count = cached.cached_nodes.len();
            let mut hits = HashMap::new();
            let mut pseudo_hits = HashMap::new();
            tree.probe_elements_into(&cached.cache.index, probe_ids, &mut hits, &mut pseudo_hits);
            compact_hit_maps(&mut hits, &mut pseudo_hits);
            let sets = Arc::new(RuleMatchSets {
                hits,
                specificity: cached.cache.index.specificity.clone(),
                pseudo_hits,
            });
            let new_rev = super::next_match_set_rev();
            cached.cache.rev = new_rev;
            cached.cache.sets = sets.clone();
            tree.set_within_match_cache(cached);
            #[cfg(test)]
            LAST_WITHIN_PATH.with(|c| c.set(Some(WithinSyncPath::RebuildReuseIndex)));
            (sets, prev_rev, new_rev, 2)
        };

        if dirty.full || dirty.freed {
            if trace {
                eprintln!(
                    "[match-trace] WITHIN-REBUILD(full) root={} sig={sheet_sig:#x}",
                    root.index()
                );
            }
            return rebuild(self, cached);
        }

        let root_is_detached = {
            let inner = self.borrow_inner();
            is_detached_root(&inner, root)
        };
        let budget = cached.subtree_count.max(64) / 4;

        // Fast path 2: for a detached root (fabricated iframe), if every
        // recorded mutation anchor lies strictly outside `root` and was not
        // previously in `cached_nodes`, nothing inside `root` can have flipped.
        let total_stamps = dirty.roots.len()
            + dirty.purge_roots.len()
            + dirty.elem_zones.len()
            + dirty.parent_zones.len();
        let attr_keys_present =
            !dirty.classes.is_empty() || !dirty.ids.is_empty() || !dirty.attrs.is_empty();
        if root_is_detached
            && !dirty.state
            && !dirty.live
            && !dirty.elem_zone_full
            && !dirty.parent_zone_full
            && !(attr_keys_present && dirty.elem_zones.is_empty())
            && !(dirty.structure
                && dirty.roots.is_empty()
                && dirty.purge_roots.is_empty()
                && dirty.parent_zones.is_empty())
            && total_stamps <= cached.subtree_count.max(64).saturating_mul(4)
        {
            let any_inside = {
                let inner = self.borrow_inner();
                dirty
                    .roots
                    .iter()
                    .chain(dirty.purge_roots.iter())
                    .chain(dirty.elem_zones.iter())
                    .chain(dirty.parent_zones.iter())
                    .any(|&nid| {
                        cached.cached_nodes.contains(&nid)
                            || match_probe_attached_within(&inner, nid, root)
                    })
            };
            if !any_inside {
                let out = Arc::clone(&cached.cache.sets);
                self.set_within_match_cache(cached);
                #[cfg(test)]
                LAST_WITHIN_PATH.with(|c| c.set(Some(WithinSyncPath::OutsideSkipHit)));
                return (out, prev_rev, prev_rev, 0);
            }
        }

        let stamp_count = dirty.roots.len() + dirty.purge_roots.len();
        if stamp_count > cached.subtree_count.max(64) {
            if trace {
                eprintln!(
                    "[match-trace] WITHIN-REBUILD(stamp-gate) root={} sig={sheet_sig:#x} stamps={stamp_count} nodes={}",
                    root.index(),
                    cached.subtree_count
                );
            }
            return rebuild(self, cached);
        }

        // Pass 1 — element-scoped: inserted, moved, detached, and freed
        // subtrees within `root`. Main-document nodes neither attached under
        // `root` nor previously in `cached_nodes` are skipped in O(1).
        let mut purge_seen: FxHashSet<usize> = FxHashSet::default();
        let mut probe_seen: FxHashSet<usize> = FxHashSet::default();
        let mut attached: Vec<NodeId> = Vec::new();
        let mut need_rebuild = false;

        if stamp_count > 0 {
            let inner = self.borrow_inner();
            let desc_cap = budget.saturating_mul(4);
            for &nid in dirty.roots.iter().chain(dirty.purge_roots.iter()) {
                let live = is_live_inner(&inner, nid);
                let is_attached = live && match_probe_attached_within(&inner, nid, root);
                let was_cached = cached.cached_nodes.contains(&nid);

                if !was_cached && !is_attached {
                    if !root_is_detached && live && match_probe_attached_within(&inner, root, nid) {
                        need_rebuild = true;
                        break;
                    }
                    continue;
                }

                purge_seen.insert(nid.index());
                if purge_seen.len() > budget {
                    need_rebuild = true;
                    break;
                }

                if is_attached {
                    cached.cached_nodes.insert(nid);
                } else {
                    cached.cached_nodes.remove(&nid);
                }

                if !live {
                    continue;
                }

                if probe_seen.insert(nid.index()) {
                    if is_attached {
                        attached.push(nid);
                    }
                    let mut sub_nodes = Vec::new();
                    collect_descendants_inclusive_inner(&inner, nid, desc_cap, &mut sub_nodes);
                    if sub_nodes.len() > desc_cap {
                        need_rebuild = true;
                        break;
                    }
                    for d in sub_nodes {
                        purge_seen.insert(d.index());
                        if is_attached {
                            cached.cached_nodes.insert(d);
                            if probe_seen.insert(d.index()) {
                                attached.push(d);
                            }
                        } else {
                            cached.cached_nodes.remove(&d);
                        }
                        if purge_seen.len() > budget {
                            need_rebuild = true;
                            break;
                        }
                    }
                    if need_rebuild {
                        break;
                    }
                }
            }
        }
        if need_rebuild {
            if trace {
                eprintln!(
                    "[match-trace] WITHIN-REBUILD(pass1-gate) root={} sig={sheet_sig:#x}",
                    root.index()
                );
            }
            return rebuild(self, cached);
        }

        // Pass 2 — rule-scoped: compute affected rules and their within-root
        // re-match zones before mutating `sets`, so large demotions bail cleanly
        // to `rebuild` without cloning the hit map.
        let (affected, fired_desc, fired_sib) = collect_affected_rules(&cached.cache.index, &dirty);

        let mut wide: Vec<usize> = Vec::new();
        let mut elem: Vec<usize> = Vec::new();
        let mut subtree: Vec<usize> = Vec::new();
        let mut parent: Vec<usize> = Vec::new();
        let mut parent_sub: Vec<usize> = Vec::new();
        for &r in &affected {
            let flags = cached.cache.index.rules[r].dep_flags;
            if flags.zone_unsafe() {
                wide.push(r);
            } else if dirty.structure && flags.structural() || fired_sib[r] {
                if flags.has_desc() {
                    parent_sub.push(r);
                } else {
                    parent.push(r);
                }
            } else if fired_desc[r] || (flags.wild() && flags.wild_inherited()) {
                subtree.push(r);
            } else {
                elem.push(r);
            }
        }

        let elem_forced_wide = dirty.state || dirty.live || dirty.elem_zone_full;
        let parent_forced_wide = dirty.state || dirty.live || dirty.parent_zone_full;
        let demote = |want_wide: bool,
                      anchors: &HashSet<NodeId>,
                      rules: &[usize],
                      reach: ZoneReach|
         -> (bool, FxHashSet<usize>, Vec<NodeId>) {
            if rules.is_empty() {
                return (false, FxHashSet::default(), Vec::new());
            }
            if want_wide || anchors.is_empty() {
                return (true, FxHashSet::default(), Vec::new());
            }
            match build_zone_within(self, anchors, root, root_is_detached, budget, reach) {
                Some((seen, ids)) => (false, seen, ids),
                None => (true, FxHashSet::default(), Vec::new()),
            }
        };

        let (elem_wide, elem_seen, elem_ids) = demote(
            elem_forced_wide,
            &dirty.elem_zones,
            &elem,
            ZoneReach::Anchors,
        );
        let (subtree_wide, subtree_seen, subtree_ids) = demote(
            elem_forced_wide,
            &dirty.elem_zones,
            &subtree,
            ZoneReach::Subtree,
        );
        let (parent_wide, parent_seen, parent_ids) = demote(
            parent_forced_wide,
            &dirty.parent_zones,
            &parent,
            ZoneReach::Children,
        );
        let (parent_sub_wide, parent_sub_seen, parent_sub_ids) = demote(
            parent_forced_wide,
            &dirty.parent_zones,
            &parent_sub,
            ZoneReach::Subtree,
        );

        if elem_wide {
            wide.append(&mut elem);
        }
        if subtree_wide {
            wide.append(&mut subtree);
        }
        if parent_wide {
            wide.append(&mut parent);
        }
        if parent_sub_wide {
            wide.append(&mut parent_sub);
        }
        if !wide.is_empty() {
            wide.sort_unstable();
        }

        let rule_count = cached.cache.index.rules.len();
        if wide.len() * 2 > rule_count && rule_count >= 8 {
            if trace {
                eprintln!(
                    "[match-trace] WITHIN-REBUILD(wide-gate) root={} sig={sheet_sig:#x} wide={} rules={rule_count}",
                    root.index(),
                    wide.len()
                );
            }
            return rebuild(self, cached);
        }

        let no_pass2_work = wide.is_empty()
            && elem_ids.is_empty()
            && subtree_ids.is_empty()
            && parent_ids.is_empty()
            && parent_sub_ids.is_empty();
        if purge_seen.is_empty() && no_pass2_work {
            cached.subtree_count = cached.cached_nodes.len();
            let out = Arc::clone(&cached.cache.sets);
            self.set_within_match_cache(cached);
            #[cfg(test)]
            LAST_WITHIN_PATH.with(|c| c.set(Some(WithinSyncPath::Incremental(0))));
            return (out, prev_rev, prev_rev, 0);
        }

        let mut sets = Arc::unwrap_or_clone(cached.cache.sets);
        let cache_index = &cached.cache.index;
        let emit_scoped = wide.is_empty();

        if !purge_seen.is_empty() {
            if emit_scoped {
                let purged_slots: Vec<usize> = purge_seen.iter().copied().collect();
                on_patch(0, &purged_slots, &[], &[]);
            }
            if purge_seen.len() <= 16 {
                let mut purge_sorted: Vec<usize> = purge_seen.iter().copied().collect();
                purge_sorted.sort_unstable();
                for rule_hits in sets
                    .hits
                    .values_mut()
                    .chain(sets.pseudo_hits.values_mut().flat_map(|s| s.iter_mut()))
                {
                    purge_sorted_small(rule_hits, &purge_sorted);
                }
            } else {
                for rule_hits in sets
                    .hits
                    .values_mut()
                    .chain(sets.pseudo_hits.values_mut().flat_map(|s| s.iter_mut()))
                {
                    rule_hits.retain(|&(i, _)| !purge_seen.contains(&i));
                }
            }
        }
        if !attached.is_empty() {
            let mut new_hits = HashMap::new();
            let mut new_pseudo = HashMap::new();
            self.probe_elements_into(cache_index, attached, &mut new_hits, &mut new_pseudo);
            if emit_scoped {
                let mut add_norm: Vec<(usize, usize, u32)> = Vec::new();
                for (&ri, v) in &new_hits {
                    for &(hi, spec) in v {
                        add_norm.push((hi, ri, spec));
                    }
                }
                if !add_norm.is_empty() {
                    on_patch(2, &[], &[], &add_norm);
                }
                let mut add_p0: Vec<(usize, usize, u32)> = Vec::new();
                let mut add_p1: Vec<(usize, usize, u32)> = Vec::new();
                for (&ri, [a, b]) in &new_pseudo {
                    for &(hi, spec) in a {
                        add_p0.push((hi, ri, spec));
                    }
                    for &(hi, spec) in b {
                        add_p1.push((hi, ri, spec));
                    }
                }
                if !add_p0.is_empty() {
                    on_patch(3, &[], &[], &add_p0);
                }
                if !add_p1.is_empty() {
                    on_patch(4, &[], &[], &add_p1);
                }
            }
            for (ri, v) in new_hits {
                let dst = sets.hits.entry(ri).or_default();
                let need_sort = !dst.is_empty();
                dst.extend(v);
                if need_sort {
                    dst.sort_unstable_by_key(|&(i, _)| i);
                }
            }
            for (ri, [a, b]) in new_pseudo {
                let dst = sets.pseudo_hits.entry(ri).or_default();
                for (slot, v) in [a, b].into_iter().enumerate() {
                    if !v.is_empty() {
                        let need_sort = !dst[slot].is_empty();
                        dst[slot].extend(v);
                        if need_sort {
                            dst[slot].sort_unstable_by_key(|&(i, _)| i);
                        }
                    }
                }
            }
        }

        if !no_pass2_work {
            let empty_seen = FxHashSet::default();
            reprobe_rules_within(
                self,
                cache_index,
                &mut sets,
                root,
                &wide,
                true,
                &empty_seen,
                &[],
                false,
                &mut on_patch,
            );
            reprobe_rules_within(
                self,
                cache_index,
                &mut sets,
                root,
                &elem,
                false,
                &elem_seen,
                &elem_ids,
                emit_scoped,
                &mut on_patch,
            );
            reprobe_rules_within(
                self,
                cache_index,
                &mut sets,
                root,
                &subtree,
                false,
                &subtree_seen,
                &subtree_ids,
                emit_scoped,
                &mut on_patch,
            );
            reprobe_rules_within(
                self,
                cache_index,
                &mut sets,
                root,
                &parent,
                false,
                &parent_seen,
                &parent_ids,
                emit_scoped,
                &mut on_patch,
            );
            reprobe_rules_within(
                self,
                cache_index,
                &mut sets,
                root,
                &parent_sub,
                false,
                &parent_sub_seen,
                &parent_sub_ids,
                emit_scoped,
                &mut on_patch,
            );
        }

        if !purge_seen.is_empty() {
            sets.hits.retain(|_, v| !v.is_empty());
            sets.pseudo_hits
                .retain(|_, s| s.iter().any(|v| !v.is_empty()));
        } else {
            for &r in &affected {
                if sets.hits.get(&r).is_some_and(Vec::is_empty) {
                    sets.hits.remove(&r);
                }
                if sets
                    .pseudo_hits
                    .get(&r)
                    .is_some_and(|s| s.iter().all(Vec::is_empty))
                {
                    sets.pseudo_hits.remove(&r);
                }
            }
        }

        cached.subtree_count = cached.cached_nodes.len();
        let new_rev = super::next_match_set_rev();
        cached.cache.rev = new_rev;
        let out = Arc::new(sets);
        cached.cache.sets = Arc::clone(&out);
        self.set_within_match_cache(cached);
        #[cfg(test)]
        LAST_WITHIN_PATH.with(|c| c.set(Some(WithinSyncPath::Incremental(affected.len()))));
        if trace {
            eprintln!(
                "[match-trace] WITHIN-INC root={} sig={sheet_sig:#x} purged={} affected={}",
                root.index(),
                purge_seen.len(),
                affected.len()
            );
        }
        (out, prev_rev, new_rev, if emit_scoped { 1 } else { 2 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::{Attribute, NodeData, ShadowRootMode};
    use crate::tree_sink::parse_html;
    use diting_html5ever::{LocalName, Namespace, QualName, ns};

    fn mk_el(tag: &str, attrs: &[(&str, &str)]) -> NodeData {
        NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from(tag)),
            attrs: attrs
                .iter()
                .map(|(k, v)| Attribute {
                    name: QualName::new(None, Namespace::default(), LocalName::from(*k)),
                    value: (*v).to_string(),
                })
                .collect(),
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        }
    }

    fn mk_text(s: &str) -> NodeData {
        NodeData::Text {
            contents: s.to_string(),
        }
    }

    fn build_host_and_iframe() -> (DomTree, NodeId, NodeId) {
        let mut pad = String::new();
        for i in 0..40 {
            pad.push_str(&format!("<p class=\"main-pad\">m{i}</p>"));
        }
        let tree = parse_html(&format!(
            r#"<!DOCTYPE html><html><body>
                <div id="main-box" class="card"><span class="m">host</span></div>
                {pad}
            </body></html>"#
        ));
        let iframe_root = tree.new_node(mk_el("html", &[("data-frame", "1")]));
        tree.set_subdoc_root(iframe_root, true);
        let iframe_body = tree.new_node(mk_el("body", &[]));
        tree.append_child(iframe_root, iframe_body);
        (tree, iframe_root, iframe_body)
    }

    #[test]
    fn subdoc_root_matches_css_root_rule_in_uncached_and_incremental() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        let child = tree.new_node(mk_el("div", &[("class", "box")]));
        tree.append_child(iframe_body, child);

        let sels = [":root", ":root[data-frame='1']", ":root .box", ".box"];

        // Uncached path (`probe.rs` fix): `:root` must match `iframe_root`.
        let fresh = tree.rule_match_sets_within(&sels, &[iframe_root]);
        assert_eq!(
            fresh
                .hits
                .get(&0)
                .map(|v| v.iter().map(|&(i, _)| i).collect::<Vec<_>>()),
            Some(vec![iframe_root.index()]),
            ":root must match subdoc_root"
        );
        assert_eq!(
            fresh
                .hits
                .get(&1)
                .map(|v| v.iter().map(|&(i, _)| i).collect::<Vec<_>>()),
            Some(vec![iframe_root.index()]),
            ":root[data-frame='1'] must match subdoc_root"
        );
        assert_eq!(
            fresh
                .hits
                .get(&2)
                .map(|v| v.iter().map(|&(i, _)| i).collect::<Vec<_>>()),
            Some(vec![child.index()]),
            ":root .box must match child inside subdoc_root"
        );

        // Incremental path must match bit-for-bit.
        let inc0 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ColdBuild)
        );
        assert_eq!(*inc0, fresh);

        // Attribute mutation on subdoc_root updates `:root[data-frame='1']` incrementally.
        tree.set_attribute_noted(iframe_root, "data-frame", "2");
        let inc1 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(*inc1, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!inc1.hits.contains_key(&1));
        assert!(inc1.hits.contains_key(&0));

        // Deactivating subdoc_root evicts the cache and stops matching `:root`.
        tree.set_subdoc_root(iframe_root, false);
        assert!(!tree.has_within_match_cache());
        let inc2 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ColdBuild)
        );
        assert_eq!(*inc2, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!inc2.hits.contains_key(&0));
    }

    #[test]
    fn within_incremental_bit_for_bit_parity_across_all_mutations() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        // Pad iframe so small mutations stay well under the 25% incremental budget.
        for i in 0..80 {
            let p = tree.new_node(mk_el("p", &[("class", "pad")]));
            let t = tree.new_node(mk_text(&format!("p{i}")));
            tree.append_child(p, t);
            tree.append_child(iframe_body, p);
        }

        let wrap = tree.new_node(mk_el("section", &[("id", "wrap"), ("class", "alpha")]));
        let item1 = tree.new_node(mk_el("div", &[("class", "item first"), ("data-k", "1")]));
        let item2 = tree.new_node(mk_el("div", &[("class", "item"), ("data-k", "2")]));
        let item3 = tree.new_node(mk_el("div", &[("class", "item")]));
        let empty_box = tree.new_node(mk_el("span", &[("class", "empty-box")]));
        let chk = tree.new_node(mk_el("input", &[("type", "checkbox")]));
        let btn = tree.new_node(mk_el("button", &[("class", "btn")]));

        tree.append_child(iframe_body, wrap);
        tree.append_child(wrap, item1);
        tree.append_child(wrap, item2);
        tree.append_child(wrap, item3);
        tree.append_child(wrap, empty_box);
        tree.append_child(wrap, chk);
        tree.append_child(wrap, btn);

        let sels = [
            ":root",
            "#wrap",
            ".alpha .item",
            ".first + .item",
            ".item:nth-child(2)",
            ".item:last-child",
            "span.empty-box:empty",
            "[data-k='1']",
            "[data-k='9']",
            "section:has(.mark)",
            "button:hover",
            "input:checked",
            ".item::before",
            ".pad",
            ".u0",
            ".u1",
            ".u2",
            ".u3",
            ".u4",
            ".u5",
        ];

        let check = |label: &str, expect_incremental: bool| {
            let got = tree.rule_match_sets_within_incremental(&sels, iframe_root, 42);
            let fresh = tree.rule_match_sets_within(&sels, &[iframe_root]);
            assert_eq!(*got, fresh, "parity mismatch after: {label}");
            if expect_incremental {
                assert!(
                    matches!(
                        LAST_WITHIN_PATH.with(|c| c.get()),
                        Some(WithinSyncPath::Incremental(_))
                    ),
                    "expected incremental path after {label}, got {:?}",
                    LAST_WITHIN_PATH.with(|c| c.get())
                );
            }
            got
        };

        // Cold build.
        let s0 = check("cold build", false);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ColdBuild)
        );

        // Zero-dirty hit: O(1) Arc::ptr_eq.
        let s0_again = tree.rule_match_sets_within_incremental(&sels, iframe_root, 42);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ZeroDirtyHit)
        );
        assert!(Arc::ptr_eq(&s0, &s0_again));

        // 1. Class write (subject + descendant + sibling combinator).
        tree.set_attribute_noted(wrap, "class", "beta");
        check("wrap class alpha->beta", true);
        tree.set_attribute_noted(wrap, "class", "alpha");
        check("wrap class beta->alpha", true);

        // 2. ID write.
        tree.set_attribute_noted(wrap, "id", "wrap2");
        check("id wrap->wrap2", true);
        tree.set_attribute_noted(wrap, "id", "wrap");
        check("id wrap2->wrap", true);

        // 3. Attribute write (`[data-k]`).
        tree.set_attribute_noted(item1, "data-k", "9");
        check("attr data-k 1->9", true);

        // 4. `:has(.mark)` flip via class write on descendant.
        tree.set_attribute_noted(item3, "class", "item mark");
        let s_has = check("add .mark for :has", true);
        assert!(s_has.hits.contains_key(&9), "section:has(.mark) must match");
        tree.set_attribute_noted(item3, "class", "item");
        let s_no_has = check("remove .mark for :has", true);
        assert!(
            !s_no_has.hits.contains_key(&9),
            "section:has(.mark) must clear"
        );

        // 5. Text mutation (`:empty`).
        let txt = tree.new_node(mk_text(""));
        tree.append_child(empty_box, txt);
        check("append empty text", true);
        tree.append_text(empty_box, "hello");
        let s_nonempty = check("append_text non-empty", true);
        assert!(!s_nonempty.hits.contains_key(&6), ":empty must clear");
        tree.with_node_mut(txt, |n| {
            if let NodeData::Text { contents } = &mut n.data {
                contents.clear();
            }
        });
        tree.note_text_change(txt);
        let s_empty = check("note_text_change back to empty", true);
        assert!(s_empty.hits.contains_key(&6), ":empty must restore");

        // 6. Sibling insertion (`insert_before`) and removal (`remove`) affecting `:nth-child` / `+`.
        let inserted = tree.new_node(mk_el("div", &[("class", "item first")]));
        tree.insert_before(item1, inserted);
        check("insert_before item1", true);
        tree.remove(inserted);
        check("remove inserted", true);

        // 7. State bits (`:hover`) and live control state (`:checked`).
        tree.set_hovered_node(Some(btn));
        let s_hov = check("set_hovered_node btn", true);
        assert!(s_hov.hits.contains_key(&10), "button:hover must match");
        tree.set_hovered_node(None);
        let s_no_hov = check("clear hovered", true);
        assert!(!s_no_hov.hits.contains_key(&10));

        tree.with_node_mut(chk, |n| {
            if let NodeData::Element { live_checked, .. } = &mut n.data {
                *live_checked = Some(true);
            }
        });
        tree.note_live_change();
        let s_chk = check("live_checked = true", true);
        assert!(s_chk.hits.contains_key(&11), "input:checked must match");

        // 8. Forced full rebuild (`note_restyle`) reuses compiled RuleIndex without recompilation.
        tree.note_restyle(wrap);
        let s_rebuilt = tree.rule_match_sets_within_incremental(&sels, iframe_root, 42);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::RebuildReuseIndex)
        );
        assert_eq!(
            *s_rebuilt,
            tree.rule_match_sets_within(&sels, &[iframe_root])
        );
    }

    #[test]
    fn main_doc_and_iframe_dirty_stamps_are_completely_isolated() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        let iframe_el = tree.new_node(mk_el("div", &[("class", "card")]));
        tree.append_child(iframe_body, iframe_el);

        let main_sels = [".card", ".hot", ".m"];
        let iframe_sels = [".card", ".hot", ":root", "div:has(.hot)"];

        // Prime both main-doc and iframe caches.
        let m0 = tree.rule_match_sets_incremental(&main_sels, 1);
        let f0 = tree.rule_match_sets_within_incremental(&iframe_sels, iframe_root, 2);
        assert!(!tree.match_dirty_any());
        assert!(!tree.within_match_dirty_any());

        // Mutate iframe ONLY: both dirty registries are stamped, main-doc sync
        // must NOT steal iframe's dirty stamps!
        tree.set_attribute_noted(iframe_el, "class", "card hot");
        assert!(tree.match_dirty_any());
        assert!(tree.within_match_dirty_any());

        let m1 = tree.rule_match_sets_incremental(&main_sels, 1);
        assert_eq!(*m1, tree.rule_match_sets(&main_sels));
        assert!(!tree.match_dirty_any(), "main sync consumed match_dirty");
        assert!(
            tree.within_match_dirty_any(),
            "main sync MUST NOT steal within_match_dirty!"
        );

        let f1 = tree.rule_match_sets_within_incremental(&iframe_sels, iframe_root, 2);
        assert_eq!(
            *f1,
            tree.rule_match_sets_within(&iframe_sels, &[iframe_root])
        );
        assert!(f1.hits.contains_key(&1), "iframe .hot must match");
        assert!(!tree.within_match_dirty_any());

        // Mutate main-doc ONLY: iframe sync must skip outside-only mutations
        // in O(stamps) (Arc::ptr_eq!) AND must NOT steal main-doc dirty stamps!
        let main_box = tree.get_element_by_id("main-box").unwrap();
        tree.set_attribute_noted(main_box, "class", "card hot");
        assert!(tree.match_dirty_any());
        assert!(tree.within_match_dirty_any());

        let f2 = tree.rule_match_sets_within_incremental(&iframe_sels, iframe_root, 2);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::OutsideSkipHit)
        );
        assert!(
            Arc::ptr_eq(&f1, &f2),
            "main-doc-only edit must reuse iframe Arc"
        );
        assert!(
            tree.match_dirty_any(),
            "iframe sync MUST NOT steal main-doc match_dirty!"
        );

        let m2 = tree.rule_match_sets_incremental(&main_sels, 1);
        assert_eq!(*m2, tree.rule_match_sets(&main_sels));
        assert!(m2.hits.contains_key(&1), "main-doc .hot must still be seen");
        assert_ne!(*m0, *m2);
        assert_ne!(*f0, *f1);
    }

    #[test]
    fn nested_shadow_dom_inside_subdoc_root_matches_and_updates_incrementally() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        for _ in 0..50 {
            let p = tree.new_node(mk_el("p", &[("class", "pad")]));
            tree.append_child(iframe_body, p);
        }

        let host1 = tree.new_node(mk_el("x-outer", &[("class", "h1")]));
        tree.append_child(iframe_body, host1);
        let sr1 = tree
            .attach_shadow_root(host1, ShadowRootMode::Open)
            .unwrap();
        let host2 = tree.new_node(mk_el("x-inner", &[("class", "h2")]));
        tree.append_child(sr1, host2);
        let sr2 = tree
            .attach_shadow_root(host2, ShadowRootMode::Open)
            .unwrap();
        let leaf = tree.new_node(mk_el("span", &[("class", "deep")]));
        tree.append_child(sr2, leaf);

        let sels = [
            ":root", ".h1", ".h2", ".deep", ".deep2", ".pad", ".u0", ".u1", ".u2", ".u3",
        ];

        // Cold build must reach both level-1 and level-2 nested shadow descendants.
        let s0 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 7);
        let fresh0 = tree.rule_match_sets_within(&sels, &[iframe_root]);
        assert_eq!(*s0, fresh0);
        assert_eq!(
            s0.hits
                .get(&3)
                .map(|v| v.iter().map(|&(i, _)| i).collect::<Vec<_>>()),
            Some(vec![leaf.index()]),
            "nested shadow descendant .deep must match"
        );

        // Class mutation inside nested shadow root updates incrementally.
        tree.set_attribute_noted(leaf, "class", "deep2");
        let s1 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 7);
        assert!(matches!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::Incremental(_))
        ));
        assert_eq!(*s1, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!s1.hits.contains_key(&3));
        assert!(s1.hits.contains_key(&4));

        // Appending a new sibling inside nested shadow root updates incrementally.
        let leaf2 = tree.new_node(mk_el("span", &[("class", "deep")]));
        tree.append_child(sr2, leaf2);
        let s2 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 7);
        assert!(matches!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::Incremental(_))
        ));
        assert_eq!(*s2, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(s2.hits.contains_key(&3));

        // Detaching outer host purges all nested shadow descendants cleanly.
        tree.detach(host1);
        let s3 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 7);
        assert_eq!(*s3, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!s3.hits.contains_key(&1));
        assert!(!s3.hits.contains_key(&2));
        assert!(!s3.hits.contains_key(&3));
        assert!(!s3.hits.contains_key(&4));

        // Re-attaching outer host restores all nested shadow descendants cleanly.
        tree.append_child(iframe_body, host1);
        let s4 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 7);
        assert_eq!(*s4, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(s4.hits.contains_key(&3));
        assert!(s4.hits.contains_key(&4));
    }

    #[test]
    fn within_cache_eviction_on_root_swap_remove_and_idle_clear() {
        let (tree, root1, body1) = build_host_and_iframe();
        let el1 = tree.new_node(mk_el("div", &[("class", "a")]));
        tree.append_child(body1, el1);

        let root2 = tree.new_node(mk_el("html", &[]));
        tree.set_subdoc_root(root2, true);
        let el2 = tree.new_node(mk_el("div", &[("class", "b")]));
        tree.append_child(root2, el2);

        let sels = [":root", ".a", ".b"];

        let r1 = tree.rule_match_sets_within_incremental(&sels, root1, 1);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ColdBuild)
        );
        assert!(tree.has_within_match_cache());
        assert_eq!(*r1, tree.rule_match_sets_within(&sels, &[root1]));

        // Swapping to root2 misses cache and builds for root2.
        let r2 = tree.rule_match_sets_within_incremental(&sels, root2, 1);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ColdBuild)
        );
        assert_eq!(*r2, tree.rule_match_sets_within(&sels, &[root2]));
        assert!(!r2.hits.contains_key(&1));
        assert!(r2.hits.contains_key(&2));

        // Removing active root2 evicts cache and clears within_match_dirty.
        tree.remove(root2);
        assert!(!tree.has_within_match_cache());
        assert!(!tree.within_match_dirty_any());

        // Rebuild on root1, then verify clear_idle_caches evicts it.
        let r1_again = tree.rule_match_sets_within_incremental(&sels, root1, 1);
        assert_eq!(*r1_again, *r1);
        assert!(tree.has_within_match_cache());
        tree.clear_idle_caches();
        assert!(!tree.has_within_match_cache());
        assert!(!tree.within_match_dirty_any());

        // Removing an ancestor container holding cached root also evicts it.
        let outer = tree.new_node(mk_el("div", &[]));
        let sub = tree.new_node(mk_el("section", &[("class", "a")]));
        tree.append_child(outer, sub);
        let _ = tree.rule_match_sets_within_incremental(&sels, sub, 9);
        assert!(tree.has_within_match_cache());
        tree.remove(outer);
        assert!(!tree.has_within_match_cache());
    }

    #[test]
    fn same_window_slot_recycle_mixed_mutations_fast_paths_and_quirks() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        for _ in 0..60 {
            let p = tree.new_node(mk_el("p", &[("class", "pad")]));
            tree.append_child(iframe_body, p);
        }
        let victim = tree.new_node(mk_el("div", &[("class", "old")]));
        let box_el = tree.new_node(mk_el("div", &[("class", "box")]));
        let text_host = tree.new_node(mk_el("span", &[("class", "t")]));
        tree.append_child(iframe_body, victim);
        tree.append_child(iframe_body, box_el);
        tree.append_child(iframe_body, text_host);

        let sels = [
            ".old",
            ".fresh",
            ".MixedCase",
            ".box > .child",
            "span.t:empty",
            ".pad",
            ".u0",
            ".u1",
            ".u2",
            ".u3",
        ];

        let s0 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // 1. Same-window remove + slot recycle inside iframe + main-doc noise.
        let victim_slot = victim.index();
        tree.remove(victim);
        let recycled = tree.new_node(mk_el("div", &[("class", "fresh")]));
        assert_eq!(recycled.index(), victim_slot);
        tree.append_child(iframe_body, recycled);
        let main_box = tree.get_element_by_id("main-box").unwrap();
        let main_extra = tree.new_node(mk_el("div", &[("class", "old")]));
        tree.append_child(main_box, main_extra);
        let s1 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert!(matches!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::Incremental(_))
        ));
        assert_eq!(*s1, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(!s1.hits.contains_key(&0), "freed .old must purge");
        assert!(s1.hits.contains_key(&1), "recycled .fresh must match");

        // 2. Fast mutation paths inside iframe: set_attribute_fast,
        //    append_child_detached_fast, splice_fragment_children,
        //    set_element_text_single_borrow.
        let _ = tree.set_attribute_fast(recycled, "class", "mixedcase", false, false);
        let s2 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(*s2, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(
            !s2.hits.contains_key(&2),
            "no-quirks .MixedCase must not match mixedcase"
        );

        let fast_child = tree.new_node(mk_el("div", &[("class", "child")]));
        assert!(tree.append_child_detached_fast(box_el, fast_child, true));
        let s3 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(*s3, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(s3.hits.contains_key(&3));

        let frag = tree.new_node(NodeData::DocumentFragment);
        let spliced = tree.new_node(mk_el("div", &[("class", "child")]));
        tree.append_child(frag, spliced);
        assert!(tree.splice_fragment_children(box_el, frag));
        let s4 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(*s4, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert_eq!(s4.hits.get(&3).map(Vec::len), Some(2));

        let mut detached_text = Vec::new();
        assert_eq!(
            tree.set_element_text_single_borrow(
                text_host,
                "hi",
                &|_| false,
                true,
                &mut detached_text
            ),
            Some(false)
        );
        let s5 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(*s5, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(
            !s5.hits.contains_key(&4),
            ":empty must clear after fast text write"
        );

        // 3. Quirks mode flip invalidates compiled buckets and matches case-insensitively.
        tree.set_quirks(true);
        let s6 = tree.rule_match_sets_within_incremental(&sels, iframe_root, 1);
        assert_eq!(
            LAST_WITHIN_PATH.with(|c| c.get()),
            Some(WithinSyncPath::ColdBuild)
        );
        assert_eq!(*s6, tree.rule_match_sets_within(&sels, &[iframe_root]));
        assert!(
            s6.hits.contains_key(&2),
            "quirks .MixedCase must match mixedcase"
        );
    }

    #[test]
    fn non_detached_root_tracks_ancestor_attribute_changes() {
        let tree = parse_html(
            r#"<!DOCTYPE html><html><body>
                <div id="outer" class="light">
                    <section id="sub"><span class="lbl">hi</span></section>
                </div>
            </body></html>"#,
        );
        let outer = tree.get_element_by_id("outer").unwrap();
        let sub = tree.get_element_by_id("sub").unwrap();
        let sels = [".dark .lbl", ".lbl"];

        let s0 = tree.rule_match_sets_within_incremental(&sels, sub, 1);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[sub]));
        assert!(!s0.hits.contains_key(&0));

        tree.set_attribute_noted(outer, "class", "dark");
        let s1 = tree.rule_match_sets_within_incremental(&sels, sub, 1);
        assert_eq!(*s1, tree.rule_match_sets_within(&sels, &[sub]));
        assert!(
            s1.hits.contains_key(&0),
            "ancestor .dark flip must update connected subroot"
        );
    }

    #[test]
    fn within_incremental_patched_emits_exact_ops_and_small_purge_parity() {
        let (tree, iframe_root, iframe_body) = build_host_and_iframe();
        let mut nodes = Vec::new();
        // 10 groups of 8 rows so each parent group stays well under the 25%
        // incremental zone budget and sibling combinators stay scoped (mode 1).
        for g in 0..10 {
            let group = tree.new_node(mk_el("section", &[("class", "grp")]));
            tree.append_child(iframe_body, group);
            for i in 0..8 {
                let cls = if (g * 8 + i) % 2 == 0 {
                    "row even"
                } else {
                    "row odd"
                };
                let n = tree.new_node(mk_el("div", &[("class", cls)]));
                tree.append_child(group, n);
                nodes.push(n);
            }
        }
        let sels = [
            ".row",
            ".even",
            ".odd",
            ".hot",
            ".hot::before",
            ".row + .hot",
        ];

        let (s0, prev0, rev0, mode0) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            42,
            |_, _, _, _| {},
        );
        assert_eq!(mode0, 2, "cold build must report mode 2");
        assert_eq!(prev0, 0);
        assert_ne!(rev0, 0);
        assert_eq!(*s0, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // Zero-dirty call reports mode 0 and unchanged rev.
        let (s_idle, p_idle, r_idle, m_idle) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            42,
            |_, _, _, _| {
                panic!("zero-dirty sync must not emit patch ops");
            },
        );
        assert_eq!(m_idle, 0);
        assert_eq!(p_idle, rev0);
        assert_eq!(r_idle, rev0);
        assert_eq!(*s_idle, *s0);

        // Single-node class mutation + pseudo appearance must emit scoped patch ops (mode 1)
        // and match cold `rule_match_sets_within` bit-for-bit.
        tree.set_attribute_noted(nodes[10], "class", "row even hot");
        let mut ops = Vec::new();
        let (s1, p1, r1, m1) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            42,
            |op, a1, a2, triples| ops.push((op, a1.len(), a2.len(), triples.len())),
        );
        assert_eq!(m1, 1, "scoped class edit must emit mode 1");
        assert_eq!(p1, rev0);
        assert_ne!(r1, rev0);
        assert!(!ops.is_empty());
        assert_eq!(*s1, tree.rule_match_sets_within(&sels, &[iframe_root]));

        // Single-node detach exercises the small-purge binary-search path.
        tree.detach(nodes[10]);
        let mut detach_ops = Vec::new();
        let (s2, p2, r2, m2) = tree.rule_match_sets_within_incremental_patched(
            &sels,
            iframe_root,
            42,
            |op, _, _, _| detach_ops.push(op),
        );
        assert_eq!(m2, 1);
        assert_eq!(p2, r1);
        assert_ne!(r2, r1);
        assert!(
            detach_ops.contains(&0),
            "detach must emit PurgeAll opcode 0"
        );
        assert_eq!(*s2, tree.rule_match_sets_within(&sels, &[iframe_root]));
    }
}
