//! Incremental shadow-root-scoped style recalculation for [`StyleTree`].
//!
//! Keeps outer-document rules isolated from shadow trees (W3C CSS Scoping L1
//! §3.1) and maintains per-`ShadowRoot` rule-bucket state so adding, mutating,
//! or removing shadow trees (e.g. Lit / WebComponents `<todo-item>` lists)
//! patches only the affected shadow roots in O(dirty) without rebuilding outer
//! styles, outer rule buckets, or unchanged sibling shadow roots.

use std::collections::HashMap;
use std::sync::Arc;

use diting_css::ParsedRule;
use diting_dom::selector::RuleMatchSets;
use diting_dom::tree::{DIRTY_LAYOUT_MASK, DIRTY_STYLE_MASK, DomTree, NodeId};
use rustc_hash::{FxHashMap, FxHashSet};

#[path = "style_tree_shadow_diff.rs"]
mod diff;
use diff::{
    PendingShadowDiff, ShadowGroupFlags, ShadowGroupId, all_pure_leaf_text_or_style_edits,
    all_sr_nodes_elem_structure_unchanged, collect_dead_styled_slots,
    collect_detached_styled_slots, collect_interaction_shadow_roots,
    diff_and_apply_shadow_root_hits, diff_and_patch_outer_sets, flush_pending_shadow_diffs,
    has_dirty_light_dom_self, host_context_ancestors_dirty_view, host_has_light_desc_dirty_view,
    host_parent_self_dirty_view, host_slotted_dirty_view, inspect_sr_own_scope_dirty,
    record_shadow_leaf_fps_for_nodes, rule_slice_has_relative_url, scan_group_flags,
    seed_shadow_leaf_fps, slot_has_outer_hit, snapshot_shadow_range, tag_shadow_spec_view,
    update_matched_slots_subset,
};

use crate::cascade::current_anim_custom_overrides;
use crate::cascade_walk::StyleShareCache;
use crate::style_memo::CachedNodeBuckets;
use crate::style_tree::{SharedStyleMap, StyleTree};
use crate::style_tree_full::{
    CompactRuleMap, ShareCacheEnvKey, compute_rules_env_fp, put_iframe_share_cache,
    take_iframe_share_cache,
};
use crate::style_tree_hash::{scan_sheet_features, synth_css_key};
use crate::style_tree_shadow::prune_purged_slots;
use crate::style_tree_var::mark_patch_touched_slots;

const MAX_SHADOW_COMBINED_EXTRA_RULES: usize = 8192;

/// One deduplicated shadow stylesheet group (matching `ConstructedSheetStore::collect_shadow_groups`).
pub struct ShadowStyleGroup<'a> {
    pub css_key: u64,
    pub rules: &'a [ParsedRule],
    pub roots: &'a [NodeId],
}

#[derive(Clone)]
struct ShadowGroupSlot {
    start: usize,
    end: usize,
    flags: ShadowGroupFlags,
}

#[inline]
fn get_group_slot(
    group_slots: &FxHashMap<u64, Vec<ShadowGroupSlot>>,
    gid: ShadowGroupId,
) -> Option<&ShadowGroupSlot> {
    group_slots.get(&gid.0).and_then(|v| v.get(gid.1 as usize))
}

struct ShadowRootEntry {
    host: NodeId,
    matched_slots: Vec<usize>,
    is_manual_slots: bool,
}

/// Persistent incremental state owned by [`StyleTree`] while shadow-scoped
/// stylesheets (`<style>` / `adoptedStyleSheets` inside ShadowRoots) are active.
pub(crate) struct ShadowIncState {
    combined_rules: Vec<ParsedRule>,
    outer_len: usize,
    outer_css_key: u64,
    outer_compact: CompactRuleMap,
    outer_match_key: u64,
    last_outer_sets: Arc<RuleMatchSets>,
    group_slots: FxHashMap<u64, Vec<ShadowGroupSlot>>,
    roots: FxHashMap<(NodeId, ShadowGroupId), ShadowRootEntry>,
    last_group_roots: Vec<(u64, Vec<NodeId>)>,
    active_tier_roots: Vec<(ShadowGroupId, Vec<NodeId>)>,
    active_root_count: usize,
    last_interaction: (
        Option<NodeId>,
        Option<NodeId>,
        Option<NodeId>,
        Option<NodeId>,
    ),
    last_css_target: String,
    had_multiple_shadows: bool,
    leaf_fps: FxHashMap<(NodeId, NodeId), (u64, bool)>,
    #[cfg(test)]
    last_batch_probed_roots: usize,
    #[cfg(test)]
    last_subset_probed_roots: usize,
    #[cfg(test)]
    cold_rebuild_count: usize,
}

