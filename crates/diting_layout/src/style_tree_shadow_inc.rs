//! Incremental shadow-root-scoped style recalculation for [`StyleTree`].
//!
//! Keeps outer-document rules isolated from shadow trees (W3C CSS Scoping L1
//! §3.1) and maintains per-`ShadowRoot` rule-bucket state so adding, mutating,
//! or removing shadow trees (e.g. Lit / WebComponents `<todo-item>` lists)
//! patches only the affected shadow roots in O(dirty) without rebuilding outer
//! styles, outer rule buckets, or unchanged sibling shadow roots.

use std::collections::HashMap;

use diting_css::ParsedRule;
use diting_dom::tree::{DIRTY_LAYOUT_MASK, DIRTY_MATCH_MASK, DIRTY_STYLE_MASK, DomTree, NodeId};
use rustc_hash::{FxHashMap, FxHashSet};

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

const MAX_SHADOW_COMBINED_EXTRA_RULES: usize = 4096;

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
    has_slotted: bool,
    has_host_context: bool,
    has_style_attr_sel: bool,
}

struct ShadowRootEntry {
    group_key: u64,
    host: NodeId,
    matched_slots: Vec<usize>,
}

/// Persistent incremental state owned by [`StyleTree`] while shadow-scoped
/// stylesheets (`<style>` / `adoptedStyleSheets` inside ShadowRoots) are active.
pub(crate) struct ShadowIncState {
    combined_rules: Vec<ParsedRule>,
    outer_len: usize,
    outer_css_key: u64,
    outer_compact: CompactRuleMap,
    outer_match_key: u64,
    groups: FxHashMap<u64, ShadowGroupSlot>,
    roots: FxHashMap<NodeId, ShadowRootEntry>,
    last_interaction: (
        Option<NodeId>,
        Option<NodeId>,
        Option<NodeId>,
        Option<NodeId>,
    ),
    last_css_target: String,
    had_multiple_shadows: bool,
}

#[inline]
fn contains_ascii_ci(hay: &str, needle: &[u8]) -> bool {
    hay.len() >= needle.len()
        && hay
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
}

