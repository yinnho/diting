//! Tree-walk and rule-bucket helpers for [`crate::cascade`].
//!
//! Split out of `cascade.rs::compute_styles_impl` so rule matching/bucketing,
//! node entry/exit, pseudo-element styling, and composed-tree recursion each
//! live in focused, readable units sharing a compact [`CascadeWalkCtx`].

use std::cell::Cell;
use std::collections::HashMap;

use diting_dom::tree::{DomTree, NodeId};

use crate::counters::{
    CounterState, apply_counter_modifiers, pop_out_of_scope, resolve_content_into,
};
use crate::style_memo;

thread_local! {
    static T_CASCADE: Cell<u64> = const { Cell::new(0) };
    static T_PSEUDO: Cell<u64> = const { Cell::new(0) };
    static T_CHILDREN: Cell<u64> = const { Cell::new(0) };
    static P_HITS: Cell<usize> = const { Cell::new(0) };
    static P_MISSES: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn reset_styles_trace_counters() {
    T_CASCADE.with(|c| c.set(0));
    T_PSEUDO.with(|c| c.set(0));
    T_CHILDREN.with(|c| c.set(0));
    P_HITS.with(|c| c.set(0));
    P_MISSES.with(|c| c.set(0));
}

pub(crate) fn read_styles_trace_counters() -> (u64, u64, u64, usize, usize) {
    (
        T_CASCADE.with(Cell::get),
        T_PSEUDO.with(Cell::get),
        T_CHILDREN.with(Cell::get),
        P_HITS.with(Cell::get),
        P_MISSES.with(Cell::get),
    )
}

enum BucketIndex {
    Empty,
    Dense { base: usize, offsets: Vec<u32> },
    Sparse(rustc_hash::FxHashMap<u32, (u32, u32)>),
}

/// Flat CSR-shaped rule buckets for one cascade pass, sized O(rows.len()) so
/// orphan/iframe subtrees or sparse pseudo-element hits never allocate dense
/// tables proportional to `DomTree::node_slot_count()`.
pub(crate) struct RuleBuckets {
    index: BucketIndex,
    pub(crate) entries: Vec<(usize, u32)>,
}

impl RuleBuckets {
    /// `rows` are `(node slot, rule index, specificity)`, emitted rule-major
    /// (ascending rule index). That input order is what makes each node's
    /// bucket come out in cascade order without a per-node sort.
    pub(crate) fn build(rows: &[(usize, usize, u32)]) -> Self {
        if rows.is_empty() {
            return Self {
                index: BucketIndex::Empty,
                entries: Vec::new(),
            };
        }
        let mut min_slot = usize::MAX;
        let mut max_slot = 0usize;
        for &(slot, _, _) in rows {
            if slot < min_slot {
                min_slot = slot;
            }
            if slot > max_slot {
                max_slot = slot;
            }
        }
        let span = max_slot - min_slot + 1;
        if span <= rows.len().saturating_mul(8).max(1024) {
            let mut offsets = vec![0u32; span + 1];
            for &(slot, _, _) in rows {
                offsets[slot - min_slot + 1] += 1;
            }
            for i in 0..span {
                offsets[i + 1] += offsets[i];
            }
            let mut entries = vec![(0usize, 0u32); rows.len()];
            let mut cursor = offsets[..span].to_vec();
            for &(slot, ri, spec) in rows {
                let rel = slot - min_slot;
                let at = cursor[rel] as usize;
                entries[at] = (ri, spec);
                cursor[rel] = (at + 1) as u32;
            }
            Self {
                index: BucketIndex::Dense {
                    base: min_slot,
                    offsets,
                },
                entries,
            }
        } else {
            let mut counts: rustc_hash::FxHashMap<u32, u32> =
                rustc_hash::FxHashMap::with_capacity_and_hasher(
                    rows.len().min(4096),
                    Default::default(),
                );
            for &(slot, _, _) in rows {
                *counts.entry(slot as u32).or_insert(0) += 1;
            }
            let mut map: rustc_hash::FxHashMap<u32, (u32, u32)> =
                rustc_hash::FxHashMap::with_capacity_and_hasher(counts.len(), Default::default());
            let mut cursor: rustc_hash::FxHashMap<u32, u32> =
                rustc_hash::FxHashMap::with_capacity_and_hasher(counts.len(), Default::default());
            let mut running = 0u32;
            for (slot, count) in counts {
                map.insert(slot, (running, running + count));
                cursor.insert(slot, running);
                running += count;
            }
            let mut entries = vec![(0usize, 0u32); rows.len()];
            for &(slot, ri, spec) in rows {
                let cur = cursor.get_mut(&(slot as u32)).expect("slot counted");
                let at = *cur as usize;
                entries[at] = (ri, spec);
                *cur = (at + 1) as u32;
            }
            Self {
                index: BucketIndex::Sparse(map),
                entries,
            }
        }
    }

    #[inline]
    pub(crate) fn get(&self, slot: usize) -> &[(usize, u32)] {
        match &self.index {
            BucketIndex::Empty => &[],
            BucketIndex::Dense { base, offsets } => {
                if slot < *base {
                    return &[];
                }
                let rel = slot - *base;
                if rel + 1 >= offsets.len() {
                    return &[];
                }
                &self.entries[offsets[rel] as usize..offsets[rel + 1] as usize]
            }
            BucketIndex::Sparse(map) => match map.get(&(slot as u32)) {
                Some(&(s, e)) => &self.entries[s as usize..e as usize],
                None => &[],
            },
        }
    }
}

/// True when a rule's declaration block can set `content`, `counter-reset`, or
/// `counter-increment`.
fn rule_declares_content_or_counter(rule: &diting_css::ParsedRule) -> bool {
    rule.parsed_decls().iter().any(|d| {
        !d.is_custom
            && matches!(
                d.name.as_str(),
                "content" | "counter-reset" | "counter-increment"
            )
    })
}

pub(crate) struct BuiltCascadeBuckets {
    pub(crate) node_rules: RuleBuckets,
    pub(crate) node_pseudo: [RuleBuckets; 2],
    pub(crate) pseudo_content_rule: Vec<bool>,
    pub(crate) has_pseudo: bool,
    pub(crate) matched_rule_sets_len: usize,
    pub(crate) t_match: std::time::Duration,
}

/// Match all rules (document, shadow-scoped, or subtree-rooted) and build flat
/// CSR buckets for the cascade walk.
pub(crate) fn build_cascade_buckets(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    within_root: Option<NodeId>,
    gated: Option<(usize, &HashMap<usize, Vec<usize>>)>,
    shadow_ranges: &[(usize, usize, Vec<NodeId>)],
    css_key: Option<u64>,
    t_styles: Option<std::time::Instant>,
) -> BuiltCascadeBuckets {
    let rule_selectors: Vec<&str> = rules.iter().map(|r| r.selector.as_str()).collect();
    let mut normal_rows = Vec::new();
    let mut pseudo_rows = [Vec::new(), Vec::new()];
    let matched_rule_sets_len: usize;
    let t_match;
    if shadow_ranges.is_empty() && (within_root.is_some() || !tree.has_connected_shadow_roots()) {
        let sets = match (within_root, css_key) {
            (Some(root), Some(key)) => {
                tree.rule_match_sets_within_incremental(&rule_selectors, root, key)
            }
            (Some(root), None) => {
                std::sync::Arc::new(tree.rule_match_sets_within(&rule_selectors, &[root]))
            }
            (None, Some(key)) => tree.rule_match_sets_incremental(&rule_selectors, key),
            (None, None) => std::sync::Arc::new(tree.rule_match_sets(&rule_selectors)),
        };
        t_match = t_styles.map(|t| t.elapsed()).unwrap_or_default();
        matched_rule_sets_len = sets.hits.len();
        for (ri, _) in rules.iter().enumerate() {
            if let Some(hits) = sets.hits.get(&ri) {
                for &(hi, spec) in hits {
                    normal_rows.push((hi, ri, spec));
                }
            }
            if let Some(slots) = sets.pseudo_hits.get(&ri) {
                for (slot, hits) in slots.iter().enumerate() {
                    for &(hi, spec) in hits {
                        pseudo_rows[slot].push((hi, ri, spec));
                    }
                }
            }
        }
    } else {
        let mut is_shadow_rule = vec![false; rules.len()];
        for &(start, end, _) in shadow_ranges {
            for flag in is_shadow_rule
                .iter_mut()
                .take(end.min(rules.len()))
                .skip(start)
            {
                *flag = true;
            }
        }
        let mut outer_indices = Vec::new();
        let mut outer_selectors = Vec::new();
        for (ri, &sel) in rule_selectors.iter().enumerate() {
            if !is_shadow_rule[ri] {
                outer_indices.push(ri);
                outer_selectors.push(sel);
            }
        }
        let outer_sets: std::sync::Arc<diting_dom::selector::RuleMatchSets> = match (gated, css_key)
        {
            (None, Some(key)) => {
                tree.rule_match_sets_outer_document_incremental(&outer_selectors, key)
            }
            _ => std::sync::Arc::new(tree.rule_match_sets_outer_document(&outer_selectors)),
        };
        let mut shadow_sets: Vec<(usize, usize, diting_dom::selector::RuleMatchSets)> =
            Vec::with_capacity(shadow_ranges.len());
        for (start, end, roots) in shadow_ranges {
            let s = (*start).min(rule_selectors.len());
            let e = (*end).min(rule_selectors.len());
            if s < e {
                let sets = tree.rule_match_sets_for_shadow_roots(roots, &rule_selectors[s..e]);
                shadow_sets.push((s, e, sets));
            }
        }
        t_match = t_styles.map(|t| t.elapsed()).unwrap_or_default();
        matched_rule_sets_len = outer_sets.hits.len()
            + shadow_sets
                .iter()
                .map(|(_, _, s)| s.hits.len())
                .sum::<usize>();

        for (local_i, &abs_ri) in outer_indices.iter().enumerate() {
            if let Some(hits) = outer_sets.hits.get(&local_i) {
                for &(hi, spec) in hits {
                    normal_rows.push((hi, abs_ri, spec));
                }
            }
            if let Some(slots) = outer_sets.pseudo_hits.get(&local_i) {
                for (slot, hits) in slots.iter().enumerate() {
                    for &(hi, spec) in hits {
                        pseudo_rows[slot].push((hi, abs_ri, spec));
                    }
                }
            }
        }
        let has_shadow_rules = !shadow_sets.is_empty();
        for (start, _end, sets) in shadow_sets {
            for (local_i, hits) in sets.hits {
                let abs_ri = start + local_i;
                for (hi, spec) in hits {
                    normal_rows.push((hi, abs_ri, spec | diting_css::SHADOW_ENCAPSULATED_SPEC_BIT));
                }
            }
            for (local_i, [b_hits, a_hits]) in sets.pseudo_hits {
                let abs_ri = start + local_i;
                for (hi, spec) in b_hits {
                    pseudo_rows[0].push((
                        hi,
                        abs_ri,
                        spec | diting_css::SHADOW_ENCAPSULATED_SPEC_BIT,
                    ));
                }
                for (hi, spec) in a_hits {
                    pseudo_rows[1].push((
                        hi,
                        abs_ri,
                        spec | diting_css::SHADOW_ENCAPSULATED_SPEC_BIT,
                    ));
                }
            }
        }
        if has_shadow_rules {
            normal_rows.sort_unstable_by_key(|&(hi, ri, _)| (ri, hi));
            pseudo_rows[0].sort_unstable_by_key(|&(hi, ri, _)| (ri, hi));
            pseudo_rows[1].sort_unstable_by_key(|&(hi, ri, _)| (ri, hi));
        }
    }

    let mut pseudo_content_rule = Vec::new();
    if !pseudo_rows[0].is_empty() || !pseudo_rows[1].is_empty() {
        let mut checked = vec![0u8; rules.len()];
        let mut elem_has_content = [
            rustc_hash::FxHashSet::default(),
            rustc_hash::FxHashSet::default(),
        ];
        for slot in 0..2 {
            for &(hi, ri, _) in &pseudo_rows[slot] {
                let has = match checked[ri] {
                    0 => {
                        let h = rule_declares_content_or_counter(&rules[ri]);
                        checked[ri] = if h { 2 } else { 1 };
                        h
                    }
                    s => s == 2,
                };
                if has {
                    elem_has_content[slot].insert(hi);
                }
            }
            pseudo_rows[slot].retain(|&(hi, _, _)| elem_has_content[slot].contains(&hi));
        }
        if !pseudo_rows[0].is_empty() || !pseudo_rows[1].is_empty() {
            pseudo_content_rule = checked.into_iter().map(|s| s == 2).collect();
        }
    }
    let has_pseudo = !pseudo_rows[0].is_empty() || !pseudo_rows[1].is_empty();
    let node_rules = RuleBuckets::build(&normal_rows);
    let node_pseudo = [
        RuleBuckets::build(&pseudo_rows[0]),
        RuleBuckets::build(&pseudo_rows[1]),
    ];
    BuiltCascadeBuckets {
        node_rules,
        node_pseudo,
        pseudo_content_rule,
        has_pseudo,
        matched_rule_sets_len,
        t_match,
    }
}

enum ChildWalk {
    Direct(Vec<NodeId>),
    Slotted(Vec<(NodeId, NodeId)>),
}

struct EnteredNode {
    cs: Box<diting_css::ComputedStyle>,
    before_pseudo: Option<Box<diting_css::ComputedStyle>>,
    my_version: Option<u64>,
    z: f32,
    child_root_fs: f32,
    walk: ChildWalk,
}

/// Immutable per-pass parameters shared across recursive cascade walk frames.
pub(crate) struct CascadeWalkCtx<'a> {
    pub(crate) tree: &'a DomTree,
    pub(crate) rules: &'a [diting_css::ParsedRule],
    pub(crate) node_rules: &'a RuleBuckets,
    pub(crate) node_pseudo: &'a [RuleBuckets; 2],
    pub(crate) pseudo_content_rule: &'a [bool],
    pub(crate) has_pseudo: bool,
    pub(crate) has_shadows: bool,
    pub(crate) keyframes: &'a diting_css::KeyframesMap,
    pub(crate) css_time: Option<f64>,
    pub(crate) gated: Option<(usize, &'a HashMap<usize, Vec<usize>>)>,
    pub(crate) viewport: (f32, f32),
    pub(crate) styles_trace: bool,
    pub(crate) anim_custom: Option<&'a crate::cascade::AnimCustomOverrides>,
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cascade_enter(
    ctx: &CascadeWalkCtx<'_>,
    nid: NodeId,
    parent: Option<&diting_css::ComputedStyle>,
    root_fs: f32,
    counters: &mut CounterState,
    depth: usize,
    zoom_accum: f32,
    memo: &mut Option<style_memo::MemoRun>,
    parent_version: Option<u64>,
) -> Option<EnteredNode> {
    let tag = ctx
        .tree
        .with_node(nid, |n| n.as_element().map(|e| e.local.clone()))
        .flatten()?;
    let filtered_idx: Vec<(usize, u32)>;
    let matched_idx: &[(usize, u32)] = match ctx.gated {
        None => ctx.node_rules.get(nid.index()),
        Some((base, gates)) => {
            filtered_idx = ctx
                .node_rules
                .get(nid.index())
                .iter()
                .copied()
                .filter(|&(ri, _)| {
                    ri < base
                        || gates
                            .get(&ri)
                            .is_some_and(|v| v.binary_search(&nid.index()).is_ok())
                })
                .collect();
            &filtered_idx
        }
    };
    let key = style_memo::ElemKey {
        nid,
        tag: tag.as_str(),
        matched: matched_idx,
        parent_version,
        root_fs,
        focus_visible: ctx.tree.is_focus_visible(nid),
    };
    let t_c = ctx.styles_trace.then(std::time::Instant::now);
    let mut inline_cached: Option<Option<String>> = None;
    let (mut cs, fresh) = match memo.as_ref().and_then(|m| m.lookup(ctx.tree, &key)) {
        Some(remembered) => (Box::new(remembered), None),
        None => {
            let inline = ctx
                .tree
                .with_node(nid, |n| n.get_attribute("style").map(|s| s.to_string()))
                .flatten();
            let raw = diting_css::cascade_element_indexed(
                tag.as_str(),
                ctx.tree,
                nid,
                ctx.rules,
                matched_idx,
                parent,
                inline.as_deref(),
                root_fs,
                ctx.viewport,
            );
            inline_cached = Some(inline);
            match memo {
                Some(_) => (Box::new(raw.clone()), Some(raw)),
                None => (Box::new(raw), None),
            }
        }
    };
    if let Some(t_c) = t_c {
        T_CASCADE.with(|c| c.set(c.get() + t_c.elapsed().as_nanos() as u64));
    }
    let mut anim_custom_changed = false;
    let mut direct_kf_props: Vec<&str> = Vec::new();
    if let Some(entries) = ctx.anim_custom.and_then(|m| m.get(&nid))
        && !entries.is_empty()
    {
        for (k, v) in entries {
            match v {
                Some(val) => {
                    cs.custom.insert(k.clone(), val.clone());
                }
                None => {
                    cs.custom.remove(k);
                }
            }
        }
        anim_custom_changed = true;
    }
    if cs.animation.is_some() {
        let anim_fonts = diting_css::FontCtx {
            own: cs.font_size.unwrap_or(root_fs),
            root: root_fs,
            viewport_w: ctx.viewport.0,
            viewport_h: ctx.viewport.1,
        };
        if let Some(kf) = cs
            .animation
            .as_ref()
            .and_then(|a| ctx.keyframes.get(&a.name))
        {
            for st in &kf.stops {
                for (k, _) in &st.decls {
                    if !k.starts_with("--") && !direct_kf_props.contains(&k.as_str()) {
                        direct_kf_props.push(k.as_str());
                    }
                }
            }
        }
        if diting_css::sample_css_animation_with_ctx(
            &mut cs,
            ctx.keyframes,
            ctx.css_time,
            parent,
            &anim_fonts,
        ) {
            anim_custom_changed = true;
        }
    }
    if anim_custom_changed {
        let anim_fonts = diting_css::FontCtx {
            own: cs.font_size.unwrap_or(root_fs),
            root: root_fs,
            viewport_w: ctx.viewport.0,
            viewport_h: ctx.viewport.1,
        };
        if let Some(with_var) = cs.raw_custom_with_var.as_deref().cloned() {
            for (k, raw_v) in with_var {
                if let Some(sub) = diting_css::substitute_vars(raw_v.trim(), &cs.custom, 0) {
                    let resolved =
                        match diting_css::props::compute_registered(&k, &sub, &anim_fonts) {
                            None => Some(sub),
                            Some(Some(c)) => Some(c),
                            Some(None) => None,
                        };
                    if let Some(rv) = resolved {
                        cs.custom.insert(k, rv);
                    }
                }
            }
        }
        let inline_owned = inline_cached.unwrap_or_else(|| {
            ctx.tree
                .with_node(nid, |n| n.get_attribute("style").map(|s| s.to_string()))
                .flatten()
        });
        diting_css::reapply_var_decls(
            &mut cs,
            ctx.rules,
            matched_idx,
            inline_owned.as_deref(),
            &anim_fonts,
            parent,
            &direct_kf_props,
        );
    }
    let my_version = memo.as_mut().map(|m| m.record(ctx.tree, &key, fresh, &cs));
    let raw_z = zoom_accum * cs.zoom_declared.unwrap_or(1.0);
    let z = if raw_z.is_finite() && raw_z > 0.0 {
        raw_z.clamp(1e-4, 1e4)
    } else {
        1.0
    };
    if cs.display != Some(diting_css::Display::None)
        && (!cs.counter_reset.is_empty() || !cs.counter_increment.is_empty())
    {
        apply_counter_modifiers(counters, &cs.counter_reset, &cs.counter_increment, depth);
    }
    let before_pseudo = if ctx.has_pseudo {
        let t_p = ctx.styles_trace.then(std::time::Instant::now);
        let before = pseudo_styles(
            ctx,
            ctx.node_pseudo[0].get(nid.index()),
            nid,
            &cs,
            root_fs,
            counters,
            depth,
            0,
            memo,
            my_version.unwrap_or(style_memo::ROOT_PARENT),
        );
        if let Some(t_p) = t_p {
            T_PSEUDO.with(|c| c.set(c.get() + t_p.elapsed().as_nanos() as u64));
        }
        before
    } else {
        None
    };
    let child_root_fs = if parent.is_none() {
        cs.font_size.unwrap_or(diting_css::DEFAULT_ROOT_FONT_SIZE)
    } else {
        root_fs
    };
    let slot_consumed = ctx.has_shadows
        && ctx.tree.is_html_slot_element(nid)
        && ctx.tree.assigned_nodes(nid).is_some_and(|a| !a.is_empty());
    let t_ch = ctx.styles_trace.then(std::time::Instant::now);
    let walk: ChildWalk = if slot_consumed {
        ChildWalk::Direct(Vec::new())
    } else {
        let raw: Vec<NodeId> = if ctx.has_shadows {
            match ctx.tree.shadow_root(nid) {
                Some(root) => ctx.tree.children(root),
                None => ctx.tree.children(nid),
            }
        } else {
            ctx.tree.children(nid)
        };
        if !ctx.has_shadows
            || !raw.iter().any(|&child| {
                ctx.tree.is_html_slot_element(child) && ctx.tree.assigned_nodes(child).is_some()
            })
        {
            ChildWalk::Direct(raw)
        } else {
            let mut w = Vec::with_capacity(raw.len());
            for child in raw {
                w.push((child, nid));
                if ctx.tree.is_html_slot_element(child)
                    && let Some(assigned) = ctx.tree.assigned_nodes(child)
                {
                    for node in assigned {
                        w.push((node, child));
                    }
                }
            }
            ChildWalk::Slotted(w)
        }
    };
    if let Some(t_ch) = t_ch {
        T_CHILDREN.with(|c| c.set(c.get() + t_ch.elapsed().as_nanos() as u64));
    }
    Some(EnteredNode {
        cs,
        before_pseudo,
        my_version,
        z,
        child_root_fs,
        walk,
    })
}

#[inline(never)]
fn slot_parent_style(
    out: &HashMap<NodeId, diting_css::ComputedStyle>,
    inherit_from: NodeId,
    fallback: &diting_css::ComputedStyle,
) -> Box<diting_css::ComputedStyle> {
    Box::new(
        out.get(&inherit_from)
            .cloned()
            .unwrap_or_else(|| fallback.clone()),
    )
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cascade_leave(
    ctx: &CascadeWalkCtx<'_>,
    nid: NodeId,
    mut cs: Box<diting_css::ComputedStyle>,
    before_pseudo: Option<Box<diting_css::ComputedStyle>>,
    my_version: Option<u64>,
    root_fs: f32,
    out: &mut HashMap<NodeId, diting_css::ComputedStyle>,
    counters: &mut CounterState,
    depth: usize,
    z: f32,
    memo: &mut Option<style_memo::MemoRun>,
) {
    let after_pseudo = if ctx.has_pseudo {
        let t_p = ctx.styles_trace.then(std::time::Instant::now);
        let after = pseudo_styles(
            ctx,
            ctx.node_pseudo[1].get(nid.index()),
            nid,
            &cs,
            root_fs,
            counters,
            depth,
            1,
            memo,
            my_version.unwrap_or(style_memo::ROOT_PARENT),
        );
        if let Some(t_p) = t_p {
            T_PSEUDO.with(|c| c.set(c.get() + t_p.elapsed().as_nanos() as u64));
        }
        after
    } else {
        None
    };
    if before_pseudo.is_some() || after_pseudo.is_some() {
        cs.pseudos = Some(Box::new(diting_css::PseudoPair {
            before: before_pseudo.map(|b| *b),
            after: after_pseudo.map(|b| *b),
            overflow_extent: None,
        }));
    }
    pop_out_of_scope(counters, depth);
    if (z - 1.0).abs() > f32::EPSILON {
        let mut scaled = *cs;
        diting_css::scale_computed_px(&mut scaled, z);
        if let Some(pp) = scaled.pseudos.as_mut() {
            if let Some(before) = pp.before.as_mut() {
                diting_css::scale_computed_px(before, z);
            }
            if let Some(after) = pp.after.as_mut() {
                diting_css::scale_computed_px(after, z);
            }
        }
        scaled.zoom_accum = z;
        out.insert(nid, scaled);
    } else {
        cs.zoom_accum = 1.0;
        out.insert(nid, *cs);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn visit(
    ctx: &CascadeWalkCtx<'_>,
    nid: NodeId,
    parent: Option<&diting_css::ComputedStyle>,
    root_fs: f32,
    out: &mut HashMap<NodeId, diting_css::ComputedStyle>,
    counters: &mut CounterState,
    depth: usize,
    zoom_accum: f32,
    memo: &mut Option<style_memo::MemoRun>,
    parent_version: Option<u64>,
) {
    const MAX_CASCADE_DEPTH: usize = 512;
    if depth > MAX_CASCADE_DEPTH {
        return;
    }
    let Some(EnteredNode {
        cs,
        before_pseudo,
        my_version,
        z,
        child_root_fs,
        walk,
    }) = cascade_enter(
        ctx,
        nid,
        parent,
        root_fs,
        counters,
        depth,
        zoom_accum,
        memo,
        parent_version,
    )
    else {
        return;
    };
    match walk {
        ChildWalk::Direct(children) => {
            for child in children {
                visit(
                    ctx,
                    child,
                    Some(&cs),
                    child_root_fs,
                    out,
                    counters,
                    depth + 1,
                    z,
                    memo,
                    my_version,
                );
            }
        }
        ChildWalk::Slotted(pairs) => {
            for (child, inherit_from) in pairs {
                if inherit_from == nid {
                    visit(
                        ctx,
                        child,
                        Some(&cs),
                        child_root_fs,
                        out,
                        counters,
                        depth + 1,
                        z,
                        memo,
                        my_version,
                    );
                } else {
                    let slot_parent = slot_parent_style(out, inherit_from, &cs);
                    visit(
                        ctx,
                        child,
                        Some(&slot_parent),
                        child_root_fs,
                        out,
                        counters,
                        depth + 1,
                        z,
                        memo,
                        None,
                    );
                }
            }
        }
    }
    cascade_leave(
        ctx,
        nid,
        cs,
        before_pseudo,
        my_version,
        root_fs,
        out,
        counters,
        depth,
        z,
        memo,
    );
}

#[allow(clippy::too_many_arguments)]
fn pseudo_styles(
    ctx: &CascadeWalkCtx<'_>,
    bucket: &[(usize, u32)],
    nid: NodeId,
    host: &diting_css::ComputedStyle,
    root_fs: f32,
    counters: &mut CounterState,
    depth: usize,
    kind: usize,
    memo: &mut Option<style_memo::MemoRun>,
    host_version: u64,
) -> Option<Box<diting_css::ComputedStyle>> {
    if bucket.is_empty() {
        return None;
    }
    let filtered_idx: Vec<(usize, u32)>;
    let matched_idx: &[(usize, u32)] = match ctx.gated {
        None => bucket,
        Some((base, gates)) => {
            filtered_idx = bucket
                .iter()
                .copied()
                .filter(|&(ri, _)| {
                    ri < base
                        || gates
                            .get(&ri)
                            .is_some_and(|v| v.binary_search(&nid.index()).is_ok())
                })
                .collect();
            if filtered_idx.is_empty() {
                return None;
            }
            &filtered_idx
        }
    };
    if !matched_idx
        .iter()
        .any(|&(ri, _)| ctx.pseudo_content_rule[ri])
    {
        return None;
    }
    if let Some(cached) = memo
        .as_ref()
        .and_then(|m| m.lookup_pseudo(nid, kind, matched_idx, host_version))
    {
        if let Some(m) = memo.as_mut() {
            m.pseudo_hits += 1;
        }
        if ctx.styles_trace {
            P_HITS.with(|c| c.set(c.get() + 1));
        }
        return match cached {
            style_memo::PseudoLookup::Style(style) => Some(style),
            style_memo::PseudoLookup::NoContent => None,
        };
    }
    if let Some(m) = memo.as_mut() {
        m.pseudo_misses += 1;
    }
    if ctx.styles_trace {
        P_MISSES.with(|c| c.set(c.get() + 1));
    }
    let mut p = diting_css::cascade_element_indexed(
        "span",
        ctx.tree,
        nid,
        ctx.rules,
        matched_idx,
        Some(host),
        None,
        root_fs,
        ctx.viewport,
    );
    apply_counter_modifiers(counters, &p.counter_reset, &p.counter_increment, depth);
    let cacheable = p
        .content
        .as_ref()
        .is_none_or(diting_css::ContentValue::is_walk_independent)
        && p.counter_reset.is_empty()
        && p.counter_increment.is_empty();
    let Some(cv) = p.content.as_ref() else {
        if let Some(m) = memo.as_mut() {
            m.record_pseudo(nid, kind, matched_idx, host_version, None, cacheable);
        }
        return None;
    };
    let quotes = p.quotes.clone();
    let mut out = String::new();
    resolve_content_into(
        cv,
        ctx.tree,
        nid,
        counters,
        quotes.as_deref().map(Vec::as_slice),
        &mut out,
    );
    p.content_resolved = Some(out.into_boxed_str());
    if p.display == Some(diting_css::Display::Table) {
        p.display = Some(diting_css::Display::Block);
    }
    if let Some(m) = memo.as_mut() {
        m.record_pseudo(nid, kind, matched_idx, host_version, Some(&p), cacheable);
    }
    Some(Box::new(p))
}