impl StyleTree {
    /// Incrementally synchronize `self.styles` against outer document rules AND
    /// per-ShadowRoot scoped stylesheets (`<style>` + `adoptedStyleSheets`),
    /// skipping clean ShadowRoots in O(1) and keeping outer rules isolated.
    #[allow(clippy::too_many_arguments)]
    pub fn recalc_incremental_shadow_scoped(
        &mut self,
        tree: &DomTree,
        outer_rules: &[ParsedRule],
        shadow_groups: &[ShadowStyleGroup<'_>],
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        transitions: &[diting_css::CssTransition],
        viewport: (f32, f32),
        outer_css_key: Option<u64>,
    ) -> &SharedStyleMap {
        let any_non_empty_group = shadow_groups
            .iter()
            .any(|g| !g.rules.is_empty() && !g.roots.is_empty());
        if !any_non_empty_group {
            if self.shadow_inc.take().is_some() {
                self.buckets = None;
                self.css_key = None;
            }
            return self.recalc_incremental(
                tree,
                outer_rules,
                keyframes,
                css_time,
                transitions,
                viewport,
                outer_css_key,
            );
        }

        tree.enable_dirty_tracking();
        self.dirty_layout_nodes.clear();
        self.dirty_paint_nodes.clear();
        self.pure_live_check_nodes.clear();
        self.removed_nodes.clear();
        self.structural_change = false;
        self.full_rebuild_last_sync = false;
        self.last_incremental_visited = 0;

        let dom_tree_id = tree.tree_id();
        let mutate_gen = tree.mutation_epoch();
        let layout_epoch = tree.layout_epoch();
        let structure_epoch = tree.structure_epoch();
        let within_epoch = tree.within_epoch();
        let within_structure_epoch = tree.within_structure_epoch();
        let quirks = tree.is_quirks();
        let has_shadows = true;
        let viewport_bits = (viewport.0.to_bits(), viewport.1.to_bits());
        let registry = diting_css::props::registry_snapshot();
        let anim_custom_arc = current_anim_custom_overrides();
        let anim_custom = anim_custom_arc.as_deref();
        let root_anchor = self.within_root.unwrap_or_else(|| tree.document());

        let eff_outer_key = outer_css_key.filter(|&k| k != 0).unwrap_or_else(|| {
            let rh: Vec<(u64, u64)> = outer_rules
                .iter()
                .map(crate::style_memo::rule_fingerprint)
                .collect();
            let lr = diting_css::rule_layer_ranks(outer_rules);
            synth_css_key(&rh, &lr)
        });

        let cur_interaction = (
            tree.focused_node(),
            tree.hovered_node(),
            tree.active_node(),
            tree.active_control(),
        );
        let cur_target = tree.css_target();

        let is_warm = !self.styles.is_empty() && self.last_dom_tree_id == dom_tree_id;
        let can_incremental = is_warm
            && self.buckets.is_some()
            && self.viewport_bits == viewport_bits
            && self.registry == registry
            && self.last_quirks == quirks
            && self.last_has_shadows == has_shadows
            && !self.tree_has_counters_or_quotes
            && anim_custom.is_none()
            && !self.last_had_anim_custom
            && transitions.is_empty()
            && !self.last_had_transitions
            && self.shadow_inc.as_ref().is_some_and(|si| {
                si.outer_len == outer_rules.len()
                    && si.outer_css_key == eff_outer_key
                    && si.combined_rules.len() <= si.outer_len + MAX_SHADOW_COMBINED_EXTRA_RULES
            });

        if !can_incremental {
            return self.recalc_shadow_scoped_cold(
                tree,
                outer_rules,
                shadow_groups,
                keyframes,
                css_time,
                transitions,
                viewport,
                outer_css_key,
                eff_outer_key,
                registry,
                viewport_bits,
                quirks,
                anim_custom,
                cur_interaction,
                cur_target,
            );
        }

        let within_is_connected = self
            .within_root
            .is_some_and(|r| tree.shadow_including_root(r) == Some(tree.document()));
        let relevant_structure_changed = match self.within_root {
            None => structure_epoch != self.last_structure_epoch,
            Some(_) if within_is_connected => {
                structure_epoch != self.last_structure_epoch
                    || within_structure_epoch != self.last_within_structure_epoch
            }
            Some(_) => within_structure_epoch != self.last_within_structure_epoch,
        };
        if relevant_structure_changed {
            self.structural_change = true;
        }
        let relevant_epoch_unchanged = match self.within_root {
            None => {
                layout_epoch == self.last_layout_epoch
                    && structure_epoch == self.last_structure_epoch
            }
            Some(_) if within_is_connected => {
                layout_epoch == self.last_layout_epoch
                    && structure_epoch == self.last_structure_epoch
                    && within_epoch == self.last_within_epoch
                    && within_structure_epoch == self.last_within_structure_epoch
            }
            Some(_) => {
                within_epoch == self.last_within_epoch
                    && within_structure_epoch == self.last_within_structure_epoch
            }
        };

        let mut si = self.shadow_inc.take().expect("checked Some above");

        // Step 1: Check whether `shadow_groups` topology is unchanged (zero alloc).
        // When topology changed, append any brand-new shadow stylesheet groups to
        // the tail of `si.combined_rules` so all existing outer + shadow rule
        // indices stay 100% invariant (zero outer invalidation when `<todo-item>`
        // mounts!), and verify per-ShadowRoot cascade order remains strictly
        // increasing across all adopted/inline stylesheets on every ShadowRoot.
        let mut gi = 0usize;
        let mut groups_unchanged = true;
        for g in shadow_groups {
            if g.rules.is_empty() || g.roots.is_empty() {
                continue;
            }
            match si.last_group_roots.get(gi) {
                Some((k, rs)) if *k == g.css_key && rs.as_slice() == g.roots => gi += 1,
                _ => {
                    groups_unchanged = false;
                    break;
                }
            }
        }
        if gi != si.last_group_roots.len() {
            groups_unchanged = false;
        }

        let mut new_groups_appended = false;
        let mut incoming_pairs: FxHashSet<(NodeId, ShadowGroupId)> = FxHashSet::default();
        let mut active_srs: FxHashSet<NodeId> = FxHashSet::default();
        let incoming_root_count = if groups_unchanged {
            si.active_root_count
        } else {
            let mut rules_cap_ok = true;
            let mut last_start_by_sr: FxHashMap<NodeId, usize> = FxHashMap::default();
            let mut next_last_group_roots: Vec<(u64, Vec<NodeId>)> =
                Vec::with_capacity(shadow_groups.len());
            let mut next_tier_roots: Vec<(ShadowGroupId, Vec<NodeId>)> =
                Vec::with_capacity(shadow_groups.len());
            let mut tier_pos: FxHashMap<ShadowGroupId, usize> = FxHashMap::default();

            for g in shadow_groups {
                if g.rules.is_empty() || g.roots.is_empty() {
                    continue;
                }
                next_last_group_roots.push((g.css_key, g.roots.to_vec()));
                for &sr in g.roots {
                    let prev_start = last_start_by_sr.get(&sr).copied();
                    let found_tier = si.group_slots.get(&g.css_key).and_then(|slots| {
                        slots
                            .iter()
                            .position(|s| prev_start.is_none_or(|ps| s.start > ps))
                            .map(|ti| (ti as u16, slots[ti].start))
                    });
                    let (tier, chosen_start) = match found_tier {
                        Some(hit) => hit,
                        None => {
                            let existing_tiers = si.group_slots.get(&g.css_key).map_or(0, Vec::len);
                            if existing_tiers >= u16::MAX as usize
                                || si.combined_rules.len().saturating_add(g.rules.len())
                                    > si.outer_len + MAX_SHADOW_COMBINED_EXTRA_RULES
                            {
                                rules_cap_ok = false;
                                break;
                            }
                            // Preserve the cold-load `StyleShareCache` in the cross-iframe
                            // LRU right before `combined_rules` grows past `env.rules_len`.
                            if !new_groups_appended
                                && let Some(env) = self.share_cache_env.take()
                                && self.within_root.is_some()
                                && !self.sheet_has_relative_url
                                && !self.tree_has_inline_url
                                && let Some(sc) = self.share_cache.as_ref()
                            {
                                put_iframe_share_cache(env, sc.clone(), self.canon_hashes.clone());
                            }
                            let start = si.combined_rules.len();
                            si.combined_rules.extend_from_slice(g.rules);
                            let end = si.combined_rules.len();
                            let flags = si
                                .group_slots
                                .get(&g.css_key)
                                .and_then(|v| v.first())
                                .map_or_else(|| scan_group_flags(g.rules), |s| s.flags);
                            let slots = si.group_slots.entry(g.css_key).or_default();
                            let ti = slots.len() as u16;
                            slots.push(ShadowGroupSlot { start, end, flags });
                            if ti == 0 {
                                let (exp_inh, cust_inh, _) =
                                    scan_sheet_features(&si.combined_rules[start..end]);
                                if exp_inh && !self.sheet_has_explicit_inherit {
                                    self.sheet_has_explicit_inherit = true;
                                    if let Some(sc) = self.share_cache.as_mut() {
                                        sc.set_sheet_no_explicit_inherit(false);
                                    }
                                }
                                self.sheet_has_custom_inherit |= cust_inh;
                                if !self.sheet_has_relative_url
                                    && rule_slice_has_relative_url(&si.combined_rules[start..end])
                                {
                                    self.sheet_has_relative_url = true;
                                }
                            }
                            new_groups_appended = true;
                            (ti, start)
                        }
                    };
                    last_start_by_sr.insert(sr, chosen_start);
                    let gid: ShadowGroupId = (g.css_key, tier);
                    if incoming_pairs.insert((sr, gid)) {
                        active_srs.insert(sr);
                        let pos = *tier_pos.entry(gid).or_insert_with(|| {
                            let idx = next_tier_roots.len();
                            next_tier_roots.push((gid, Vec::new()));
                            idx
                        });
                        next_tier_roots[pos].1.push(sr);
                    }
                }
                if !rules_cap_ok {
                    break;
                }
            }
            if !rules_cap_ok {
                self.shadow_inc = Some(si);
                return self.recalc_shadow_scoped_cold(
                    tree,
                    outer_rules,
                    shadow_groups,
                    keyframes,
                    css_time,
                    transitions,
                    viewport,
                    outer_css_key,
                    eff_outer_key,
                    registry,
                    viewport_bits,
                    quirks,
                    anim_custom,
                    cur_interaction,
                    cur_target,
                );
            }
            if new_groups_appended {
                let new_len = si.combined_rules.len();
                let old_len = self.rule_hashes.len();
                if new_len > old_len {
                    self.rule_hashes.extend(
                        si.combined_rules[old_len..new_len]
                            .iter()
                            .map(crate::style_memo::rule_fingerprint),
                    );
                    self.layer_ranks = diting_css::rule_layer_ranks(&si.combined_rules);
                }
                self.rules_len = new_len;
                if let Some(b) = self.buckets.as_mut() {
                    b.set_rules_len(new_len);
                }
            }
            si.last_group_roots = next_last_group_roots;
            si.active_tier_roots = next_tier_roots;
            si.active_root_count = active_srs.len();
            si.active_root_count
        };

        // Step 2: Incrementally patch outer-document rule range `[0..outer_len)`.
        let outer_len = si.outer_len;
        let outer_sels = si
            .outer_compact
            .match_selectors(&si.combined_rules[..outer_len]);
        let expected_rev = self.buckets.as_ref().map(|b| b.match_rev);
        let mut patch_touched_slots: Vec<usize> = Vec::new();
        let mut purged_slots: Vec<usize> = Vec::new();
        let mut outer_host_slots_changed: Vec<usize> = Vec::new();
        let mut outer_patch_applied = false;
        let mut buckets = self.buckets.take().expect("checked Some above");
        let combined_ref = &si.combined_rules;
        let outer_compact_ref = &si.outer_compact;

        let mut apply_outer = |op: u8,
                               a1: &[usize],
                               a2: &[usize],
                               triples: &[(usize, usize, u32)]| {
            outer_patch_applied = true;
            match op {
                0 => {
                    buckets.purge_rule_range(a1, 0, outer_len);
                    purged_slots.extend_from_slice(a1);
                    patch_touched_slots.extend_from_slice(a1);
                    outer_host_slots_changed.extend_from_slice(a1);
                }
                1 => {
                    buckets.apply_patch_op_mapped(1, a1, a2, &[], combined_ref, outer_compact_ref);
                    patch_touched_slots.extend_from_slice(a2);
                    outer_host_slots_changed.extend_from_slice(a2);
                }
                2..=4 => {
                    buckets.apply_patch_op_mapped(
                        op,
                        &[],
                        &[],
                        triples,
                        combined_ref,
                        outer_compact_ref,
                    );
                    for &(s, _, _) in triples {
                        patch_touched_slots.push(s);
                        outer_host_slots_changed.push(s);
                    }
                }
                _ => {}
            }
        };

        let (outer_sets, outer_prev_rev, outer_new_rev, outer_mode) = match self.within_root {
            Some(root) => tree.rule_match_sets_within_outer_incremental_patched(
                &outer_sels,
                root,
                si.outer_match_key,
                &mut apply_outer,
            ),
            None => tree.rule_match_sets_incremental_patched(
                &outer_sels,
                si.outer_match_key,
                true,
                &mut apply_outer,
            ),
        };

        let outer_incremental_ok = matches!(
            (outer_mode, expected_rev),
            (0, Some(exp)) if exp == outer_new_rev
        ) || matches!(
            (outer_mode, expected_rev),
            (1, Some(exp)) if exp == outer_prev_rev
        );
        let mut outer_recovered = false;
        if outer_incremental_ok {
            if outer_mode == 1 {
                si.last_outer_sets = Arc::clone(&outer_sets);
            }
        } else {
            let max_outer_patch = self.styles.len().max(64) / 4 + 32;
            let recovered = !outer_patch_applied
                && diff_and_patch_outer_sets(
                    &si.last_outer_sets,
                    &outer_sets,
                    &si.outer_compact,
                    &si.combined_rules,
                    outer_len,
                    &mut buckets,
                    &mut patch_touched_slots,
                    &mut purged_slots,
                    &mut outer_host_slots_changed,
                    max_outer_patch,
                );
            if !recovered {
                self.buckets = Some(buckets);
                self.shadow_inc = Some(si);
                return self.recalc_shadow_scoped_cold(
                    tree,
                    outer_rules,
                    shadow_groups,
                    keyframes,
                    css_time,
                    transitions,
                    viewport,
                    outer_css_key,
                    eff_outer_key,
                    registry,
                    viewport_bits,
                    quirks,
                    anim_custom,
                    cur_interaction,
                    cur_target,
                );
            }
            si.last_outer_sets = Arc::clone(&outer_sets);
            outer_recovered = true;
            if self.structural_change && has_dirty_light_dom_self(tree, root_anchor) {
                collect_detached_styled_slots(
                    tree,
                    self.within_root,
                    &self.styles,
                    &mut purged_slots,
                );
            }
        }

        // Step 3: Diff active `(ShadowRoot, (group_key, tier))` pairs and incrementally
        // patch ONLY removed, newly added, or dirty shadow roots — with zero
        // allocation when `shadow_groups` topology is unchanged from last sync!
        let nested_host_check = tree.shadow_root_count() > 1 || incoming_root_count > 1;
        let nested_transition = nested_host_check != si.had_multiple_shadows;
        si.had_multiple_shadows = nested_host_check;

        let mut interaction_dirty_srs = collect_interaction_shadow_roots(
            tree,
            si.last_interaction,
            cur_interaction,
            &si.last_css_target,
            &cur_target,
        );
        si.last_interaction = cur_interaction;
        si.last_css_target = cur_target;

        // If an outer rule hit flipped on a shadow host, mark its enclosing shadow root dirty.
        if nested_host_check && !outer_host_slots_changed.is_empty() {
            let view = tree.read_view();
            for &slot in &outer_host_slots_changed {
                if let Some(nid) = view.live_node_id_at_slot(slot)
                    && view.shadow_root(nid).is_some()
                {
                    let mut cur = view.get(nid).and_then(|n| n.parent);
                    let cap = view.node_slot_count().saturating_add(16);
                    for _ in 0..cap {
                        let Some(c) = cur else { break };
                        if view.shadow_host(c).is_some() {
                            interaction_dirty_srs.insert(c);
                            break;
                        }
                        cur = view.get(c).and_then(|n| n.parent);
                    }
                }
            }
        }

        let any_dom_style_dirty = tree.has_dirty_in_subtree(root_anchor, DIRTY_STYLE_MASK);
        let any_dom_layout_dirty = tree.has_dirty_in_subtree(root_anchor, DIRTY_LAYOUT_MASK);

        // 3a: Purge removed `(sr, gid)` pairs (skipped completely when `groups_unchanged`).
        let mut removed_pairs: Vec<(NodeId, ShadowGroupId)> = Vec::new();
        if !groups_unchanged {
            for &(sr, gid) in si.roots.keys() {
                if !incoming_pairs.contains(&(sr, gid)) {
                    removed_pairs.push((sr, gid));
                }
            }
            let mut purged_full_sr: FxHashSet<NodeId> = FxHashSet::default();
            let mut dirtied_removed_sr: FxHashSet<NodeId> = FxHashSet::default();
            let mut any_freed_removed_sr = false;
            for &(sr, gid) in &removed_pairs {
                if let Some(entry) = si.roots.remove(&(sr, gid)) {
                    if let Some(gs) = get_group_slot(&si.group_slots, gid) {
                        buckets.purge_rule_range(&entry.matched_slots, gs.start, gs.end);
                    }
                    purged_slots.extend_from_slice(&entry.matched_slots);
                    patch_touched_slots.extend_from_slice(&entry.matched_slots);
                    if !active_srs.contains(&sr) && purged_full_sr.insert(sr) {
                        si.leaf_fps.retain(|&(s, _), _| s != sr);
                        let view = tree.read_view();
                        if view.get(sr).is_none() {
                            any_freed_removed_sr = true;
                        } else {
                            let cap = view.node_slot_count().saturating_add(16);
                            let mut stack = vec![sr];
                            let mut steps = 0usize;
                            while let Some(id) = stack.pop() {
                                steps += 1;
                                if steps > cap {
                                    break;
                                }
                                let Some(n) = view.get(id) else { continue };
                                if n.is_element() {
                                    purged_slots.push(id.index());
                                    if let Some(inner_sr) = view.shadow_root(id) {
                                        stack.push(inner_sr);
                                    }
                                }
                                let mut c = n.first_child;
                                while let Some(cid) = c {
                                    stack.push(cid);
                                    c = view.get(cid).and_then(|cn| cn.next_sibling);
                                }
                            }
                        }
                    }
                    if dirtied_removed_sr.insert(sr) {
                        tree.mark_style_dirty(sr, true);
                        tree.mark_style_dirty(entry.host, false);
                    }
                }
            }
            if any_freed_removed_sr {
                collect_dead_styled_slots(tree, &self.styles, &mut purged_slots);
            }
        }

        // 3b: Partition active `(sr, gid)` pairs into O(1) clean skips,
        // element-scoped dirty-subset reprobes, or full shadow-root batch reprobes.
        let mut dirty_by_group: FxHashMap<ShadowGroupId, Vec<NodeId>> = FxHashMap::default();
        let mut newly_added_srs: Vec<(NodeId, NodeId)> = Vec::new();
        let mut pending_old_matched: FxHashMap<(NodeId, ShadowGroupId), Vec<usize>> =
            FxHashMap::default();
        let mut pending_diffs: Vec<PendingShadowDiff> = Vec::new();
        let mut subset_mutated = false;

        let skip_root_scan = groups_unchanged
            && !any_dom_style_dirty
            && !nested_transition
            && interaction_dirty_srs.is_empty()
            && !self.structural_change;

        #[cfg(test)]
        {
            si.last_batch_probed_roots = 0;
            si.last_subset_probed_roots = 0;
        }
        let mut full_reprobed_srs: FxHashSet<NodeId> = FxHashSet::default();
        let mut probed_small_nodes: Vec<(NodeId, Vec<NodeId>)> = Vec::new();
        let any_manual_slots =
            self.structural_change && si.roots.values().any(|e| e.is_manual_slots);

        if !skip_root_scan {
            type ShadowCandidate = (NodeId, ShadowGroupId, bool, bool, Option<Vec<NodeId>>);
            let mut candidates: Vec<ShadowCandidate> = Vec::new();
            {
                let view = tree.read_view();
                for &(gid, ref sr_list) in &si.active_tier_roots {
                    let Some(gslot) = get_group_slot(&si.group_slots, gid) else {
                        continue;
                    };
                    let flags = gslot.flags;
                    let self_mask = flags.self_match_mask();
                    let desc_mask = flags.desc_match_mask();
                    for &sr in sr_list {
                        let Some(host) = view.shadow_host(sr) else {
                            continue;
                        };
                        match si.roots.get(&(sr, gid)) {
                            None => {
                                newly_added_srs.push((sr, host));
                                candidates.push((sr, gid, false, true, None));
                            }
                            Some(entry) => {
                                let host_self_dirty = (view.dirty_bits(host) & self_mask) != 0;
                                let host_parent_dirty = flags.has_host_structural
                                    && host_parent_self_dirty_view(&view, host, self_mask);
                                let host_dirty = host_self_dirty
                                    || host_parent_dirty
                                    || (flags.has_host_has
                                        && host_has_light_desc_dirty_view(
                                            &view, host, self_mask, desc_mask,
                                        ));
                                let slotted_dirty = flags.has_slotted
                                    && ((entry.is_manual_slots && self.structural_change)
                                        || host_self_dirty
                                        || host_slotted_dirty_view(
                                            &view,
                                            host,
                                            self_mask,
                                            desc_mask,
                                            flags.has_slotted_complex,
                                            any_manual_slots,
                                        ));
                                let host_ctx_dirty = flags.has_host_context
                                    && if flags.has_host_context_complex {
                                        any_dom_style_dirty || self.structural_change
                                    } else {
                                        host_context_ancestors_dirty_view(&view, host, self_mask)
                                    };
                                let sr_scope = if flags.has_part {
                                    if (view.dirty_bits(sr) & (self_mask | desc_mask)) != 0 {
                                        diff::SrOwnScopeDirty::GeneralDirty
                                    } else {
                                        diff::SrOwnScopeDirty::Clean
                                    }
                                } else {
                                    inspect_sr_own_scope_dirty(&view, sr, self_mask, desc_mask)
                                };
                                let host_same = entry.host == host;
                                let inter_dirty = interaction_dirty_srs.contains(&sr);
                                let sr_dirty = !matches!(sr_scope, diff::SrOwnScopeDirty::Clean);
                                let mut needs_reprobe = !host_same
                                    || nested_transition
                                    || inter_dirty
                                    || sr_dirty
                                    || host_dirty
                                    || slotted_dirty
                                    || host_ctx_dirty;
                                if needs_reprobe
                                    && host_same
                                    && !nested_transition
                                    && !inter_dirty
                                    && !host_dirty
                                    && !slotted_dirty
                                    && !host_ctx_dirty
                                    && !flags.has_empty_or_live_text
                                    && !flags.has_style_attr_sel
                                    && let diff::SrOwnScopeDirty::SmallSelfDirty(ref dnodes) =
                                        sr_scope
                                    && all_pure_leaf_text_or_style_edits(
                                        &view,
                                        &self.meta,
                                        &si.leaf_fps,
                                        sr,
                                        dnodes,
                                    )
                                {
                                    // Blink StyleEngine leaf-text / inline-style fast skip:
                                    // zero selector rule in `sr` can change; `walk_incremental_roots`
                                    // updates inline style directly without selector probing.
                                    needs_reprobe = false;
                                }
                                if needs_reprobe {
                                    let can_subset = host_same
                                        && !nested_transition
                                        && !inter_dirty
                                        && !flags.has_slotted
                                        && !flags.has_host_context
                                        && !flags.has_part;
                                    let (sr_structural, small_nodes) = match sr_scope {
                                        diff::SrOwnScopeDirty::SmallSelfDirty(dnodes) => {
                                            let elem_struct_ok = self.structural_change
                                                && !host_dirty
                                                && !host_parent_self_dirty_view(
                                                    &view, host, self_mask,
                                                )
                                                && all_sr_nodes_elem_structure_unchanged(
                                                    &view,
                                                    &self.meta,
                                                    &si.leaf_fps,
                                                    sr,
                                                    &dnodes,
                                                );
                                            (
                                                self.structural_change && !elem_struct_ok,
                                                Some(dnodes),
                                            )
                                        }
                                        _ => (self.structural_change, None),
                                    };
                                    candidates.push((
                                        sr,
                                        gid,
                                        can_subset,
                                        sr_structural,
                                        small_nodes,
                                    ));
                                }
                            }
                        }
                    }
                }
            }

            let mut normal_triples: Vec<(usize, usize, u32)> = Vec::new();
            let mut before_triples: Vec<(usize, usize, u32)> = Vec::new();
            let mut after_triples: Vec<(usize, usize, u32)> = Vec::new();
            let mut subset_hit_slots: Vec<usize> = Vec::new();

            for (sr, gid, can_subset, sr_structural, small_nodes) in candidates {
                let Some(gslot) = get_group_slot(&si.group_slots, gid).cloned() else {
                    continue;
                };
                if can_subset && gslot.end > gslot.start {
                    let rules_len = gslot.end - gslot.start;
                    let first_sel = si.combined_rules[gslot.start].selector.as_str();
                    let last_sel = si.combined_rules[gslot.end - 1].selector.as_str();
                    let combined_ref = &si.combined_rules;
                    let mut handled_subset = false;
                    let ok = tree.try_probe_shadow_root_dirty_subset(
                        sr,
                        gid.0,
                        rules_len,
                        first_sel,
                        last_sel,
                        || {
                            combined_ref[gslot.start..gslot.end]
                                .iter()
                                .map(|r| r.selector.as_str())
                                .collect()
                        },
                        sr_structural,
                        gslot.flags.has_style_attr_sel,
                        |_host_id, probed_slots, hits, pseudo_hits| {
                            handled_subset = true;
                            if probed_slots.is_empty() {
                                // Clean ancestor shadow root (dirty bit came strictly
                                // from a nested shadow root): zero bucket work!
                                return;
                            }
                            #[cfg(test)]
                            {
                                si.last_subset_probed_roots += 1;
                            }
                            subset_mutated = true;
                            let old_snap = snapshot_shadow_range(
                                &buckets,
                                probed_slots,
                                gslot.start,
                                gslot.end,
                            );
                            buckets.purge_rule_range(probed_slots, gslot.start, gslot.end);
                            normal_triples.clear();
                            before_triples.clear();
                            after_triples.clear();
                            subset_hit_slots.clear();
                            {
                                let view = tree.read_view();
                                for (&local_ri, vec) in hits {
                                    let abs_ri = gslot.start + local_ri;
                                    for &(hi, spec) in vec {
                                        let tagged = tag_shadow_spec_view(
                                            &view,
                                            combined_ref,
                                            sr,
                                            abs_ri,
                                            hi,
                                            spec,
                                            nested_host_check,
                                            || slot_has_outer_hit(&buckets, outer_len, hi),
                                        );
                                        normal_triples.push((hi, abs_ri, tagged));
                                        subset_hit_slots.push(hi);
                                    }
                                }
                                for (&local_ri, [b_hits, a_hits]) in pseudo_hits {
                                    let abs_ri = gslot.start + local_ri;
                                    for &(hi, spec) in b_hits {
                                        let tagged = tag_shadow_spec_view(
                                            &view,
                                            combined_ref,
                                            sr,
                                            abs_ri,
                                            hi,
                                            spec,
                                            nested_host_check,
                                            || slot_has_outer_hit(&buckets, outer_len, hi),
                                        );
                                        before_triples.push((hi, abs_ri, tagged));
                                        subset_hit_slots.push(hi);
                                    }
                                    for &(hi, spec) in a_hits {
                                        let tagged = tag_shadow_spec_view(
                                            &view,
                                            combined_ref,
                                            sr,
                                            abs_ri,
                                            hi,
                                            spec,
                                            nested_host_check,
                                            || slot_has_outer_hit(&buckets, outer_len, hi),
                                        );
                                        after_triples.push((hi, abs_ri, tagged));
                                        subset_hit_slots.push(hi);
                                    }
                                }
                            }
                            if !normal_triples.is_empty() {
                                buckets.apply_patch_op(2, &[], &[], &normal_triples, combined_ref);
                            }
                            if !before_triples.is_empty() {
                                buckets.apply_patch_op(3, &[], &[], &before_triples, combined_ref);
                            }
                            if !after_triples.is_empty() {
                                buckets.apply_patch_op(4, &[], &[], &after_triples, combined_ref);
                            }
                            subset_hit_slots.sort_unstable();
                            subset_hit_slots.dedup();
                            if let Some(entry) = si.roots.get_mut(&(sr, gid)) {
                                update_matched_slots_subset(
                                    &mut entry.matched_slots,
                                    probed_slots,
                                    &subset_hit_slots,
                                );
                            }
                            pending_diffs.push(PendingShadowDiff {
                                start: gslot.start,
                                end: gslot.end,
                                old_snap,
                                new_slots: subset_hit_slots.clone(),
                            });
                        },
                    );
                    if ok && handled_subset {
                        if let Some(dnodes) = small_nodes {
                            probed_small_nodes.push((sr, dnodes));
                        }
                        continue;
                    }
                }

                if let Some(dnodes) = small_nodes {
                    probed_small_nodes.push((sr, dnodes));
                }
                if let Some(old_entry) = si.roots.remove(&(sr, gid)) {
                    pending_old_matched.insert((sr, gid), old_entry.matched_slots);
                }
                full_reprobed_srs.insert(sr);
                dirty_by_group.entry(gid).or_default().push(sr);
            }
        }

        // Fast Path 0: outer clean, zero shadow roots added/removed/dirty, zero DOM dirty.
        let shadow_mutated =
            !removed_pairs.is_empty() || !dirty_by_group.is_empty() || subset_mutated;
        if outer_mode == 0
            && !outer_recovered
            && !shadow_mutated
            && !any_dom_style_dirty
            && !any_dom_layout_dirty
            && relevant_epoch_unchanged
            && (!self.last_has_animation || self.last_css_time == css_time)
            && (self.always_check_nodes.is_empty() || mutate_gen == self.last_mutate_gen)
        {
            self.buckets = Some(buckets);
            self.shadow_inc = Some(si);
            self.last_mutate_gen = mutate_gen;
            self.last_css_time = css_time;
            return &self.styles;
        }

        // 3c: Batch-probe ONLY dirty/new shadow roots per group using dedicated
        // 64-entry shadow RuleIndex cache + cross-root descendant templates.
        if !full_reprobed_srs.is_empty() {
            si.leaf_fps
                .retain(|&(s, _), _| !full_reprobed_srs.contains(&s));
        }
        for (&gid, dirty_srs) in &dirty_by_group {
            let Some(gslot) = get_group_slot(&si.group_slots, gid).cloned() else {
                continue;
            };
            if gslot.end <= gslot.start {
                continue;
            }
            #[cfg(test)]
            {
                si.last_batch_probed_roots += dirty_srs.len();
            }
            let rules_len = gslot.end - gslot.start;
            let first_sel = si.combined_rules[gslot.start].selector.as_str();
            let last_sel = si.combined_rules[gslot.end - 1].selector.as_str();
            let combined_ref = &si.combined_rules;
            let mut normal_triples: Vec<(usize, usize, u32)> = Vec::new();
            let mut before_triples: Vec<(usize, usize, u32)> = Vec::new();
            let mut after_triples: Vec<(usize, usize, u32)> = Vec::new();
            let mut root_slots: Vec<usize> = Vec::new();
            tree.probe_shadow_roots_batch_fast(
                dirty_srs,
                gid.0,
                rules_len,
                first_sel,
                last_sel,
                || {
                    combined_ref[gslot.start..gslot.end]
                        .iter()
                        .map(|r| r.selector.as_str())
                        .collect()
                },
                |sr, host_id, hits, pseudo_hits| {
                    normal_triples.clear();
                    before_triples.clear();
                    after_triples.clear();
                    root_slots.clear();
                    {
                        let view = tree.read_view();
                        for (&local_ri, vec) in hits {
                            let abs_ri = gslot.start + local_ri;
                            for &(hi, spec) in vec {
                                let tagged = tag_shadow_spec_view(
                                    &view,
                                    combined_ref,
                                    sr,
                                    abs_ri,
                                    hi,
                                    spec,
                                    nested_host_check,
                                    || slot_has_outer_hit(&buckets, outer_len, hi),
                                );
                                normal_triples.push((hi, abs_ri, tagged));
                                root_slots.push(hi);
                            }
                        }
                        for (&local_ri, [b_hits, a_hits]) in pseudo_hits {
                            let abs_ri = gslot.start + local_ri;
                            for &(hi, spec) in b_hits {
                                let tagged = tag_shadow_spec_view(
                                    &view,
                                    combined_ref,
                                    sr,
                                    abs_ri,
                                    hi,
                                    spec,
                                    nested_host_check,
                                    || slot_has_outer_hit(&buckets, outer_len, hi),
                                );
                                before_triples.push((hi, abs_ri, tagged));
                                root_slots.push(hi);
                            }
                            for &(hi, spec) in a_hits {
                                let tagged = tag_shadow_spec_view(
                                    &view,
                                    combined_ref,
                                    sr,
                                    abs_ri,
                                    hi,
                                    spec,
                                    nested_host_check,
                                    || slot_has_outer_hit(&buckets, outer_len, hi),
                                );
                                after_triples.push((hi, abs_ri, tagged));
                                root_slots.push(hi);
                            }
                        }
                    }
                    root_slots.sort_unstable();
                    root_slots.dedup();
                    if let Some(old_matched) = pending_old_matched.remove(&(sr, gid)) {
                        normal_triples.sort_unstable_by_key(|&(s, ri, _)| (s, ri));
                        before_triples.sort_unstable_by_key(|&(s, ri, _)| (s, ri));
                        after_triples.sort_unstable_by_key(|&(s, ri, _)| (s, ri));
                        diff_and_apply_shadow_root_hits(
                            tree,
                            &self.meta,
                            &mut buckets,
                            combined_ref,
                            gslot.start,
                            gslot.end,
                            &old_matched,
                            &root_slots,
                            &normal_triples,
                            &before_triples,
                            &after_triples,
                            &mut purged_slots,
                            &mut patch_touched_slots,
                        );
                    } else {
                        if !normal_triples.is_empty() {
                            buckets.apply_patch_op(2, &[], &[], &normal_triples, combined_ref);
                        }
                        if !before_triples.is_empty() {
                            buckets.apply_patch_op(3, &[], &[], &before_triples, combined_ref);
                        }
                        if !after_triples.is_empty() {
                            buckets.apply_patch_op(4, &[], &[], &after_triples, combined_ref);
                        }
                        patch_touched_slots.extend_from_slice(&root_slots);
                    }
                    let is_manual_slots = tree.shadow_root_flags(sr).manual_slots;
                    {
                        let view = tree.read_view();
                        seed_shadow_leaf_fps(&view, sr, host_id, &root_slots, &mut si.leaf_fps);
                    }
                    si.roots.insert(
                        (sr, gid),
                        ShadowRootEntry {
                            host: host_id,
                            matched_slots: root_slots.clone(),
                            is_manual_slots,
                        },
                    );
                },
            );
        }
        if !probed_small_nodes.is_empty() {
            let view = tree.read_view();
            for (sr, dnodes) in &probed_small_nodes {
                record_shadow_leaf_fps_for_nodes(&view, *sr, dnodes, &mut si.leaf_fps);
            }
        }

        buckets.finalize_patched(outer_new_rev, outer_sets.hits.len());
        if !pending_diffs.is_empty() {
            flush_pending_shadow_diffs(&buckets, &pending_diffs, &mut patch_touched_slots);
        }

        // Step 4: Prune detached slots, mark touched/new shadow hosts dirty, and
        // run the O(dirty) incremental cascade DFS walk!
        let pre_prune_len = self.styles.len();
        if prune_purged_slots(
            tree,
            self.within_root,
            true,
            &mut purged_slots,
            &mut self.styles,
            &mut self.meta,
            &mut self.pseudo_nodes,
            &mut self.removed_nodes,
        ) {
            self.structural_change = true;
        }
        let patch_touched_in_scope = mark_patch_touched_slots(
            tree,
            &mut patch_touched_slots,
            &self.removed_nodes,
            &self.meta,
        );
        for (sr, host) in newly_added_srs {
            tree.mark_style_dirty(sr, true);
            tree.mark_style_dirty(host, false);
        }
        if !self.always_check_nodes.is_empty() {
            let meta = &self.meta;
            self.always_check_nodes.retain(|&nid| meta.contains(nid));
            for &nid in &self.always_check_nodes {
                tree.mark_style_dirty(nid, false);
            }
        }
        if self.last_has_animation && self.last_css_time != css_time {
            let meta = &self.meta;
            self.animated_nodes.retain(|&nid| meta.contains(nid));
            for &nid in &self.animated_nodes {
                tree.mark_style_dirty(nid, false);
            }
            self.last_has_animation = !self.animated_nodes.is_empty();
        }

        if !tree.has_dirty_in_subtree(root_anchor, DIRTY_STYLE_MASK) {
            self.buckets = Some(buckets);
            if self.within_root.is_some()
                && !tree.has_dirty_in_subtree(root_anchor, DIRTY_LAYOUT_MASK)
                && self.removed_nodes.is_empty()
                && !patch_touched_in_scope
                && !shadow_mutated
            {
                self.structural_change = false;
                self.record_dom_stamps(tree, css_time, true);
                self.shadow_inc = Some(si);
                return &self.styles;
            }
            if self.tree_has_slots && self.structural_change {
                let res = self.recalc_full_shared_with_buckets(
                    tree,
                    &si.combined_rules,
                    keyframes,
                    css_time,
                    transitions,
                    viewport,
                    anim_custom,
                    true,
                );
                let _ = res;
                self.shadow_inc = Some(si);
                return &self.styles;
            }
            self.record_dom_stamps(tree, css_time, true);
            if !self.removed_nodes.is_empty() {
                self.style_revision = self.style_revision.wrapping_add(1);
                self.layout_revision = self.layout_revision.wrapping_add(1);
            } else if self.structural_change {
                self.layout_revision = self.layout_revision.wrapping_add(1);
            }
            self.shadow_inc = Some(si);
            return &self.styles;
        }

        let root_nodes: Vec<NodeId> = match self.within_root {
            Some(root) if tree.with_node(root, |n| n.is_element()).unwrap_or(false) => vec![root],
            Some(root) => tree.children(root),
            None => tree.children(tree.document()),
        };
        let cache_persisted = self.share_cache.is_some();
        let mut share_cache = if cache_persisted {
            self.share_cache.take().unwrap_or_else(StyleShareCache::new)
        } else {
            StyleShareCache::new()
        };
        let mut visited = 0usize;
        let mut saw_animation = self.last_has_animation;
        let mut saw_counter_or_quote = false;
        let max_budget = pre_prune_len.max(64).saturating_mul(3) / 4 + 32;

        let walk_ok = self.walk_incremental_roots(
            tree,
            &si.combined_rules,
            &buckets,
            keyframes,
            css_time,
            viewport,
            true,
            &root_nodes,
            &mut share_cache,
            cache_persisted,
            &mut visited,
            max_budget,
            pre_prune_len,
            &mut saw_animation,
            &mut saw_counter_or_quote,
        );
        self.buckets = Some(buckets);
        if cache_persisted {
            self.share_cache = Some(share_cache);
        }
        self.last_incremental_visited = visited;

        if !walk_ok || saw_counter_or_quote {
            let _ = self.recalc_full_shared_with_buckets(
                tree,
                &si.combined_rules,
                keyframes,
                css_time,
                transitions,
                viewport,
                anim_custom,
                true,
            );
            self.shadow_inc = Some(si);
            return &self.styles;
        }

        tree.clear_dirty_subtree(root_anchor, DIRTY_STYLE_MASK);
        self.last_has_animation = saw_animation || !self.animated_nodes.is_empty();
        self.record_dom_stamps(tree, css_time, true);
        if !self.dirty_layout_nodes.is_empty()
            || !self.dirty_paint_nodes.is_empty()
            || !self.removed_nodes.is_empty()
        {
            self.style_revision = self.style_revision.wrapping_add(1);
        }
        if !self.dirty_layout_nodes.is_empty()
            || !self.removed_nodes.is_empty()
            || self.structural_change
        {
            self.layout_revision = self.layout_revision.wrapping_add(1);
        }
        self.shadow_inc = Some(si);
        &self.styles
    }

    #[allow(clippy::too_many_arguments)]
    fn recalc_shadow_scoped_cold(
        &mut self,
        tree: &DomTree,
        outer_rules: &[ParsedRule],
        shadow_groups: &[ShadowStyleGroup<'_>],
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        transitions: &[diting_css::CssTransition],
        viewport: (f32, f32),
        outer_css_key: Option<u64>,
        eff_outer_key: u64,
        registry: diting_css::props::RegistrySnapshot,
        viewport_bits: (u32, u32),
        quirks: bool,
        anim_custom: Option<&crate::cascade::AnimCustomOverrides>,
        cur_interaction: (
            Option<NodeId>,
            Option<NodeId>,
            Option<NodeId>,
            Option<NodeId>,
        ),
        cur_target: String,
    ) -> &SharedStyleMap {
        #[cfg(test)]
        let prev_cold_count = self
            .shadow_inc
            .as_ref()
            .map_or(0, |si| si.cold_rebuild_count);

        let total_shadow_rules: usize = shadow_groups.iter().map(|g| g.rules.len()).sum();
        let mut combined_rules = Vec::with_capacity(outer_rules.len() + total_shadow_rules);
        combined_rules.extend_from_slice(outer_rules);
        let outer_len = outer_rules.len();

        let mut group_slots: FxHashMap<u64, Vec<ShadowGroupSlot>> = FxHashMap::default();
        let mut active_tier_roots: Vec<(ShadowGroupId, Vec<NodeId>)> = Vec::new();
        let mut tier_pos: FxHashMap<ShadowGroupId, usize> = FxHashMap::default();
        let mut seen_pairs: FxHashSet<(NodeId, ShadowGroupId)> = FxHashSet::default();
        let mut last_start_by_sr: FxHashMap<NodeId, usize> = FxHashMap::default();
        let mut last_group_roots: Vec<(u64, Vec<NodeId>)> = Vec::new();
        let mut distinct_srs: FxHashSet<NodeId> = FxHashSet::default();
        for g in shadow_groups {
            if g.rules.is_empty() || g.roots.is_empty() {
                continue;
            }
            last_group_roots.push((g.css_key, g.roots.to_vec()));
            for &sr in g.roots {
                let prev_start = last_start_by_sr.get(&sr).copied();
                let found_tier = group_slots.get(&g.css_key).and_then(|slots| {
                    slots
                        .iter()
                        .position(|s| prev_start.is_none_or(|ps| s.start > ps))
                        .map(|ti| (ti as u16, slots[ti].start))
                });
                let (tier, chosen_start) = match found_tier {
                    Some(hit) => hit,
                    None => {
                        let start = combined_rules.len();
                        combined_rules.extend_from_slice(g.rules);
                        let end = combined_rules.len();
                        let flags = group_slots
                            .get(&g.css_key)
                            .and_then(|v| v.first())
                            .map_or_else(|| scan_group_flags(g.rules), |s| s.flags);
                        let slots = group_slots.entry(g.css_key).or_default();
                        let ti = slots.len() as u16;
                        slots.push(ShadowGroupSlot { start, end, flags });
                        (ti, start)
                    }
                };
                last_start_by_sr.insert(sr, chosen_start);
                let gid: ShadowGroupId = (g.css_key, tier);
                if seen_pairs.insert((sr, gid)) {
                    distinct_srs.insert(sr);
                    let pos = *tier_pos.entry(gid).or_insert_with(|| {
                        let idx = active_tier_roots.len();
                        active_tier_roots.push((gid, Vec::new()));
                        idx
                    });
                    active_tier_roots[pos].1.push(sr);
                }
            }
        }
        let active_root_count = distinct_srs.len();

        // Match outer document rules with compact unique-selector dedup + shadow isolation.
        let mut comb_rule_hashes: Vec<(u64, u64)> = Vec::with_capacity(combined_rules.len());
        comb_rule_hashes.extend(outer_rules.iter().map(crate::style_memo::rule_fingerprint));
        let (outer_compact, outer_feats) = CompactRuleMap::build(outer_rules, &comb_rule_hashes);
        let outer_sels = outer_compact.match_selectors(outer_rules);
        let outer_match_key = outer_compact.match_css_key(eff_outer_key);
        let (outer_sets, _, outer_rev, _) = match self.within_root {
            Some(root) => tree.rule_match_sets_within_outer_incremental_patched(
                &outer_sels,
                root,
                outer_match_key,
                |_, _, _, _| {},
            ),
            None => tree.rule_match_sets_incremental_patched(
                &outer_sels,
                outer_match_key,
                true,
                |_, _, _, _| {},
            ),
        };

        let nested_host_check = tree.shadow_root_count() > 1 || active_root_count > 1;
        let mut shadow_normal_rows: Vec<(usize, usize, u32)> = Vec::new();
        let mut shadow_pseudo_rows: [Vec<(usize, usize, u32)>; 2] = [Vec::new(), Vec::new()];
        // Track outer hits ONLY for shadow-host slots (typically <16 hosts)
        // instead of inserting every outer-document node into an FxHashSet.
        let mut outer_hit_slots: FxHashSet<usize> = FxHashSet::default();
        if nested_host_check {
            let mut host_slots: FxHashSet<usize> = FxHashSet::default();
            for &sr in &distinct_srs {
                if let Some(h) = tree.shadow_host(sr) {
                    host_slots.insert(h.index());
                }
            }
            if !host_slots.is_empty() {
                for hits in outer_sets.hits.values() {
                    for &(hi, _) in hits {
                        if host_slots.contains(&hi) {
                            outer_hit_slots.insert(hi);
                        }
                    }
                }
                for [b_hits, a_hits] in outer_sets.pseudo_hits.values() {
                    for &(hi, _) in b_hits.iter().chain(a_hits.iter()) {
                        if host_slots.contains(&hi) {
                            outer_hit_slots.insert(hi);
                        }
                    }
                }
            }
        }

        // Batch-probe every shadow group tier and populate per-`(ShadowRoot, gid)` entries.
        let mut roots: FxHashMap<(NodeId, ShadowGroupId), ShadowRootEntry> = FxHashMap::default();
        let mut leaf_fps: FxHashMap<(NodeId, NodeId), (u64, bool)> = FxHashMap::default();
        for &(gid, ref sr_list) in &active_tier_roots {
            let Some(gslot) = get_group_slot(&group_slots, gid) else {
                continue;
            };
            if gslot.end <= gslot.start {
                continue;
            }
            let rules_len = gslot.end - gslot.start;
            let first_sel = combined_rules[gslot.start].selector.as_str();
            let last_sel = combined_rules[gslot.end - 1].selector.as_str();
            let combined_ref = &combined_rules;
            tree.probe_shadow_roots_batch_fast(
                sr_list,
                gid.0,
                rules_len,
                first_sel,
                last_sel,
                || {
                    combined_ref[gslot.start..gslot.end]
                        .iter()
                        .map(|r| r.selector.as_str())
                        .collect()
                },
                |sr, host_id, hits, pseudo_hits| {
                    let mut matched_slots = Vec::new();
                    let view = tree.read_view();
                    for (&local_ri, vec) in hits {
                        let abs_ri = gslot.start + local_ri;
                        for &(hi, spec) in vec {
                            let tagged = tag_shadow_spec_view(
                                &view,
                                combined_ref,
                                sr,
                                abs_ri,
                                hi,
                                spec,
                                nested_host_check,
                                || outer_hit_slots.contains(&hi),
                            );
                            shadow_normal_rows.push((hi, abs_ri, tagged));
                            matched_slots.push(hi);
                        }
                    }
                    for (&local_ri, [b_hits, a_hits]) in pseudo_hits {
                        let abs_ri = gslot.start + local_ri;
                        for &(hi, spec) in b_hits {
                            let tagged = tag_shadow_spec_view(
                                &view,
                                combined_ref,
                                sr,
                                abs_ri,
                                hi,
                                spec,
                                nested_host_check,
                                || outer_hit_slots.contains(&hi),
                            );
                            shadow_pseudo_rows[0].push((hi, abs_ri, tagged));
                            matched_slots.push(hi);
                        }
                        for &(hi, spec) in a_hits {
                            let tagged = tag_shadow_spec_view(
                                &view,
                                combined_ref,
                                sr,
                                abs_ri,
                                hi,
                                spec,
                                nested_host_check,
                                || outer_hit_slots.contains(&hi),
                            );
                            shadow_pseudo_rows[1].push((hi, abs_ri, tagged));
                            matched_slots.push(hi);
                        }
                    }
                    matched_slots.sort_unstable();
                    matched_slots.dedup();
                    let is_manual_slots = tree.shadow_root_flags(sr).manual_slots;
                    {
                        let view = tree.read_view();
                        seed_shadow_leaf_fps(&view, sr, host_id, &matched_slots, &mut leaf_fps);
                    }
                    roots.insert(
                        (sr, gid),
                        ShadowRootEntry {
                            host: host_id,
                            matched_slots,
                            is_manual_slots,
                        },
                    );
                },
            );
        }

        let new_buckets = CachedNodeBuckets::build_from_outer_and_shadow_rows(
            eff_outer_key,
            &combined_rules,
            outer_len,
            outer_rev,
            &outer_sets,
            outer_compact.rule_to_compact_opt(),
            &shadow_normal_rows,
            &shadow_pseudo_rows,
        );

        // Initialize StyleTree metadata + cross-iframe persistent `StyleShareCache` LRU.
        self.return_share_cache_to_lru();
        let (sh_exp_inh, sh_cust_inh, _) = scan_sheet_features(&combined_rules[outer_len..]);
        let has_explicit_inherit = outer_feats.has_explicit_inherit || sh_exp_inh;
        let has_custom_inherit = outer_feats.has_custom_inherit || sh_cust_inh;
        let has_relative_url = outer_feats.has_relative_url
            || rule_slice_has_relative_url(&combined_rules[outer_len..]);
        comb_rule_hashes.extend(
            combined_rules[outer_len..]
                .iter()
                .map(crate::style_memo::rule_fingerprint),
        );
        let comb_layer_ranks = diting_css::rule_layer_ranks(&combined_rules);
        let env_key = if !has_relative_url {
            let rules_fp =
                compute_rules_env_fp(&combined_rules, &comb_rule_hashes, &comb_layer_ranks);
            Some(ShareCacheEnvKey {
                rules_len: combined_rules.len(),
                rules_fp,
                viewport_bits,
                registry: registry.clone(),
                quirks,
            })
        } else {
            None
        };
        let mut sc = if let Some(ref ek) = env_key
            && self.within_root.is_some()
            && let Some((sc, ch)) = take_iframe_share_cache(ek)
        {
            self.canon_hashes = ch;
            sc
        } else {
            self.canon_hashes.clear();
            StyleShareCache::new()
        };
        sc.set_sheet_no_explicit_inherit(!has_explicit_inherit);
        self.share_cache = Some(sc);
        self.share_cache_env = env_key;
        self.rule_hashes = comb_rule_hashes;
        self.layer_ranks = comb_layer_ranks;
        self.rules_len = combined_rules.len();
        self.css_key = outer_css_key;
        self.effective_css_key = eff_outer_key;
        self.compact_map = CompactRuleMap {
            is_identity: true,
            ..CompactRuleMap::default()
        };
        self.sheet_has_explicit_inherit = has_explicit_inherit;
        self.sheet_has_custom_inherit = has_custom_inherit;
        self.sheet_has_relative_url = has_relative_url;
        self.tree_has_inline_url = false;
        self.tree_has_counters_or_quotes = false;
        self.tree_has_slots = false;
        self.registry = registry;
        self.viewport_bits = viewport_bits;
        self.last_quirks = quirks;
        self.buckets = Some(new_buckets);

        let si = Box::new(ShadowIncState {
            combined_rules,
            outer_len,
            outer_css_key: eff_outer_key,
            outer_compact,
            outer_match_key,
            last_outer_sets: outer_sets,
            group_slots,
            roots,
            last_group_roots,
            active_tier_roots,
            active_root_count,
            last_interaction: cur_interaction,
            last_css_target: cur_target,
            had_multiple_shadows: nested_host_check,
            leaf_fps,
            #[cfg(test)]
            last_batch_probed_roots: 0,
            #[cfg(test)]
            last_subset_probed_roots: 0,
            #[cfg(test)]
            cold_rebuild_count: prev_cold_count + 1,
        });
        let _ = self.recalc_full_shared_with_buckets(
            tree,
            &si.combined_rules,
            keyframes,
            css_time,
            transitions,
            viewport,
            anim_custom,
            true,
        );
        self.shadow_inc = Some(si);
        &self.styles
    }
}

#[allow(dead_code)]
fn _keep_hashmap_used(_: &HashMap<usize, usize>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compute_styles_shadow_scoped_within_cached_shared;
    use diting_css::{CssMediaType, MediaOverrides, parse_stylesheet_full};
    use diting_dom::tree::{NodeData, ShadowRootMode};
    use diting_dom::tree_sink::parse_html;
    use diting_html5ever::{LocalName, QualName, ns};

    fn make_el(dom: &DomTree, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let id = dom.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from(tag)),
            attrs: Vec::new(),
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        for &(k, v) in attrs {
            dom.set_attribute_noted(id, k, v);
        }
        id
    }

    fn parse_rules(css: &str) -> Vec<ParsedRule> {
        parse_stylesheet_full(
            css,
            (800.0, 600.0),
            CssMediaType::Screen,
            &MediaOverrides::default(),
        )
        .0
    }

    fn assert_inc_matches_cold(
        st: &mut StyleTree,
        dom: &DomTree,
        root: NodeId,
        outer_rules: &[ParsedRule],
        groups: &[ShadowStyleGroup<'_>],
        label: &str,
    ) {
        let kf = diting_css::KeyframesMap::default();
        let inc = st
            .recalc_incremental_shadow_scoped(
                dom,
                outer_rules,
                groups,
                &kf,
                None,
                &[],
                (800.0, 600.0),
                Some(0xA11CE),
            )
            .clone();
        let mut combined = outer_rules.to_vec();
        let mut ranges: Vec<(usize, usize, Vec<NodeId>)> = Vec::new();
        for g in groups {
            if g.rules.is_empty() || g.roots.is_empty() {
                continue;
            }
            let s = combined.len();
            combined.extend_from_slice(g.rules);
            let e = combined.len();
            ranges.push((s, e, g.roots.to_vec()));
        }
        let cold = compute_styles_shadow_scoped_within_cached_shared(
            dom,
            &combined,
            &kf,
            None,
            root,
            &[],
            &ranges,
            (800.0, 600.0),
            None,
        );
        assert_eq!(inc.len(), cold.len(), "{label}: styled node count mismatch");
        for (nid, cs_cold) in &cold {
            let cs_inc = inc
                .get(nid)
                .unwrap_or_else(|| panic!("{label}: missing {nid:?}"));
            assert_eq!(
                cs_inc.display, cs_cold.display,
                "{label}: display mismatch at {nid:?}"
            );
            assert_eq!(
                cs_inc.color, cs_cold.color,
                "{label}: color mismatch at {nid:?}"
            );
            assert_eq!(
                cs_inc.text_decoration_line, cs_cold.text_decoration_line,
                "{label}: text-decoration mismatch at {nid:?}"
            );
        }
    }

    #[test]
    fn incremental_shadow_scoped_matches_cold_across_nested_hosts_tail_append_toggle_and_remove() {
        let dom = parse_html("<!doctype html><html><body></body></html>");
        let root = make_el(&dom, "html", &[]);
        let body = make_el(&dom, "body", &[]);
        let app = make_el(&dom, "todo-app", &[]);
        dom.append_child(root, body);
        dom.append_child(body, app);

        let app_sr = dom.attach_shadow_root(app, ShadowRootMode::Open).unwrap();
        let list = make_el(&dom, "ul", &[("class", "todo-list")]);
        let footer_host = make_el(&dom, "todo-footer", &[("class", "hidden")]);
        dom.append_child(app_sr, list);
        dom.append_child(app_sr, footer_host);
        let footer_sr = dom
            .attach_shadow_root(footer_host, ShadowRootMode::Open)
            .unwrap();
        let footer_inner = make_el(&dom, "footer", &[("class", "footer")]);
        let plain_unmatched = make_el(&dom, "span", &[]);
        dom.append_child(footer_sr, footer_inner);
        dom.append_child(footer_inner, plain_unmatched);

        let outer_rules = parse_rules("body { color: #111111; } .footer { color: #ff0000; }");
        let app_rules = parse_rules(":host { display: block; } .hidden { display: none; }");
        let footer_rules = parse_rules(":host { display: block; } .footer { color: #008800; }");
        let item_rules = parse_rules(
            ":host { display: block; } .toggle:checked + label { text-decoration: line-through; color: #999999; }",
        );

        let mut st = StyleTree::new(Some(root));
        let app_roots = [app_sr];
        let footer_roots = [footer_sr];
        // Step 1: Cold build — outer `.footer` must NOT leak into footer_sr, and
        // app_sr `.hidden` must override footer_sr `:host { display: block }` (Cascade L4 §6.1).
        let g1 = vec![
            ShadowStyleGroup {
                css_key: 11,
                rules: &app_rules,
                roots: &app_roots,
            },
            ShadowStyleGroup {
                css_key: 22,
                rules: &footer_rules,
                roots: &footer_roots,
            },
        ];
        assert_inc_matches_cold(&mut st, &dom, root, &outer_rules, &g1, "cold");
        assert_eq!(
            st.styles()[&footer_host].display,
            Some(diting_css::Display::None),
            "outer-shadow .hidden must beat inner-shadow :host display:block"
        );
        assert_eq!(
            st.styles()[&footer_inner].color,
            Some(diting_css::Color(0, 136, 0, 255)),
            "shadow .footer must override outer .footer isolation"
        );

        // Step 2: Show footer and tail-append 5 <todo-item> hosts with a brand-new shadow group.
        dom.set_attribute_noted(footer_host, "class", "");
        let mut item_hosts = Vec::new();
        let mut item_srs = Vec::new();
        let mut toggles = Vec::new();
        for _ in 0..5 {
            let h = make_el(&dom, "todo-item", &[]);
            dom.append_child(list, h);
            let sr = dom.attach_shadow_root(h, ShadowRootMode::Open).unwrap();
            let cb = make_el(&dom, "input", &[("class", "toggle"), ("type", "checkbox")]);
            let lbl = make_el(&dom, "label", &[]);
            dom.append_child(sr, cb);
            dom.append_child(sr, lbl);
            item_hosts.push(h);
            item_srs.push(sr);
            toggles.push(cb);
        }
        let g2 = vec![
            ShadowStyleGroup {
                css_key: 11,
                rules: &app_rules,
                roots: &app_roots,
            },
            ShadowStyleGroup {
                css_key: 22,
                rules: &footer_rules,
                roots: &footer_roots,
            },
            ShadowStyleGroup {
                css_key: 33,
                rules: &item_rules,
                roots: &item_srs,
            },
        ];
        assert_inc_matches_cold(&mut st, &dom, root, &outer_rules, &g2, "add-items");
        assert!(
            !st.full_rebuild_last_sync,
            "tail-appending shadow group must stay incremental"
        );

        // Step 3: Toggle live_checked on two items and mark them dirty.
        for &cb in &[toggles[1], toggles[3]] {
            dom.with_node_mut(cb, |n| n.set_live_checked(true));
            dom.mark_style_dirty(cb, true);
        }
        assert_inc_matches_cold(&mut st, &dom, root, &outer_rules, &g2, "toggle-checked");

        // Step 3b: Remove a matched child INSIDE a surviving ShadowRoot and
        // verify it is immediately pruned from `styles` and recorded in `removed_nodes`.
        dom.remove_child(footer_inner);
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &g2,
            "remove-inner-shadow-child",
        );
        assert!(!st.styles().contains_key(&footer_inner));
        assert!(!st.styles().contains_key(&plain_unmatched));

        // Step 4: Remove all <todo-item> hosts and footer_host; verify detached shadow nodes
        // (including `plain_unmatched` which matched zero shadow rules!) are pruned cleanly.
        for h in item_hosts {
            dom.remove_child(h);
        }
        dom.remove_child(footer_host);
        let g4 = vec![ShadowStyleGroup {
            css_key: 11,
            rules: &app_rules,
            roots: &app_roots,
        }];
        assert_inc_matches_cold(&mut st, &dom, root, &outer_rules, &g4, "remove-all");
        assert!(!st.styles().contains_key(&plain_unmatched));
        assert!(!st.styles().contains_key(&footer_inner));
    }

    #[test]
    fn wave24a_shadow_dirty_subset_skips_clean_siblings_and_dir_ltr_shares_style() {
        let dom = parse_html("<!DOCTYPE html><html><body><div id='app'></div></body></html>");
        let root = dom.query_selector("html").unwrap().unwrap();
        let app = dom.get_element_by_id("app").unwrap();

        // Outer Perf-Dashboard-like shell with 20 clean sibling cards + 1 nested chart shadow.
        let shell = make_el(&dom, "dash-shell", &[]);
        dom.append_child(app, shell);
        let shell_sr = dom.attach_shadow_root(shell, ShadowRootMode::Open).unwrap();
        let mut cards = Vec::new();
        for i in 0..20 {
            let c = make_el(&dom, "div", &[("class", "card")]);
            let s = make_el(&dom, "span", &[("class", "metric")]);
            dom.append_text(s, &format!("{i}"));
            dom.append_child(c, s);
            dom.append_child(shell_sr, c);
            cards.push((c, s));
        }
        let chart_host = make_el(&dom, "chart-panel", &[]);
        dom.append_child(shell_sr, chart_host);
        let chart_sr = dom
            .attach_shadow_root(chart_host, ShadowRootMode::Open)
            .unwrap();
        let tooltip = make_el(&dom, "span", &[("class", "tip")]);
        dom.append_child(chart_sr, tooltip);

        // Also mount 10 `<todo-item dir="ltr">` + 1 `dir="rtl"` + 1 `dir="auto"` hosts
        // to verify `StyleShareCache` shares `dir="ltr"` while preserving rtl/auto parity.
        let mut ltr_hosts = Vec::new();
        let mut item_srs = Vec::new();
        for _ in 0..10 {
            let h = make_el(&dom, "todo-item", &[("dir", "ltr")]);
            dom.append_child(app, h);
            let sr = dom.attach_shadow_root(h, ShadowRootMode::Open).unwrap();
            let li = make_el(&dom, "li", &[("class", "todo-item")]);
            let lbl = make_el(&dom, "label", &[]);
            dom.append_child(li, lbl);
            dom.append_child(sr, li);
            ltr_hosts.push(h);
            item_srs.push(sr);
        }
        let rtl_host = make_el(&dom, "todo-item", &[("dir", "rtl")]);
        let auto_host = make_el(&dom, "todo-item", &[("dir", "auto")]);
        dom.append_child(app, rtl_host);
        dom.append_child(app, auto_host);
        let rtl_sr = dom
            .attach_shadow_root(rtl_host, ShadowRootMode::Open)
            .unwrap();
        let auto_sr = dom
            .attach_shadow_root(auto_host, ShadowRootMode::Open)
            .unwrap();
        item_srs.push(rtl_sr);
        item_srs.push(auto_sr);

        let outer_rules = parse_rules("body { margin: 0; }");
        let shell_rules = parse_rules(
            ":host { display: block; } .card { padding: 4px; } .metric { color: #222; } .metric.hot { color: #d00; }",
        );
        let chart_rules = parse_rules(
            ":host { display: block; } .tip { color: #444; } .tip.show { color: #00f; }",
        );
        let item_rules = parse_rules(":host { display: block; } .todo-item { padding: 6px; }");

        let shell_roots = [shell_sr];
        let chart_roots = [chart_sr];
        let groups = vec![
            ShadowStyleGroup {
                css_key: 101,
                rules: &shell_rules,
                roots: &shell_roots,
            },
            ShadowStyleGroup {
                css_key: 202,
                rules: &chart_rules,
                roots: &chart_roots,
            },
            ShadowStyleGroup {
                css_key: 303,
                rules: &item_rules,
                roots: &item_srs,
            },
        ];

        let mut st = StyleTree::new(Some(root));
        assert_inc_matches_cold(&mut st, &dom, root, &outer_rules, &groups, "w24a-cold");

        // All 10 `<todo-item dir="ltr">` hosts must share the exact same `Arc<ComputedStyle>`,
        // while `dir="rtl"` stays distinct with `TextDirection::Rtl`.
        let first_ltr = &st.styles()[&ltr_hosts[0]];
        assert_eq!(first_ltr.direction, Some(diting_css::TextDirection::Ltr));
        for &h in &ltr_hosts[1..] {
            assert!(
                std::sync::Arc::ptr_eq(first_ltr, &st.styles()[&h]),
                "dir=\"ltr\" hosts must share Arc<ComputedStyle> via StyleShareCache"
            );
        }
        assert_eq!(
            st.styles()[&rtl_host].direction,
            Some(diting_css::TextDirection::Rtl)
        );
        assert!(!std::sync::Arc::ptr_eq(first_ltr, &st.styles()[&rtl_host]));

        // 1. Mutate ONLY `cards[5].1` (one metric span inside `shell_sr`):
        //    only the dirty path should be visited (<< 40 nodes inside `shell_sr`)!
        dom.set_attribute_noted(cards[5].1, "class", "metric hot");
        assert_inc_matches_cold(&mut st, &dom, root, &outer_rules, &groups, "w24a-1span");
        assert!(
            st.last_incremental_visited <= 12,
            "mutating 1 metric span inside 20-card ShadowRoot must skip clean siblings (visited={})",
            st.last_incremental_visited
        );

        // 2. Append a new element strictly inside nested `chart_sr`:
        //    outer `shell_sr` has ZERO locally-dirty elements -> clean cards skipped!
        let extra = make_el(&dom, "span", &[("class", "tip show")]);
        dom.append_child(chart_sr, extra);
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups,
            "w24a-nested-append",
        );
        assert!(
            st.last_incremental_visited <= 15,
            "appending inside nested chart_sr must not re-cascade outer shell_sr cards (visited={})",
            st.last_incremental_visited
        );
    }