#[inline]
fn slot_has_outer_hit(buckets: &CachedNodeBuckets, outer_len: usize, slot: usize) -> bool {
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
fn tag_shadow_spec(
    tree: &DomTree,
    rules: &[ParsedRule],
    sr: NodeId,
    abs_ri: usize,
    hi: usize,
    spec: u32,
    nested_host_check: bool,
    outer_has_hit: bool,
) -> u32 {
    if nested_host_check
        && !outer_has_hit
        && let Some(nid) = tree.live_node_id_at_slot(hi)
        && let Some(inner_sr) = tree.shadow_root(nid)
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

fn collect_interaction_shadow_roots(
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

fn light_children_dirty(tree: &DomTree, host: NodeId) -> bool {
    let view = tree.read_view();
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

fn scan_group_flags(rules: &[ParsedRule]) -> (bool, bool, bool) {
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

fn rule_slice_has_relative_url(rules: &[ParsedRule]) -> bool {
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

        let relevant_structure_changed = match self.within_root {
            None => structure_epoch != self.last_structure_epoch,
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
            Some(_) => {
                within_epoch == self.last_within_epoch
                    && within_structure_epoch == self.last_within_structure_epoch
            }
        };

        let mut si = self.shadow_inc.take().expect("checked Some above");

        // Step 1: Append any brand-new shadow stylesheet groups to the tail of
        // `si.combined_rules` so all existing outer + shadow rule indices stay
        // 100% invariant (zero outer invalidation when `<todo-item>` mounts!).
        let mut new_groups_appended = false;
        for g in shadow_groups {
            if g.rules.is_empty() || g.roots.is_empty() {
                continue;
            }
            if !si.groups.contains_key(&g.css_key) {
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
                let (has_slotted, has_host_context, has_style_attr_sel) = scan_group_flags(g.rules);
                si.groups.insert(
                    g.css_key,
                    ShadowGroupSlot {
                        start,
                        end,
                        has_slotted,
                        has_host_context,
                        has_style_attr_sel,
                    },
                );
                let (exp_inh, cust_inh, _) = scan_sheet_features(&si.combined_rules[start..end]);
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
                new_groups_appended = true;
            }
        }
        if new_groups_appended {
            let new_len = si.combined_rules.len();
            self.rules_len = new_len;
            if let Some(b) = self.buckets.as_mut() {
                b.set_rules_len(new_len);
            }
        }

        // Step 2: Incrementally patch outer-document rule range `[0..outer_len)`.
        let outer_len = si.outer_len;
        let outer_sels = si
            .outer_compact
            .match_selectors(&si.combined_rules[..outer_len]);
        let expected_rev = self.buckets.as_ref().map(|b| b.match_rev);
        let mut patch_touched_slots: Vec<usize> = Vec::new();
        let mut purged_slots: Vec<usize> = Vec::new();
        let mut outer_host_slots_changed: Vec<usize> = Vec::new();
        let mut buckets = self.buckets.take().expect("checked Some above");
        let combined_ref = &si.combined_rules;
        let outer_compact_ref = &si.outer_compact;

        let mut apply_outer =
            |op: u8, a1: &[usize], a2: &[usize], triples: &[(usize, usize, u32)]| match op {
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
        if !outer_incremental_ok {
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

        // Step 3: Diff active ShadowRoots and incrementally patch ONLY
        // removed, newly added, or dirty shadow roots!
        let mut incoming_roots: FxHashMap<NodeId, u64> = FxHashMap::default();
        for g in shadow_groups {
            if g.rules.is_empty() {
                continue;
            }
            for &sr in g.roots {
                incoming_roots.insert(sr, g.css_key);
            }
        }
        let nested_host_check = tree.shadow_root_count() > 1 || incoming_roots.len() > 1;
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
                if let Some(nid) = tree.live_node_id_at_slot(slot)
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

        // 3a: Purge removed shadow roots.
        let mut removed_srs: Vec<NodeId> = Vec::new();
        for &sr in si.roots.keys() {
            if !incoming_roots.contains_key(&sr) {
                removed_srs.push(sr);
            }
        }
        for sr in &removed_srs {
            if let Some(entry) = si.roots.remove(sr) {
                if let Some(gs) = si.groups.get(&entry.group_key) {
                    buckets.purge_rule_range(&entry.matched_slots, gs.start, gs.end);
                }
                purged_slots.extend_from_slice(&entry.matched_slots);
                patch_touched_slots.extend_from_slice(&entry.matched_slots);
                // Also enqueue all element descendants inside the removed
                // ShadowRoot (including elements that matched zero shadow rules
                // or detached sub-hosts) so `prune_purged_slots` evicts every
                // detached node from `styles`/`meta` and populates `removed_nodes`.
                let view = tree.read_view();
                let cap = view.node_slot_count().saturating_add(16);
                let mut stack = vec![*sr];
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
                drop(view);
                tree.mark_style_dirty(*sr, true);
                tree.mark_style_dirty(entry.host, false);
            }
        }

        // 3b: Partition incoming shadow roots into O(1) clean skips vs dirty reprobes.
        let mut dirty_by_group: FxHashMap<u64, Vec<NodeId>> = FxHashMap::default();
        let mut newly_added_srs: Vec<(NodeId, NodeId)> = Vec::new();
        for (&sr, &gkey) in &incoming_roots {
            let Some(gslot) = si.groups.get(&gkey) else {
                continue;
            };
            let Some(host) = tree.shadow_host(sr) else {
                continue;
            };
            let needs_reprobe = match si.roots.get(&sr) {
                None => {
                    newly_added_srs.push((sr, host));
                    true
                }
                Some(entry) => {
                    let match_mask = if gslot.has_style_attr_sel {
                        DIRTY_STYLE_MASK
                    } else {
                        DIRTY_MATCH_MASK
                    };
                    entry.group_key != gkey
                        || entry.host != host
                        || nested_transition
                        || interaction_dirty_srs.contains(&sr)
                        || tree.has_dirty_in_subtree(sr, match_mask)
                        || (tree.dirty_bits(host) & match_mask) != 0
                        || (gslot.has_slotted
                            && (self.structural_change || light_children_dirty(tree, host)))
                        || (gslot.has_host_context
                            && (any_dom_style_dirty || self.structural_change))
                }
            };
            if needs_reprobe {
                if let Some(old_entry) = si.roots.remove(&sr) {
                    if let Some(old_gs) = si.groups.get(&old_entry.group_key) {
                        buckets.purge_rule_range(
                            &old_entry.matched_slots,
                            old_gs.start,
                            old_gs.end,
                        );
                    }
                    purged_slots.extend_from_slice(&old_entry.matched_slots);
                    patch_touched_slots.extend_from_slice(&old_entry.matched_slots);
                    if old_entry.group_key != gkey {
                        newly_added_srs.push((sr, host));
                    }
                }
                dirty_by_group.entry(gkey).or_default().push(sr);
            }
        }

        // Fast Path 0: outer clean, zero shadow roots added/removed/dirty, zero DOM dirty.
        let shadow_mutated = !removed_srs.is_empty() || !dirty_by_group.is_empty();
        if outer_mode == 0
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

        // 3c: Batch-probe ONLY dirty/new shadow roots per group reusing cached RuleIndex.
        for (gkey, dirty_srs) in &dirty_by_group {
            let Some(gslot) = si.groups.get(gkey).cloned() else {
                continue;
            };
            let sels: Vec<&str> = si.combined_rules[gslot.start..gslot.end]
                .iter()
                .map(|r| r.selector.as_str())
                .collect();
            let mut normal_triples: Vec<(usize, usize, u32)> = Vec::new();
            let mut before_triples: Vec<(usize, usize, u32)> = Vec::new();
            let mut after_triples: Vec<(usize, usize, u32)> = Vec::new();
            let mut root_slots: Vec<usize> = Vec::new();
            tree.probe_shadow_roots_batch(dirty_srs, &sels, |sr, host_id, hits, pseudo_hits| {
                normal_triples.clear();
                before_triples.clear();
                after_triples.clear();
                root_slots.clear();
                for (&local_ri, vec) in hits {
                    let abs_ri = gslot.start + local_ri;
                    for &(hi, spec) in vec {
                        let outer_hit =
                            nested_host_check && slot_has_outer_hit(&buckets, outer_len, hi);
                        let tagged = tag_shadow_spec(
                            tree,
                            &si.combined_rules,
                            sr,
                            abs_ri,
                            hi,
                            spec,
                            nested_host_check,
                            outer_hit,
                        );
                        normal_triples.push((hi, abs_ri, tagged));
                        root_slots.push(hi);
                    }
                }
                for (&local_ri, [b_hits, a_hits]) in pseudo_hits {
                    let abs_ri = gslot.start + local_ri;
                    for &(hi, spec) in b_hits {
                        let outer_hit =
                            nested_host_check && slot_has_outer_hit(&buckets, outer_len, hi);
                        let tagged = tag_shadow_spec(
                            tree,
                            &si.combined_rules,
                            sr,
                            abs_ri,
                            hi,
                            spec,
                            nested_host_check,
                            outer_hit,
                        );
                        before_triples.push((hi, abs_ri, tagged));
                        root_slots.push(hi);
                    }
                    for &(hi, spec) in a_hits {
                        let outer_hit =
                            nested_host_check && slot_has_outer_hit(&buckets, outer_len, hi);
                        let tagged = tag_shadow_spec(
                            tree,
                            &si.combined_rules,
                            sr,
                            abs_ri,
                            hi,
                            spec,
                            nested_host_check,
                            outer_hit,
                        );
                        after_triples.push((hi, abs_ri, tagged));
                        root_slots.push(hi);
                    }
                }
                if !normal_triples.is_empty() {
                    buckets.apply_patch_op(2, &[], &[], &normal_triples, &si.combined_rules);
                }
                if !before_triples.is_empty() {
                    buckets.apply_patch_op(3, &[], &[], &before_triples, &si.combined_rules);
                }
                if !after_triples.is_empty() {
                    buckets.apply_patch_op(4, &[], &[], &after_triples, &si.combined_rules);
                }
                root_slots.sort_unstable();
                root_slots.dedup();
                patch_touched_slots.extend_from_slice(&root_slots);
                si.roots.insert(
                    sr,
                    ShadowRootEntry {
                        group_key: *gkey,
                        host: host_id,
                        matched_slots: root_slots.clone(),
                    },
                );
            });
        }

        buckets.finalize_patched(outer_new_rev, outer_sets.hits.len());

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
        let total_shadow_rules: usize = shadow_groups.iter().map(|g| g.rules.len()).sum();
        let mut combined_rules = Vec::with_capacity(outer_rules.len() + total_shadow_rules);
        combined_rules.extend_from_slice(outer_rules);
        let outer_len = outer_rules.len();

        let mut groups: FxHashMap<u64, ShadowGroupSlot> = FxHashMap::default();
        let mut grouped_roots: FxHashMap<u64, Vec<NodeId>> = FxHashMap::default();
        let mut total_active_roots = 0usize;
        for g in shadow_groups {
            if g.rules.is_empty() || g.roots.is_empty() {
                continue;
            }
            groups.entry(g.css_key).or_insert_with(|| {
                let start = combined_rules.len();
                combined_rules.extend_from_slice(g.rules);
                let end = combined_rules.len();
                let (has_slotted, has_host_context, has_style_attr_sel) = scan_group_flags(g.rules);
                ShadowGroupSlot {
                    start,
                    end,
                    has_slotted,
                    has_host_context,
                    has_style_attr_sel,
                }
            });
            let entry = grouped_roots.entry(g.css_key).or_default();
            entry.extend_from_slice(g.roots);
            total_active_roots += g.roots.len();
        }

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

        let nested_host_check = tree.shadow_root_count() > 1 || total_active_roots > 1;
        let mut shadow_normal_rows: Vec<(usize, usize, u32)> = Vec::new();
        let mut shadow_pseudo_rows: [Vec<(usize, usize, u32)>; 2] = [Vec::new(), Vec::new()];
        // Track outer hits ONLY for shadow-host slots (typically <16 hosts)
        // instead of inserting every outer-document node into an FxHashSet.
        let mut outer_hit_slots: FxHashSet<usize> = FxHashSet::default();
        if nested_host_check {
            let mut host_slots: FxHashSet<usize> = FxHashSet::default();
            for sr_list in grouped_roots.values() {
                for &sr in sr_list {
                    if let Some(h) = tree.shadow_host(sr) {
                        host_slots.insert(h.index());
                    }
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

        // Batch-probe every shadow group and populate per-ShadowRoot tracking entries.
        let mut roots: FxHashMap<NodeId, ShadowRootEntry> = FxHashMap::default();
        for (gkey, sr_list) in &grouped_roots {
            let Some(gslot) = groups.get(gkey) else {
                continue;
            };
            let sels: Vec<&str> = combined_rules[gslot.start..gslot.end]
                .iter()
                .map(|r| r.selector.as_str())
                .collect();
            tree.probe_shadow_roots_batch(sr_list, &sels, |sr, host_id, hits, pseudo_hits| {
                let mut matched_slots = Vec::new();
                for (&local_ri, vec) in hits {
                    let abs_ri = gslot.start + local_ri;
                    for &(hi, spec) in vec {
                        let outer_hit = nested_host_check && outer_hit_slots.contains(&hi);
                        let tagged = tag_shadow_spec(
                            tree,
                            &combined_rules,
                            sr,
                            abs_ri,
                            hi,
                            spec,
                            nested_host_check,
                            outer_hit,
                        );
                        shadow_normal_rows.push((hi, abs_ri, tagged));
                        matched_slots.push(hi);
                    }
                }
                for (&local_ri, [b_hits, a_hits]) in pseudo_hits {
                    let abs_ri = gslot.start + local_ri;
                    for &(hi, spec) in b_hits {
                        let outer_hit = nested_host_check && outer_hit_slots.contains(&hi);
                        let tagged = tag_shadow_spec(
                            tree,
                            &combined_rules,
                            sr,
                            abs_ri,
                            hi,
                            spec,
                            nested_host_check,
                            outer_hit,
                        );
                        shadow_pseudo_rows[0].push((hi, abs_ri, tagged));
                        matched_slots.push(hi);
                    }
                    for &(hi, spec) in a_hits {
                        let outer_hit = nested_host_check && outer_hit_slots.contains(&hi);
                        let tagged = tag_shadow_spec(
                            tree,
                            &combined_rules,
                            sr,
                            abs_ri,
                            hi,
                            spec,
                            nested_host_check,
                            outer_hit,
                        );
                        shadow_pseudo_rows[1].push((hi, abs_ri, tagged));
                        matched_slots.push(hi);
                    }
                }
                matched_slots.sort_unstable();
                matched_slots.dedup();
                roots.insert(
                    sr,
                    ShadowRootEntry {
                        group_key: *gkey,
                        host: host_id,
                        matched_slots,
                    },
                );
            });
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
            groups,
            roots,
            last_interaction: cur_interaction,
            last_css_target: cur_target,
            had_multiple_shadows: nested_host_check,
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
}