    #[test]
    fn multi_adopted_sheets_per_shadow_root_incremental_parity() {
        let dom = parse_html("<!DOCTYPE html><html><body><div id='app'></div></body></html>");
        let root = dom.query_selector("html").unwrap().unwrap();
        let app = dom.get_element_by_id("app").unwrap();
        dom.detach(root);
        dom.set_subdoc_root(root, true);

        let list_host = make_el(&dom, "todo-list", &[]);
        dom.append_child(app, list_host);
        let list_sr = dom
            .attach_shadow_root(list_host, ShadowRootMode::Open)
            .unwrap();
        let ul = make_el(&dom, "ul", &[("class", "todo-list")]);
        dom.append_child(list_sr, ul);

        let outer_rules = parse_rules("body { margin: 0; }");
        let shared_rules = parse_rules("button { margin: 0; padding: 0; }");
        let list_rules = parse_rules(":host { display: block; } .todo-list { margin: 0; }");
        let item_rules = parse_rules(
            ":host { display: block; } label { display: block; color: #484848; } .completed label { color: #949494; text-decoration: line-through; } .destroy { display: none; } .edit { display: none; }",
        );
        let priority_rules =
            parse_rules(":host([data-priority=\"4\"]) > li { border-left: 2px solid #00f; }");

        let mut st = StyleTree::new(Some(root));
        // 1. Cold load: `todo-list` adopts 2 sheets (`shared_rules`, `list_rules`).
        {
            let shared_roots = [list_sr];
            let list_roots = [list_sr];
            let groups = vec![
                ShadowStyleGroup {
                    css_key: 10,
                    rules: &shared_rules,
                    roots: &shared_roots,
                },
                ShadowStyleGroup {
                    css_key: 20,
                    rules: &list_rules,
                    roots: &list_roots,
                },
            ];
            assert_inc_matches_cold(&mut st, &dom, root, &outer_rules, &groups, "multi-cold");
            // 2. Second sync with identical multi-sheet topology must be an O(1) no-op!
            assert_inc_matches_cold(&mut st, &dom, root, &outer_rules, &groups, "multi-noop");
            assert_eq!(
                st.last_incremental_visited, 0,
                "unchanged multi-sheet shadow roots must skip in O(1)"
            );
        }

        // 3. Incrementally add 5 `<todo-item>` shadow roots adopting 3 sheets EACH
        //    (`shared_rules`, `item_rules`, `priority_rules`).
        let mut items = Vec::new();
        for _ in 0..5 {
            let h = make_el(&dom, "todo-item", &[("data-priority", "4")]);
            dom.append_child(ul, h);
            let sr = dom.attach_shadow_root(h, ShadowRootMode::Open).unwrap();
            let li = make_el(&dom, "li", &[("class", "todo")]);
            let lbl = make_el(&dom, "label", &[]);
            let btn = make_el(&dom, "button", &[("class", "destroy")]);
            let inp = make_el(&dom, "input", &[("class", "edit")]);
            dom.append_child(li, lbl);
            dom.append_child(li, btn);
            dom.append_child(li, inp);
            dom.append_child(sr, li);
            items.push((h, sr, li, lbl, btn, inp));
        }
        let mut shared_roots = vec![list_sr];
        let mut item_roots = Vec::new();
        for &(_, sr, ..) in &items {
            shared_roots.push(sr);
            item_roots.push(sr);
        }
        let list_roots = [list_sr];
        let groups_with_items = vec![
            ShadowStyleGroup {
                css_key: 10,
                rules: &shared_rules,
                roots: &shared_roots,
            },
            ShadowStyleGroup {
                css_key: 20,
                rules: &list_rules,
                roots: &list_roots,
            },
            ShadowStyleGroup {
                css_key: 30,
                rules: &item_rules,
                roots: &item_roots,
            },
            ShadowStyleGroup {
                css_key: 40,
                rules: &priority_rules,
                roots: &item_roots,
            },
        ];
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups_with_items,
            "multi-add-items",
        );
        for &(_, _, _, lbl, btn, inp) in &items {
            assert_eq!(st.styles()[&btn].display, Some(diting_css::Display::None));
            assert_eq!(st.styles()[&inp].display, Some(diting_css::Display::None));
            assert_eq!(st.styles()[&lbl].display, Some(diting_css::Display::Block));
        }

        // 4. Mark all items completed (same topology -> `groups_unchanged == true`):
        //    must keep `.destroy`/`.edit` display:none AND update label text-decoration.
        for &(_, _, li, ..) in &items {
            dom.set_attribute_noted(li, "class", "todo completed");
        }
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups_with_items,
            "multi-complete-items",
        );
        for &(_, _, _, lbl, btn, inp) in &items {
            assert_eq!(st.styles()[&btn].display, Some(diting_css::Display::None));
            assert_eq!(st.styles()[&inp].display, Some(diting_css::Display::None));
            assert!(
                st.styles()[&lbl]
                    .text_decoration_line
                    .is_some_and(|d| d.line_through)
            );
        }

        // 5. Delete all `<todo-item>`s and verify clean removal of all 3 sheet entries per sr.
        for &(h, ..) in &items {
            dom.remove(h);
        }
        let shared_only_list = [list_sr];
        let groups_deleted = vec![
            ShadowStyleGroup {
                css_key: 10,
                rules: &shared_rules,
                roots: &shared_only_list,
            },
            ShadowStyleGroup {
                css_key: 20,
                rules: &list_rules,
                roots: &list_roots,
            },
        ];
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups_deleted,
            "multi-delete-items",
        );
    }

    #[test]
    fn wave25a_slotted_and_leaf_text_inline_style_scoped_invalidation() {
        let dom = parse_html("<!DOCTYPE html><html><body><div id='app'></div></body></html>");
        let root = dom.query_selector("html").unwrap().unwrap();
        let body = dom.query_selector("body").unwrap().unwrap();
        let app = dom.get_element_by_id("app").unwrap();

        // Outer shell with BOTH `::slotted` and `:host-context(.dark)`.
        let shell = make_el(&dom, "dash-shell", &[]);
        dom.append_child(app, shell);
        let shell_sr = dom.attach_shadow_root(shell, ShadowRootMode::Open).unwrap();
        let shell_slot = make_el(&dom, "slot", &[]);
        let shell_hdr = make_el(&dom, "div", &[("class", "hdr")]);
        dom.append_child(shell_sr, shell_hdr);
        dom.append_child(shell_sr, shell_slot);

        // 4 sibling `<metric-pane>` hosts (each with `::slotted(.item)` rules) as
        // light children of `shell` (slotted into `shell_slot`).
        let mut pane_srs = Vec::new();
        let mut pane_hosts = Vec::new();
        let mut pane_items = Vec::new();
        for i in 0..4 {
            let ph = make_el(&dom, "metric-pane", &[("class", "pane")]);
            let p_item = make_el(&dom, "div", &[("class", "item")]);
            dom.append_text(p_item, &format!("M{i}"));
            dom.append_child(ph, p_item);
            dom.append_child(shell, ph);
            let psr = dom.attach_shadow_root(ph, ShadowRootMode::Open).unwrap();
            let pslot = make_el(&dom, "slot", &[]);
            let pcard = make_el(&dom, "div", &[("class", "card")]);
            dom.append_child(psr, pcard);
            dom.append_child(pcard, pslot);
            pane_hosts.push(ph);
            pane_srs.push(psr);
            pane_items.push(p_item);
        }

        // Chart host slotted as a light child of `shell`, with its OWN `::slotted`
        // rule AND `_annotationLabel` tooltip leaf inside `chart_sr`.
        let chart_host = make_el(&dom, "time-series-chart", &[("class", "pane")]);
        let legend = make_el(&dom, "span", &[("class", "legend")]);
        dom.append_child(chart_host, legend);
        dom.append_child(shell, chart_host);
        let chart_sr = dom
            .attach_shadow_root(chart_host, ShadowRootMode::Open)
            .unwrap();
        let chart_slot = make_el(&dom, "slot", &[]);
        let tooltip = make_el(
            &dom,
            "span",
            &[
                ("class", "annotation-label"),
                ("style", "display: none; left: 10px; top: 10px;"),
            ],
        );
        dom.append_text(tooltip, "0ms");
        dom.append_child(chart_sr, chart_slot);
        dom.append_child(chart_sr, tooltip);

        // Two sentinel shadow roots: one with `[style*="color"]`, one with `:empty`.
        let style_sel_host = make_el(&dom, "style-sel-box", &[]);
        dom.append_child(app, style_sel_host);
        let style_sel_sr = dom
            .attach_shadow_root(style_sel_host, ShadowRootMode::Open)
            .unwrap();
        let style_sel_target = make_el(&dom, "div", &[("class", "probe")]);
        dom.append_child(style_sel_sr, style_sel_target);

        let empty_sel_host = make_el(&dom, "empty-sel-box", &[]);
        dom.append_child(app, empty_sel_host);
        let empty_sel_sr = dom
            .attach_shadow_root(empty_sel_host, ShadowRootMode::Open)
            .unwrap();
        let empty_sel_target = make_el(&dom, "div", &[("class", "box")]);
        dom.append_child(empty_sel_sr, empty_sel_target);

        let outer_rules = parse_rules("body { color: #111111; }");
        let shell_rules = parse_rules(
            ":host { display: block; } ::slotted(.pane) { display: block; } :host-context(.dark) .hdr { color: #eeeeee; }",
        );
        let pane_rules = parse_rules(
            ":host { display: block; } ::slotted(.item) { color: #222222; } ::slotted(.active) { color: #00aa00; }",
        );
        let chart_rules = parse_rules(
            ":host { display: block; position: relative; } ::slotted(.legend) { color: #444444; } .annotation-label { position: absolute; color: #333333; }",
        );
        let style_sel_rules = parse_rules(
            ".probe { color: #111111; } .probe[style*=\"color\"] { text-decoration: underline; }",
        );
        let empty_sel_rules =
            parse_rules(".box { color: #222222; } .box:empty { color: #cc0000; }");

        let shell_roots = [shell_sr];
        let chart_roots = [chart_sr];
        let style_sel_roots = [style_sel_sr];
        let empty_sel_roots = [empty_sel_sr];
        let groups = vec![
            ShadowStyleGroup {
                css_key: 101,
                rules: &shell_rules,
                roots: &shell_roots,
            },
            ShadowStyleGroup {
                css_key: 102,
                rules: &pane_rules,
                roots: &pane_srs,
            },
            ShadowStyleGroup {
                css_key: 103,
                rules: &chart_rules,
                roots: &chart_roots,
            },
            ShadowStyleGroup {
                css_key: 104,
                rules: &style_sel_rules,
                roots: &style_sel_roots,
            },
            ShadowStyleGroup {
                css_key: 105,
                rules: &empty_sel_rules,
                roots: &empty_sel_roots,
            },
        ];

        let mut st = StyleTree::new(Some(root));
        assert_inc_matches_cold(&mut st, &dom, root, &outer_rules, &groups, "cold");
        assert_eq!(
            st.styles()[&empty_sel_target].color,
            Some(diting_css::Color(204, 0, 0, 255))
        );

        // Flush 1 (Perf-Dashboard hover): inline style + leaf textContent (bumps structure_epoch!).
        // Must skip selector probing across ALL shadow roots (0 batch, 0 subset!).
        dom.set_attribute_fast(
            tooltip,
            "style",
            "display: inline; left: 10px; top: 10px;",
            false,
            false,
        );
        let mut detached = Vec::new();
        assert!(
            dom.set_element_text_single_borrow(tooltip, "42.5ms", &|_| false, true, &mut detached)
                .is_some()
        );
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups,
            "tooltip-display-and-text",
        );
        let si = st.shadow_inc.as_ref().unwrap();
        assert_eq!(
            si.last_batch_probed_roots, 0,
            "leaf text + inline style inside nested shadow must trigger 0 batch shadow probes"
        );
        assert_eq!(
            si.last_subset_probed_roots, 0,
            "leaf text + inline style inside nested shadow must trigger 0 subset shadow probes"
        );
        assert_eq!(
            st.styles()[&tooltip].display,
            Some(diting_css::Display::Inline)
        );

        // Flush 2 (Perf-Dashboard reposition): pure inline left/top update -> 0 shadow probes!
        dom.set_attribute_fast(
            tooltip,
            "style",
            "display: inline; left: 185px; top: 64px;",
            false,
            false,
        );
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups,
            "tooltip-left-top",
        );
        let si = st.shadow_inc.as_ref().unwrap();
        assert_eq!(si.last_batch_probed_roots, 0);
        assert_eq!(si.last_subset_probed_roots, 0);

        // Mutating one light child's class on pane[2] must reprobe ONLY pane[2] (1 root!),
        // NOT the other 3 sibling `::slotted` panes or `shell` or `chart`!
        dom.set_attribute_noted(pane_items[2], "class", "item active");
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups,
            "slotted-class-toggle",
        );
        assert_eq!(
            st.shadow_inc.as_ref().unwrap().last_batch_probed_roots,
            1,
            "only the 1 affected ::slotted shadow root should reprobe"
        );
        assert_eq!(
            st.styles()[&pane_items[2]].color,
            Some(diting_css::Color(0, 170, 0, 255))
        );

        // Appending & removing a light child on pane[1] must update `::slotted` cleanly.
        let extra = make_el(&dom, "div", &[("class", "item active")]);
        dom.append_child(pane_hosts[1], extra);
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups,
            "slotted-light-append",
        );
        assert_eq!(
            st.styles()[&extra].color,
            Some(diting_css::Color(0, 170, 0, 255))
        );
        dom.remove_child(extra);
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups,
            "slotted-light-remove",
        );

        // `[style*="color"]` sentinel shadow root MUST reprobe on inline style edit!
        dom.set_attribute_fast(style_sel_target, "style", "color: #009900;", false, false);
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups,
            "style-attr-selector",
        );
        assert!(
            st.styles()[&style_sel_target]
                .text_decoration_line
                .is_some_and(|d| d.underline)
        );

        // `:empty` sentinel shadow root MUST reprobe on leaf text edit!
        let mut detached2 = Vec::new();
        assert!(
            dom.set_element_text_single_borrow(
                empty_sel_target,
                "filled",
                &|_| false,
                true,
                &mut detached2
            )
            .is_some()
        );
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups,
            "empty-selector-text",
        );
        assert_eq!(
            st.styles()[&empty_sel_target].color,
            Some(diting_css::Color(34, 34, 34, 255))
        );

        // `:host-context(.dark)` on ancestor `<body>` MUST reprobe `shell_sr`!
        dom.set_attribute_noted(body, "class", "dark");
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups,
            "host-context-dark",
        );
        assert_eq!(
            st.styles()[&shell_hdr].color,
            Some(diting_css::Color(238, 238, 238, 255))
        );
    }

    #[test]
    fn wave25a_nested_slot_forwarding_and_manual_slot_slotted_invalidation() {
        let dom = parse_html("<!DOCTYPE html><html><body></body></html>");
        let root = dom.query_selector("html").unwrap().unwrap();
        let body = dom.query_selector("body").unwrap().unwrap();

        // 1. Nested `<slot>` forwarding: outer_host -> outer_sr (<inner-box><slot></slot></inner-box>)
        //    -> inner_sr (<slot></slot> with ::slotted).
        let outer_host = make_el(&dom, "outer-box", &[]);
        let forwarded = make_el(&dom, "span", &[("class", "tag")]);
        dom.append_child(outer_host, forwarded);
        dom.append_child(body, outer_host);
        let outer_sr = dom
            .attach_shadow_root(outer_host, ShadowRootMode::Open)
            .unwrap();
        let inner_host = make_el(&dom, "inner-box", &[]);
        let outer_slot = make_el(&dom, "slot", &[]);
        let inner_direct = make_el(&dom, "span", &[("class", "badge")]);
        dom.append_child(inner_host, outer_slot);
        dom.append_child(inner_host, inner_direct);
        dom.append_child(outer_sr, inner_host);
        let inner_sr = dom
            .attach_shadow_root(inner_host, ShadowRootMode::Open)
            .unwrap();
        let inner_slot = make_el(&dom, "slot", &[]);
        dom.append_child(inner_sr, inner_slot);

        // 2. Manual slot assignment (`manual_slots: true`) with `::slotted(.picked)`.
        let manual_host = make_el(&dom, "manual-box", &[]);
        let m_child = make_el(&dom, "div", &[("class", "picked")]);
        dom.append_child(manual_host, m_child);
        dom.append_child(body, manual_host);
        let manual_sr = dom
            .attach_shadow_root(manual_host, ShadowRootMode::Open)
            .unwrap();
        dom.set_shadow_root_flags(
            manual_sr,
            diting_dom::ShadowRootFlags {
                delegates_focus: false,
                manual_slots: true,
                clonable: false,
                serializable: false,
            },
        );
        let manual_slot = make_el(&dom, "slot", &[]);
        dom.append_child(manual_sr, manual_slot);

        let outer_rules = parse_rules("body { margin: 0; }");
        let outer_sr_rules =
            parse_rules("::slotted(.tag) { color: #0055aa; } ::slotted(.hot) { color: #dd0000; }");
        let inner_sr_rules = parse_rules("::slotted(.badge) { color: #0077cc; }");
        let manual_sr_rules = parse_rules("::slotted(.picked) { color: #00aa55; }");

        let outer_sr_roots = [outer_sr];
        let inner_sr_roots = [inner_sr];
        let manual_sr_roots = [manual_sr];
        let groups = vec![
            ShadowStyleGroup {
                css_key: 201,
                rules: &outer_sr_rules,
                roots: &outer_sr_roots,
            },
            ShadowStyleGroup {
                css_key: 202,
                rules: &inner_sr_rules,
                roots: &inner_sr_roots,
            },
            ShadowStyleGroup {
                css_key: 203,
                rules: &manual_sr_rules,
                roots: &manual_sr_roots,
            },
        ];

        let mut st = StyleTree::new(Some(root));
        assert_inc_matches_cold(&mut st, &dom, root, &outer_rules, &groups, "nested-cold");
        assert_eq!(
            st.styles()[&inner_direct].color,
            Some(diting_css::Color(0, 119, 204, 255))
        );

        // Mutate forwarded light child class -> `host_slotted_dirty_view` must
        // propagate through the nested `<slot>` forwarding chain to BOTH
        // `outer_host` AND `inner_host` (while keeping `manual_host` clean!).
        dom.set_attribute_noted(forwarded, "class", "tag hot");
        {
            let view = dom.read_view();
            let self_mask = diting_dom::tree::DIRTY_MATCH_SELF;
            let desc_mask = diting_dom::tree::DIRTY_MATCH_DESCENDANT;
            assert!(
                host_slotted_dirty_view(&view, outer_host, self_mask, desc_mask, false, false),
                "outer_host ::slotted must see forwarded light child mutation"
            );
            assert!(
                host_slotted_dirty_view(&view, inner_host, self_mask, desc_mask, false, false),
                "inner_host ::slotted must see forwarded light child mutation through nested <slot>"
            );
            assert!(
                !host_slotted_dirty_view(&view, manual_host, self_mask, desc_mask, false, false),
                "unrelated manual_host ::slotted must stay clean"
            );
        }
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups,
            "nested-forwarded-class",
        );
        // Only outer_sr + inner_sr reprobed (NOT manual_sr!).
        assert_eq!(
            st.shadow_inc.as_ref().unwrap().last_batch_probed_roots,
            2,
            "only outer_sr and inner_sr in the nested slot chain should reprobe"
        );

        // Manual `slot.assign(m_child)` -> must reprobe manual_sr & style `m_child`!
        let changed_slots = dom.assign_manual_slot(manual_slot, &[m_child]);
        assert_eq!(changed_slots, vec![manual_slot]);
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups,
            "manual-slot-assign",
        );
        assert_eq!(
            st.styles()[&m_child].color,
            Some(diting_css::Color(0, 170, 85, 255))
        );
    }

    #[test]
    fn wave25_s2a_lit_multi_shadow_adopted_order_and_outer_mode2_zero_cold_rebuilds() {
        let dom = parse_html(
            "<html><body>\
                <div id='outer-bg' class='box'><span class='lbl'>big-dom</span></div>\
                <todo-app id='app'></todo-app>\
             </body></html>",
        );
        let root = dom.query_selector("html").unwrap().unwrap();
        let app = dom.get_element_by_id("app").unwrap();
        let app_sr = dom.attach_shadow_root(app, ShadowRootMode::Open).unwrap();
        let list_host = dom.new_plain_html_element(LocalName::from("todo-list"), false);
        dom.append_child(app_sr, list_host);
        let list_sr = dom
            .attach_shadow_root(list_host, ShadowRootMode::Open)
            .unwrap();
        let list_ul = dom.new_plain_html_element(LocalName::from("ul"), false);
        dom.append_child(list_sr, list_ul);

        let outer_rules = parse_rules(
            ".box { display: block; color: #111; } \
             .box:hover .lbl { color: #999; } \
             .lbl { font-size: 14px; }",
        );
        // Three shared adopted sheets with conflicting `.item` colors so exact
        // per-ShadowRoot cascade order is observable in computed styles!
        let sheet_a =
            parse_rules(":host { display: block; } .item { color: #aa0000; padding: 2px; }");
        let sheet_b = parse_rules(".item { color: #00bb00; } .item.done { color: #555555; }");
        let sheet_c = parse_rules(".item { color: #0000cc; margin: 1px; }");

        let make_todo_item =
            |dom: &DomTree, parent: NodeId, idx: usize| -> (NodeId, NodeId, NodeId) {
                let host = dom.new_plain_html_element(LocalName::from("todo-item"), false);
                dom.append_child(parent, host);
                let sr = dom.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
                let row = dom.new_plain_html_element(LocalName::from("div"), false);
                dom.set_attribute_noted(row, "class", "item");
                let txt = dom.new_node(diting_dom::NodeData::Text {
                    contents: format!("Item {idx}"),
                });
                dom.append_child(row, txt);
                dom.append_child(sr, row);
                (host, sr, row)
            };

        let mut items: Vec<(NodeId, NodeId, NodeId)> = Vec::new();
        for i in 0..4 {
            items.push(make_todo_item(&dom, list_ul, i));
        }

        // Initial cold sync: SR0..SR3 adopt `[sheet_a, sheet_b]` -> sheet_b wins (`#00bb00`).
        let mut st = StyleTree::new(Some(root));
        {
            let srs: Vec<NodeId> = items.iter().map(|&(_, sr, _)| sr).collect();
            let groups = [
                ShadowStyleGroup {
                    css_key: 1001,
                    rules: &sheet_a,
                    roots: &srs,
                },
                ShadowStyleGroup {
                    css_key: 1002,
                    rules: &sheet_b,
                    roots: &srs,
                },
            ];
            assert_inc_matches_cold(&mut st, &dom, root, &outer_rules, &groups, "lit-cold");
            assert_eq!(st.shadow_inc.as_ref().unwrap().cold_rebuild_count, 1);
            assert_eq!(
                st.styles()[&items[0].2].color,
                Some(diting_css::Color(0, 187, 0, 255))
            );
        }

        // Step 1: Append new ShadowRoots adopting `[sheet_c, sheet_a]` (re-adopting
        // already-registered `sheet_a` AFTER newly-appended `sheet_c`!) AND
        // `[sheet_b, sheet_a]` (exact reverse order of SR0..SR3!).
        // Previously `!order_ok` triggered `recalc_shadow_scoped_cold` here.
        let (h_ca, sr_ca, row_ca) = make_todo_item(&dom, list_ul, 100);
        let (h_ba, sr_ba, row_ba) = make_todo_item(&dom, list_ul, 101);
        let mut more_items = Vec::new();
        for i in 4..14 {
            more_items.push(make_todo_item(&dom, list_ul, i));
        }
        let ab_srs: Vec<NodeId> = items
            .iter()
            .chain(more_items.iter())
            .map(|&(_, sr, _)| sr)
            .collect();
        let b_srs: Vec<NodeId> = ab_srs.iter().copied().chain([sr_ba]).collect();
        let c_srs = [sr_ca];
        let tail_a_srs = [sr_ca, sr_ba];
        let groups_out_of_order = [
            ShadowStyleGroup {
                css_key: 1001,
                rules: &sheet_a,
                roots: &ab_srs,
            },
            ShadowStyleGroup {
                css_key: 1002,
                rules: &sheet_b,
                roots: &b_srs,
            },
            ShadowStyleGroup {
                css_key: 1003,
                rules: &sheet_c,
                roots: &c_srs,
            },
            // Re-adopt `sheet_a` (key 1001) AFTER 1002 & 1003 on `sr_ca` & `sr_ba`!
            ShadowStyleGroup {
                css_key: 1001,
                rules: &sheet_a,
                roots: &tail_a_srs,
            },
        ];
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups_out_of_order,
            "lit-out-of-order-adopt",
        );
        assert!(
            !st.full_rebuild_last_sync,
            "out-of-order adopted stylesheets must NOT trigger full_rebuild"
        );
        assert_eq!(
            st.shadow_inc.as_ref().unwrap().cold_rebuild_count,
            1,
            "out-of-order adopted stylesheets must have ZERO warm cold rebuilds"
        );
        // Verify exact cascade priority: `sheet_a` (#aa0000) wins on sr_ca & sr_ba,
        // while `sheet_b` (#00bb00) still wins on SR0..SR13!
        assert_eq!(
            st.styles()[&row_ca].color,
            Some(diting_css::Color(170, 0, 0, 255))
        );
        assert_eq!(
            st.styles()[&row_ba].color,
            Some(diting_css::Color(170, 0, 0, 255))
        );
        assert_eq!(
            st.styles()[&items[0].2].color,
            Some(diting_css::Color(0, 187, 0, 255))
        );

        // Step 2: Toggle `.done` on one item, then detach AND `free_subtree`
        // (simulating Lit `DeletingAllItems` -> triggers `dirty.freed` -> `outer_mode == 2`!).
        dom.set_attribute_noted(items[0].2, "class", "item done");
        for &(h, _, _) in &more_items {
            dom.free_subtree(h);
        }
        dom.free_subtree(h_ca);
        dom.free_subtree(h_ba);

        // Also mount 4 brand-new ShadowRoots that recycle those freed arena slots!
        let mut recycled_items = Vec::new();
        for i in 200..204 {
            recycled_items.push(make_todo_item(&dom, list_ul, i));
        }
        let live_srs: Vec<NodeId> = items
            .iter()
            .chain(recycled_items.iter())
            .map(|&(_, sr, _)| sr)
            .collect();
        let groups_after_free = [
            ShadowStyleGroup {
                css_key: 1001,
                rules: &sheet_a,
                roots: &live_srs,
            },
            ShadowStyleGroup {
                css_key: 1002,
                rules: &sheet_b,
                roots: &live_srs,
            },
        ];
        assert_inc_matches_cold(
            &mut st,
            &dom,
            root,
            &outer_rules,
            &groups_after_free,
            "lit-free-subtree-outer-mode2-and-slot-reuse",
        );
        assert!(
            !st.full_rebuild_last_sync,
            "Lit delete/free_subtree + slot reuse must NOT trigger full_rebuild"
        );
        assert_eq!(
            st.shadow_inc.as_ref().unwrap().cold_rebuild_count,
            1,
            "outer_mode == 2 recovery must keep cold_rebuild_count == 1 (ZERO warm cold rebuilds)"
        );
        assert_eq!(
            st.styles()[&items[0].2].color,
            Some(diting_css::Color(85, 85, 85, 255))
        );
        assert_eq!(
            st.styles()[&recycled_items[0].2].color,
            Some(diting_css::Color(0, 187, 0, 255))
        );
    }
}
