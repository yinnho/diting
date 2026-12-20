//! Cascade over a `DomTree`: `compute_styles*` and the `@container` plan.
//!
//! The public entry points stay re-exported from the crate root. This
//! module names the neighbors it calls. It does not see the hub's private
//! namespace.

use std::collections::HashMap;

use diting_dom::tree::{DomTree, NodeId};

use crate::container_units::bake_container_units;
use crate::counters::{
    apply_counter_modifiers, pop_out_of_scope, resolve_content_into, CounterState,
};
use crate::style_memo;

/// Compute every element's cascade result for a parsed tree + stylesheet:
/// the production style-resolution pass feeding [`layout_dom`]. Walks the
/// tree once; each element matches the full rule set (O(rules × elements) —
/// fine for page-sized inputs, a matching index is future work), chains
/// inherited properties from the parent's computed style, and applies the
/// inline `style` attribute last.
/// Per-element gating for `@container` arms (moli#282): the container
/// conditions answer against the element's nearest qualifying container
/// ancestor, which only exists after a layout pass — so the plan is built
/// between a probe solve and the final cascade. `gates` is keyed by
/// ABSOLUTE rule index in the extended rule slice (`container arms sit at
/// index >= base_len`); values are ascending DOM node indexes ready for
/// the cascade's binary-search membership test.
pub struct ContainerPlan {
    pub extra_rules: Vec<diting_css::ParsedRule>,
    pub gates: HashMap<usize, Vec<usize>>,
}

struct ContainerStackEntry {
    name: Option<String>,
    w: f32,
    h: f32,
}

/// Evaluate every container rule's inner selectors against the tree and
/// record which elements they reach through a passing container. Rules with
/// container-query units (cqw/cqh/cqi/cqb) in their declarations are split
/// per distinct container size so the units bake to concrete px per group.
/// Cheap negative gate for the @container probe solve: does any inner
/// selector reach any element at all? Selector matching is tree-only, while
/// the probe is a full layout solve; pages shipping unused container rules
/// (framework CSS commonly does) otherwise pay that solve for every dirty
/// layout epoch. A positive answer is not proof the query passes — the
/// probe still decides container ancestry and size conditions.
pub fn container_rules_have_candidates(
    tree: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    container_rules: &[diting_css::ContainerRule],
) -> bool {
    use diting_css::ContainerType;
    let selectors: Vec<&str> = container_rules
        .iter()
        .flat_map(|cr| cr.rules.iter().map(|r| r.selector.as_str()))
        .collect();
    if selectors.is_empty() {
        return false;
    }
    let sets = tree.rule_match_sets(&selectors);
    const MAX_CONTAINER_WALK_DEPTH: usize = 512;
    fn dfs(
        tree: &DomTree,
        styles: &HashMap<NodeId, diting_css::ComputedStyle>,
        sets: &diting_dom::selector::RuleMatchSets,
        nid: NodeId,
        inside_container: bool,
        depth: usize,
    ) -> bool {
        if depth > MAX_CONTAINER_WALK_DEPTH {
            return false;
        }
        let is_element = tree.with_node(nid, |n| n.is_element()).unwrap_or(false);
        if is_element
            && inside_container
            && sets
                .hits
                .values()
                .any(|h| h.binary_search_by_key(&nid.index(), |&(i, _)| i).is_ok())
        {
            return true;
        }
        let is_container = is_element
            && styles
                .get(&nid)
                .is_some_and(|cs| cs.container_type != ContainerType::Normal);
        let inside = inside_container || is_container;
        tree.children(nid)
            .into_iter()
            .any(|child| dfs(tree, styles, sets, child, inside, depth + 1))
    }
    dfs(tree, styles, &sets, tree.document(), false, 0)
}

pub fn container_plan(
    tree: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    boxes: &HashMap<NodeId, (f32, f32)>,
    container_rules: &[diting_css::ContainerRule],
    base_len: usize,
) -> ContainerPlan {
    use diting_css::ContainerType;
    let mut entries: Vec<(
        diting_css::ParsedRule,
        Option<String>,
        Option<diting_css::ContainerCondition>,
    )> = Vec::new();
    for cr in container_rules {
        for r in &cr.rules {
            entries.push((r.clone(), cr.name.clone(), cr.condition.clone()));
        }
    }
    if entries.is_empty() {
        return ContainerPlan {
            extra_rules: Vec::new(),
            gates: HashMap::new(),
        };
    }
    let selectors: Vec<&str> = entries
        .iter()
        .map(|(r, _, _)| r.selector.as_str())
        .collect();
    let sets = tree.rule_match_sets(&selectors);
    // Per inner rule: (node index, container w, container h) in document order.
    let mut acc: Vec<Vec<(usize, f32, f32)>> = vec![Vec::new(); entries.len()];
    const MAX_CONTAINER_WALK_DEPTH: usize = 512;
    #[allow(clippy::too_many_arguments)]
    fn dfs(
        tree: &DomTree,
        styles: &HashMap<NodeId, diting_css::ComputedStyle>,
        boxes: &HashMap<NodeId, (f32, f32)>,
        sets: &diting_dom::selector::RuleMatchSets,
        entries: &[(
            diting_css::ParsedRule,
            Option<String>,
            Option<diting_css::ContainerCondition>,
        )],
        acc: &mut [Vec<(usize, f32, f32)>],
        nid: NodeId,
        stack: &mut Vec<ContainerStackEntry>,
        depth: usize,
    ) {
        if depth > MAX_CONTAINER_WALK_DEPTH {
            return;
        }
        let is_element = tree.with_node(nid, |n| n.is_element()).unwrap_or(false);
        if is_element {
            // The element's own container-type cannot satisfy its own query:
            // gate evaluation runs before the self-push below.
            if !stack.is_empty() {
                for (ri, (_, name, condition)) in entries.iter().enumerate() {
                    if sets
                        .hits
                        .get(&ri)
                        .is_none_or(|h| h.binary_search_by_key(&nid.index(), |&(i, _)| i).is_err())
                    {
                        continue;
                    }
                    let target = stack.iter().rev().find(|c| {
                        name.as_ref()
                            .is_none_or(|n| c.name.as_deref() == Some(n.as_str()))
                    });
                    if let Some(c) = target {
                        if condition.as_ref().is_none_or(|cond| cond.matches(c.w, c.h)) {
                            acc[ri].push((nid.index(), c.w, c.h));
                        }
                    }
                }
            }
            if let Some(cs) = styles.get(&nid) {
                if cs.container_type != ContainerType::Normal {
                    if let Some(&(w, h)) = boxes.get(&nid) {
                        stack.push(ContainerStackEntry {
                            name: cs.container_name.clone(),
                            w,
                            h,
                        });
                    }
                }
            }
        }
        for child in tree.children(nid) {
            dfs(
                tree,
                styles,
                boxes,
                sets,
                entries,
                acc,
                child,
                stack,
                depth + 1,
            );
        }
        if is_element {
            if let Some(cs) = styles.get(&nid) {
                if cs.container_type != ContainerType::Normal && boxes.contains_key(&nid) {
                    stack.pop();
                }
            }
        }
    }
    let mut stack = Vec::new();
    dfs(
        tree,
        styles,
        boxes,
        &sets,
        &entries,
        &mut acc,
        tree.document(),
        &mut stack,
        0,
    );

    let mut extra_rules = Vec::new();
    let mut gates: HashMap<usize, Vec<usize>> = HashMap::new();
    for (ri, (rule, _, _)) in entries.iter().enumerate() {
        let hits = &acc[ri];
        if hits.is_empty() {
            continue;
        }
        let has_cq_units = ["cqw", "cqh", "cqi", "cqb"]
            .iter()
            .any(|u| rule.declarations.contains(u));
        if !has_cq_units {
            let idx = base_len + extra_rules.len();
            let mut nodes: Vec<usize> = hits.iter().map(|(n, _, _)| *n).collect();
            nodes.sort_unstable();
            nodes.dedup();
            extra_rules.push(rule.clone());
            gates.insert(idx, nodes);
        } else {
            // Same selector may answer through different containers → the
            // unit bake differs per container. Group by container size.
            let mut groups: std::collections::HashMap<(i64, i64), (f32, f32, Vec<usize>)> =
                std::collections::HashMap::new();
            for (n, w, h) in hits {
                let key = ((w * 100.0) as i64, (h * 100.0) as i64);
                groups.entry(key).or_insert((*w, *h, Vec::new())).2.push(*n);
            }
            for (_, (w, h, mut nodes)) in groups {
                let idx = base_len + extra_rules.len();
                nodes.sort_unstable();
                nodes.dedup();
                extra_rules.push(rule.with_declarations(bake_container_units(
                    &rule.declarations,
                    w,
                    h,
                )));
                gates.insert(idx, nodes);
            }
        }
    }
    ContainerPlan { extra_rules, gates }
}

/// Flat CSR-shaped rule buckets for one cascade pass. The inverted index
/// used to be `Vec<Vec<(rule, specificity)>>`: on real pages that meant one
/// tiny allocation per matched element per pass, and dropping thousands of
/// those tiny vecs cost more than the cascade itself when a SPA forced
/// repeated layout invalidations. Two large allocations preserve the same
/// ordering (outer loop stays ascending rule index) without the churn.
struct RuleBuckets {
    offsets: Vec<usize>,
    entries: Vec<(usize, u32)>,
}

impl RuleBuckets {
    /// `rows` are `(node slot, rule index, specificity)`, emitted rule-major
    /// (ascending rule index). That input order is what makes each node's
    /// bucket come out in cascade order without a per-node sort.
    fn build(node_slots: usize, rows: &[(usize, usize, u32)]) -> Self {
        let mut counts = vec![0usize; node_slots];
        for &(slot, _, _) in rows {
            counts[slot] += 1;
        }
        let mut offsets = vec![0usize; node_slots + 1];
        for slot in 0..node_slots {
            offsets[slot + 1] = offsets[slot] + counts[slot];
        }
        let mut entries = vec![(0usize, 0u32); rows.len()];
        let mut cursor = offsets[..node_slots].to_vec();
        for &(slot, ri, spec) in rows {
            let at = cursor[slot];
            entries[at] = (ri, spec);
            cursor[slot] = at + 1;
        }
        Self { offsets, entries }
    }

    fn get(&self, slot: usize) -> &[(usize, u32)] {
        &self.entries[self.offsets[slot]..self.offsets[slot + 1]]
    }
}

/// True when a rule's declaration block can set `content`, `counter-reset`, or
/// `counter-increment`. Rules without any of those (e.g. `*, ::before, ::after
/// { box-sizing: border-box }`) can never generate a pseudo box or mutate
/// counter state on their own.
fn rule_declares_content_or_counter(rule: &diting_css::ParsedRule) -> bool {
    rule.parsed_decls().iter().any(|d| {
        !d.is_custom
            && matches!(
                d.name.as_str(),
                "content" | "counter-reset" | "counter-increment"
            )
    })
}

pub fn compute_styles(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    viewport: (f32, f32),
) -> HashMap<NodeId, diting_css::ComputedStyle> {
    // Static renders (screenshot/svg paths): no registered transitions —
    // the cascade values stand.
    compute_styles_timed(
        tree,
        rules,
        &diting_css::KeyframesMap::new(),
        None,
        &[],
        viewport,
        None,
    )
}

/// The animated face of [`compute_styles`]: after the cascade resolves each
/// element, its `animation` shorthand is sampled against the stylesheet's
/// `@keyframes` table at `css_time`. `None` samples the end state (the
/// poster posture for static renders); the video pump feeds real seconds
/// here. Everything the sampler touches is paint-channel only
/// (opacity/transform/stroke-dashoffset), so this runs inside the
/// collect-cache (#395) invalidation domain — `set_css_time` drops the
/// paint-only caches and the next read re-cascades fresh.
#[allow(clippy::too_many_arguments)]
fn compute_styles_impl(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    within_root: Option<NodeId>,
    transitions: &[diting_css::CssTransition],
    gated: Option<(usize, &HashMap<usize, Vec<usize>>)>,
    shadow_ranges: &[(usize, usize, Vec<NodeId>)],
    viewport: (f32, f32),
    css_key: Option<u64>,
) -> HashMap<NodeId, diting_css::ComputedStyle> {
    // styles-trace phase accumulators (#109 walk breakdown): nanoseconds in
    // cascade_element, pseudo_styles, and children() enumeration.
    thread_local! {
        static T_CASCADE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static T_PSEUDO: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static T_CHILDREN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static P_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        static P_MISSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    let styles_trace = std::env::var("DITING_LAYOUT_TRACE").is_ok();
    if styles_trace {
        T_CASCADE.with(|c| c.set(0));
        T_PSEUDO.with(|c| c.set(0));
        T_CHILDREN.with(|c| c.set(0));
        P_HITS.with(|c| c.set(0));
        P_MISSES.with(|c| c.set(0));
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

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn cascade_enter(
        tree: &DomTree,
        rules: &[diting_css::ParsedRule],
        node_rules: &RuleBuckets,
        node_pseudo: &[RuleBuckets; 2],
        pseudo_content_rule: &[bool],
        has_pseudo: bool,
        has_shadows: bool,
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        nid: NodeId,
        parent: Option<&diting_css::ComputedStyle>,
        root_fs: f32,
        counters: &mut CounterState,
        depth: usize,
        gated: Option<(usize, &HashMap<usize, Vec<usize>>)>,
        viewport: (f32, f32),
        zoom_accum: f32,
        memo: &mut Option<style_memo::MemoRun>,
        parent_version: Option<u64>,
        styles_trace: bool,
    ) -> Option<EnteredNode> {
        let tag = tree
            .with_node(nid, |n| n.as_element().map(|e| e.local.clone()))
            .flatten()?;
        // Fast path when `@container` gating is inactive: borrow the precomputed
        // rule bucket slice directly without allocating a per-element Vec.
        let filtered_idx: Vec<(usize, u32)>;
        let matched_idx: &[(usize, u32)] = match gated {
            None => node_rules.get(nid.index()),
            Some((base, gates)) => {
                filtered_idx = node_rules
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
        };
        let t_c = styles_trace.then(std::time::Instant::now);
        // A memo miss keeps one copy of the raw output for the record.
        let (mut cs, fresh) = match memo.as_ref().and_then(|m| m.lookup(tree, &key)) {
            Some(remembered) => (Box::new(remembered), None),
            None => {
                let inline = tree
                    .with_node(nid, |n| n.get_attribute("style").map(|s| s.to_string()))
                    .flatten();
                let raw = diting_css::cascade_element_indexed(
                    tag.as_str(),
                    tree,
                    nid,
                    rules,
                    matched_idx,
                    parent,
                    inline.as_deref(),
                    root_fs,
                    viewport,
                );
                match memo {
                    Some(_) => (Box::new(raw.clone()), Some(raw)),
                    None => (Box::new(raw), None),
                }
            }
        };
        if let Some(t_c) = t_c {
            T_CASCADE.with(|c| c.set(c.get() + t_c.elapsed().as_nanos() as u64));
        }
        // The memo holds raw cascade output; everything after it (animation
        // sample, counters, pseudos, zoom) re-runs each pass.
        if cs.animation.is_some() {
            let anim_fonts = diting_css::FontCtx {
                own: cs.font_size.unwrap_or(root_fs),
                root: root_fs,
                viewport_w: viewport.0,
                viewport_h: viewport.1,
            };
            diting_css::sample_css_animation_with_ctx(
                &mut cs,
                keyframes,
                css_time,
                parent,
                &anim_fonts,
            );
        }
        let my_version = memo.as_mut().map(|m| m.record(tree, &key, fresh, &cs));
        // #120 zoom: this node's accumulated factor — ancestors' product
        // times THIS element's own declaration (`zoom_declared`, never the
        // inherited `zoom`, which already carries the ancestor factor).
        // The cascade above (and every pseudo/child below) must see
        // UNSCALED px — em/% fold against unscaled ancestors — so the
        // geometry scaling happens only at the out.insert at the bottom,
        // on a clone.
        let raw_z = zoom_accum * cs.zoom_declared.unwrap_or(1.0);
        let z = if raw_z.is_finite() && raw_z > 0.0 {
            raw_z.clamp(1e-4, 1e4)
        } else {
            1.0
        };
        // CSS counters: apply this element's own reset/increment before its
        // pseudos resolve. The reset pushes a shadowing counter whose scope
        // lasts until this element's parent's subtree ends (see
        // pop_out_of_scope) — css-lists-3 scoping, not a flat clobber.
        // display:none elements generate no boxes and no counters.
        if cs.display != Some(diting_css::Display::None)
            && (!cs.counter_reset.is_empty() || !cs.counter_increment.is_empty())
        {
            apply_counter_modifiers(counters, &cs.counter_reset, &cs.counter_increment, depth);
        }
        // Generated content: pseudo-element rules cascade a synthetic span
        // against the host's own matched set and hang off the host's
        // computed style; build_element synthesizes their boxes. ::before
        // resolves before the children and ::after after — quote depth and
        // counter mutations interleave with the subtree walk (css-content-3
        // box order), so one-shot resolution would close quotes opened
        // before the children ever ran.
        let before_pseudo = if has_pseudo {
            let t_p = styles_trace.then(std::time::Instant::now);
            let before = pseudo_styles(
                tree,
                rules,
                node_pseudo[0].get(nid.index()),
                pseudo_content_rule,
                nid,
                &cs,
                root_fs,
                counters,
                depth,
                gated,
                viewport,
                0,
                memo,
                my_version.unwrap_or(style_memo::ROOT_PARENT),
                styles_trace,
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
        // Composed-tree children, each paired with its flat-tree
        // inheritance parent. A shadow host's shadow children inherit from
        // the host; a slot's assigned light children inherit from the SLOT
        // (pinned to Chrome 2026-09-16: `color` on the slot colors the
        // slotted child, and with it undeclared the host's value walks
        // through) — so the slot is walked before its assigned nodes and
        // its computed style is already in `out` when they cascade. A slot
        // with nothing assigned composes nothing here; its own visit
        // enumerates the fallback children against it. Unassigned light
        // children of a host are never visited — they render nothing, so
        // no computed style either.
        let slot_consumed = has_shadows
            && tree.is_html_slot_element(nid)
            && tree.assigned_nodes(nid).is_some_and(|a| !a.is_empty());
        let t_ch = styles_trace.then(std::time::Instant::now);
        let walk: ChildWalk = if slot_consumed {
            ChildWalk::Direct(Vec::new())
        } else {
            let raw: Vec<NodeId> = if has_shadows {
                match tree.shadow_root(nid) {
                    Some(root) => tree.children(root),
                    None => tree.children(nid),
                }
            } else {
                tree.children(nid)
            };
            if !has_shadows
                || !raw.iter().any(|&child| {
                    tree.is_html_slot_element(child) && tree.assigned_nodes(child).is_some()
                })
            {
                ChildWalk::Direct(raw)
            } else {
                let mut w = Vec::with_capacity(raw.len());
                for child in raw {
                    w.push((child, nid));
                    if tree.is_html_slot_element(child) {
                        if let Some(assigned) = tree.assigned_nodes(child) {
                            for node in assigned {
                                w.push((node, child));
                            }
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
        tree: &DomTree,
        rules: &[diting_css::ParsedRule],
        node_pseudo: &[RuleBuckets; 2],
        pseudo_content_rule: &[bool],
        has_pseudo: bool,
        nid: NodeId,
        mut cs: Box<diting_css::ComputedStyle>,
        before_pseudo: Option<Box<diting_css::ComputedStyle>>,
        my_version: Option<u64>,
        root_fs: f32,
        out: &mut HashMap<NodeId, diting_css::ComputedStyle>,
        counters: &mut CounterState,
        depth: usize,
        gated: Option<(usize, &HashMap<usize, Vec<usize>>)>,
        viewport: (f32, f32),
        z: f32,
        memo: &mut Option<style_memo::MemoRun>,
        styles_trace: bool,
    ) {
        let after_pseudo = if has_pseudo {
            let t_p = styles_trace.then(std::time::Instant::now);
            let after = pseudo_styles(
                tree,
                rules,
                node_pseudo[1].get(nid.index()),
                pseudo_content_rule,
                nid,
                &cs,
                root_fs,
                counters,
                depth,
                gated,
                viewport,
                1,
                memo,
                my_version.unwrap_or(style_memo::ROOT_PARENT),
                styles_trace,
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
            }));
        }
        pop_out_of_scope(counters, depth);
        // #120 zoom: scale geometry px into display coordinates now that the
        // whole subtree (children inherited unscaled values, pseudos cascaded
        // against the unscaled host) has been walked. Pseudo boxes ride the
        // host's factor — they have no children of their own. Off zoom
        // subtrees (z == 1) nothing is cloned; the cascade output lands as-is.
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
    fn visit(
        tree: &DomTree,
        rules: &[diting_css::ParsedRule],
        node_rules: &RuleBuckets,
        node_pseudo: &[RuleBuckets; 2],
        pseudo_content_rule: &[bool],
        has_pseudo: bool,
        has_shadows: bool,
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        nid: NodeId,
        parent: Option<&diting_css::ComputedStyle>,
        root_fs: f32,
        out: &mut HashMap<NodeId, diting_css::ComputedStyle>,
        counters: &mut CounterState,
        depth: usize,
        gated: Option<(usize, &HashMap<usize, Vec<usize>>)>,
        viewport: (f32, f32),
        zoom_accum: f32,
        memo: &mut Option<style_memo::MemoRun>,
        parent_version: Option<u64>,
        styles_trace: bool,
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
            tree,
            rules,
            node_rules,
            node_pseudo,
            pseudo_content_rule,
            has_pseudo,
            has_shadows,
            keyframes,
            css_time,
            nid,
            parent,
            root_fs,
            counters,
            depth,
            gated,
            viewport,
            zoom_accum,
            memo,
            parent_version,
            styles_trace,
        )
        else {
            return;
        };
        match walk {
            ChildWalk::Direct(children) => {
                for child in children {
                    visit(
                        tree,
                        rules,
                        node_rules,
                        node_pseudo,
                        pseudo_content_rule,
                        has_pseudo,
                        has_shadows,
                        keyframes,
                        css_time,
                        child,
                        Some(&cs),
                        child_root_fs,
                        out,
                        counters,
                        depth + 1,
                        gated,
                        viewport,
                        z,
                        memo,
                        my_version,
                        styles_trace,
                    );
                }
            }
            ChildWalk::Slotted(pairs) => {
                for (child, inherit_from) in pairs {
                    if inherit_from == nid {
                        visit(
                            tree,
                            rules,
                            node_rules,
                            node_pseudo,
                            pseudo_content_rule,
                            has_pseudo,
                            has_shadows,
                            keyframes,
                            css_time,
                            child,
                            Some(&cs),
                            child_root_fs,
                            out,
                            counters,
                            depth + 1,
                            gated,
                            viewport,
                            z,
                            memo,
                            my_version,
                            styles_trace,
                        );
                    } else {
                        let slot_parent = slot_parent_style(out, inherit_from, &cs);
                        visit(
                            tree,
                            rules,
                            node_rules,
                            node_pseudo,
                            pseudo_content_rule,
                            has_pseudo,
                            has_shadows,
                            keyframes,
                            css_time,
                            child,
                            Some(&slot_parent),
                            child_root_fs,
                            out,
                            counters,
                            depth + 1,
                            gated,
                            viewport,
                            z,
                            memo,
                            None,
                            styles_trace,
                        );
                    }
                }
            }
        }
        cascade_leave(
            tree,
            rules,
            node_pseudo,
            pseudo_content_rule,
            has_pseudo,
            nid,
            cs,
            before_pseudo,
            my_version,
            root_fs,
            out,
            counters,
            depth,
            gated,
            viewport,
            z,
            memo,
            styles_trace,
        );
    }
    // Pseudo-element rules (::before/::after) for one host: the caller hands
    // in the host's pre-bucketed pseudo matches (slot 0 = before, 1 = after;
    // the selector layer kept pseudo rules OUT of the normal buckets), and
    // each kind cascades a synthetic span whose parent is the host —
    // undeclared properties inherit exactly like a real child's would.
    #[allow(clippy::too_many_arguments)]
    fn pseudo_styles(
        tree: &DomTree,
        rules: &[diting_css::ParsedRule],
        bucket: &[(usize, u32)],
        pseudo_content_rule: &[bool],
        nid: NodeId,
        host: &diting_css::ComputedStyle,
        root_fs: f32,
        counters: &mut CounterState,
        depth: usize,
        gated: Option<(usize, &HashMap<usize, Vec<usize>>)>,
        viewport: (f32, f32),
        kind: usize,
        memo: &mut Option<style_memo::MemoRun>,
        host_version: u64,
        styles_trace: bool,
    ) -> Option<Box<diting_css::ComputedStyle>> {
        if bucket.is_empty() {
            return None;
        }
        // Fast path when `@container` gating is inactive: `bucket` IS the
        // matched index list, so a memo hit performs zero heap allocations.
        let filtered_idx: Vec<(usize, u32)>;
        let matched_idx: &[(usize, u32)] = match gated {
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
        // Even after @container gating, if no remaining matched rule declares
        // `content` or counter modifiers, this pseudo cannot generate a box or
        // touch counter state.
        if !matched_idx.iter().any(|&(ri, _)| pseudo_content_rule[ri]) {
            return None;
        }
        // Reset-style sheets (`*, ::before, ::after`) and design-system
        // decorative pseudos (`content: ""` / literal strings / `attr(...)`)
        // neither read nor mutate tree-walk counter/quote state. Any host
        // attribute edit already misses the host entry and clears its cached
        // pseudos, so the host-versioned memo entry is the whole input.
        if let Some(cached) = memo
            .as_ref()
            .and_then(|m| m.lookup_pseudo(nid, kind, matched_idx, host_version))
        {
            if let Some(m) = memo.as_mut() {
                m.pseudo_hits += 1;
            }
            if styles_trace {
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
        if styles_trace {
            P_MISSES.with(|c| c.set(c.get() + 1));
        }
        // Tag "span": the UA sheet's inline display and none of the
        // tag-gated UA branches (their attribute reads fire only on
        // a/td/th/tr hosts).
        let mut p = diting_css::cascade_element_indexed(
            "span",
            tree,
            nid,
            rules,
            matched_idx,
            Some(host),
            None,
            root_fs,
            viewport,
        );
        // attr() resolves against the HOST's attributes; a missing
        // attribute yields the empty string. Counters and quotes resolve
        // against the walk state: the pseudo's OWN reset/increment apply
        // to the persistent state (css-lists-3 — `li::before
        // {counter-increment: item}` is the canonical pattern; the entry
        // lives at the host's depth, so it survives the host's own
        // subtree exit and dies with the host's parent). The flattened
        // text rides `content_resolved` for the box builder — `content`
        // stays symbolic so the gCS face serves Chrome's functional
        // shape (#19).
        apply_counter_modifiers(counters, &p.counter_reset, &p.counter_increment, depth);
        let cacheable = p
            .content
            .as_ref()
            .is_none_or(diting_css::ContentValue::is_walk_independent)
            && p.counter_reset.is_empty()
            && p.counter_increment.is_empty();
        let Some(cv) = p.content.as_ref() else {
            // `content: none` / `normal` (or unresolved var): no generated box.
            // Store a compact `NoContent` sentinel in the memo instead of a
            // full ComputedStyle and avoid attaching an empty `Box<PseudoPair>`.
            if let Some(m) = memo.as_mut() {
                m.record_pseudo(nid, kind, matched_idx, host_version, None, cacheable);
            }
            return None;
        };
        let quotes = p.quotes.clone();
        let mut out = String::new();
        resolve_content_into(
            cv,
            tree,
            nid,
            counters,
            quotes.as_deref().map(Vec::as_slice),
            &mut out,
        );
        p.content_resolved = Some(out.into_boxed_str());
        // Clearfix box: display:table coerces to block — the generated
        // box needs flow presence (it becomes a taffy child of the host),
        // not the table walk.
        if p.display == Some(diting_css::Display::Table) {
            p.display = Some(diting_css::Display::Block);
        }
        if let Some(m) = memo.as_mut() {
            m.record_pseudo(nid, kind, matched_idx, host_version, Some(&p), cacheable);
        }
        Some(Box::new(p))
    }
    // One querySelectorAll per RULE over the whole document, sorted for the
    // binary search in visit. This replaces the per-element-per-rule full-doc
    // scan that made style resolution quadratic-cubic on real pages.
    // One bucketed tree walk replaces one full-document querySelectorAll
    // per rule: the rightmost-compound rule hash (see RuleMatchSets for
    // the WeChat numbers behind this) builds every rule's document match
    // set AND each selector's specificity in a single pass, both sorted
    // once for the binary searches in visit.
    let t_styles = styles_trace.then(std::time::Instant::now);
    // Scope the match intermediates (`rule_selectors`, `normal_rows`,
    // `pseudo_rows`, `outer_sets`, `shadow_sets`) so they drop before `visit`
    // allocates `out` and updates `StyleMemo`.
    let (node_rules, node_pseudo, pseudo_content_rule, has_pseudo, matched_rule_sets_len, t_match) = {
        let rule_selectors: Vec<&str> = rules.iter().map(|r| r.selector.as_str()).collect();
        // The document run probes document(+shadow) descendants; a within-run
        // probes only the orphan root's subtree (rule_match_sets_within). A
        // css-keyed run syncs the tree's persisted hit sets incrementally
        // instead of re-matching the whole sheet (#111) — the gated and within
        // faces pass None and leave the cache untouched (the gated pass matches
        // an extended rule table; a within pass matches an orphan subtree).
        // The incremental face hands out an Arc to the parked hit sets (the
        // next sync reclaims them in place when this handle is dropped); the
        // one-shot faces wrap their fresh sets to keep the arms one type.
        let node_slots = tree.node_slot_count();
        let mut normal_rows = Vec::new();
        let mut pseudo_rows = [Vec::new(), Vec::new()];
        let matched_rule_sets_len: usize;
        let t_match;
        if shadow_ranges.is_empty() && (within_root.is_some() || tree.shadow_roots().is_empty()) {
            let sets = match (within_root, css_key) {
                (Some(root), _) => {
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
            let outer_sets: std::sync::Arc<diting_dom::selector::RuleMatchSets> =
                match (gated, css_key) {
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

            // Push directly into flat `normal_rows` / `pseudo_rows` instead of
            // allocating `3 * rules.len()` intermediate `Vec`s per pass, then
            // sort in place by `(abs_ri, node_slot)` only when shadow rules exist
            // (`outer_indices` alone is already strictly ascending by `abs_ri`).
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
                        normal_rows.push((
                            hi,
                            abs_ri,
                            spec | diting_css::SHADOW_ENCAPSULATED_SPEC_BIT,
                        ));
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
        // Elide pseudo rows for elements whose matched pseudo rules declare
        // neither `content` nor counter modifiers (e.g. `*, ::before, ::after
        // { box-sizing: border-box }`). Elements that DO match at least one
        // content/counter pseudo rule retain ALL their matched pseudo rules
        // (including resets) so their cascaded pseudo style stays bit-identical.
        let mut pseudo_content_rule = Vec::new();
        if !pseudo_rows[0].is_empty() || !pseudo_rows[1].is_empty() {
            let mut checked = vec![0u8; rules.len()];
            let mut elem_has_content = [vec![false; node_slots], vec![false; node_slots]];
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
                        elem_has_content[slot][hi] = true;
                    }
                }
                pseudo_rows[slot].retain(|&(hi, _, _)| elem_has_content[slot][hi]);
            }
            if !pseudo_rows[0].is_empty() || !pseudo_rows[1].is_empty() {
                pseudo_content_rule = checked.into_iter().map(|s| s == 2).collect();
            }
        }
        let has_pseudo = !pseudo_rows[0].is_empty() || !pseudo_rows[1].is_empty();
        let node_rules = RuleBuckets::build(node_slots, &normal_rows);
        let node_pseudo = [
            RuleBuckets::build(node_slots, &pseudo_rows[0]),
            RuleBuckets::build(node_slots, &pseudo_rows[1]),
        ];
        (
            node_rules,
            node_pseudo,
            pseudo_content_rule,
            has_pseudo,
            matched_rule_sets_len,
            t_match,
        )
    };
    let t_buckets = t_styles.map(|t| t.elapsed()).unwrap_or_default();

    // The memo rides the document faces only: a within-run styles an orphan
    // subtree against a default root, and the plain uncached face
    // (screenshot paths, css_key None) is one-shot. DITING_STYLE_MEMO=0
    // turns it off for A/B triage.
    let use_memo = match (
        within_root,
        !shadow_ranges.is_empty() || gated.is_some(),
        css_key,
    ) {
        (Some(_), _, _) => false,
        (None, true, _) => true,
        (None, false, Some(_)) => true,
        (None, false, None) => false,
    } && std::env::var("DITING_STYLE_MEMO").as_deref() != Ok("0");
    let memo_css_key = if gated.is_some() { None } else { css_key };
    let has_shadows = !tree.shadow_roots().is_empty();
    let mut memo =
        use_memo.then(|| style_memo::MemoRun::begin(tree, rules, viewport, memo_css_key));
    let mut out = HashMap::with_capacity(if within_root.is_some() {
        64
    } else {
        tree.node_slot_count() / 2 + 16
    });
    let mut counters = CounterState::default();
    match within_root {
        Some(root) => {
            if tree.with_node(root, |n| n.is_element()).unwrap_or(false) {
                visit(
                    tree,
                    rules,
                    &node_rules,
                    &node_pseudo,
                    &pseudo_content_rule,
                    has_pseudo,
                    has_shadows,
                    keyframes,
                    css_time,
                    root,
                    None,
                    diting_css::DEFAULT_ROOT_FONT_SIZE,
                    &mut out,
                    &mut counters,
                    0,
                    gated,
                    viewport,
                    1.0,
                    &mut memo,
                    Some(style_memo::ROOT_PARENT),
                    styles_trace,
                );
            } else {
                for child in tree.children(root) {
                    visit(
                        tree,
                        rules,
                        &node_rules,
                        &node_pseudo,
                        &pseudo_content_rule,
                        has_pseudo,
                        has_shadows,
                        keyframes,
                        css_time,
                        child,
                        None,
                        diting_css::DEFAULT_ROOT_FONT_SIZE,
                        &mut out,
                        &mut counters,
                        0,
                        gated,
                        viewport,
                        1.0,
                        &mut memo,
                        Some(style_memo::ROOT_PARENT),
                        styles_trace,
                    );
                }
            }
        }
        None => {
            for child in tree.children(tree.document()) {
                visit(
                    tree,
                    rules,
                    &node_rules,
                    &node_pseudo,
                    &pseudo_content_rule,
                    has_pseudo,
                    has_shadows,
                    keyframes,
                    css_time,
                    child,
                    None,
                    diting_css::DEFAULT_ROOT_FONT_SIZE,
                    &mut out,
                    &mut counters,
                    0,
                    gated,
                    viewport,
                    1.0,
                    &mut memo,
                    Some(style_memo::ROOT_PARENT),
                    styles_trace,
                );
            }
        }
    }
    // Exit-phase transition sampling (CSS transitions batch): registered
    // entries override cascade values once per pass, after the visit.
    if !transitions.is_empty() {
        diting_css::sample_css_transitions(transitions, css_time, &mut out);
    }
    let (memo_hits, memo_misses) = memo.as_ref().map_or((0, 0), |m| (m.hits, m.misses));
    if let Some(m) = memo {
        m.finish(tree);
    }
    if let Some(t_styles) = t_styles {
        let total_matched: usize = node_rules.entries.len();
        let (a_cascade, a_pseudo, a_children, p_hits, p_misses) = (
            T_CASCADE.with(|c| c.get()),
            T_PSEUDO.with(|c| c.get()),
            T_CHILDREN.with(|c| c.get()),
            P_HITS.with(|c| c.get()),
            P_MISSES.with(|c| c.get()),
        );
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!(
                "[styles-trace] rules={} elements={} memo_hits={} memo_misses={} pseudo_hits={} pseudo_misses={} rule_match_sets={} matched={} match={:?} buckets={:?} walk={:?} cascade={:?} pseudo={:?} children={:?} total={:?}\n",
                rules.len(),
                out.len(),
                memo_hits,
                memo_misses,
                p_hits,
                p_misses,
                matched_rule_sets_len,
                total_matched,
                t_match,
                t_buckets - t_match,
                t_styles.elapsed() - t_buckets,
                std::time::Duration::from_nanos(a_cascade),
                std::time::Duration::from_nanos(a_pseudo),
                std::time::Duration::from_nanos(a_children),
                t_styles.elapsed(),
            ),
        );
    }
    out
}

/// Document-rooted style resolution (main path). `css_key` identifies the
/// collected css bytes the rules were parsed from: when supplied (and
/// unchanged since the last run) the rule match sets sync incrementally
/// against the tree's dirty registry instead of re-matching the sheet.
#[allow(clippy::too_many_arguments)]
pub fn compute_styles_timed(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    transitions: &[diting_css::CssTransition],
    viewport: (f32, f32),
    css_key: Option<u64>,
) -> HashMap<NodeId, diting_css::ComputedStyle> {
    compute_styles_impl(
        tree,
        rules,
        keyframes,
        css_time,
        None,
        transitions,
        None,
        &[],
        viewport,
        css_key,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compute_styles_shadow_scoped(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    transitions: &[diting_css::CssTransition],
    shadow_ranges: &[(usize, usize, Vec<NodeId>)],
    gated: Option<(usize, &HashMap<usize, Vec<usize>>)>,
    viewport: (f32, f32),
) -> HashMap<NodeId, diting_css::ComputedStyle> {
    compute_styles_shadow_scoped_cached(
        tree,
        rules,
        keyframes,
        css_time,
        transitions,
        shadow_ranges,
        gated,
        viewport,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compute_styles_shadow_scoped_cached(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    transitions: &[diting_css::CssTransition],
    shadow_ranges: &[(usize, usize, Vec<NodeId>)],
    gated: Option<(usize, &HashMap<usize, Vec<usize>>)>,
    viewport: (f32, f32),
    css_key: Option<u64>,
) -> HashMap<NodeId, diting_css::ComputedStyle> {
    compute_styles_impl(
        tree,
        rules,
        keyframes,
        css_time,
        None,
        transitions,
        gated,
        shadow_ranges,
        viewport,
        css_key,
    )
}

/// Second-pass face for `@container` arms (moli#282): `gates` maps ABSOLUTE
/// rule indexes (>= `base_len`, the container arms appended past the base
/// rules) to the elements that reached them through a passing container.
/// Callers build the plan from a probe pass's geometry, extend `rules` with
/// the plan's extra rules, and re-cascade through here — the gated arms
/// then match exactly those elements.
#[allow(clippy::too_many_arguments)]
pub fn compute_styles_gated(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    transitions: &[diting_css::CssTransition],
    base_len: usize,
    gates: &HashMap<usize, Vec<usize>>,
    viewport: (f32, f32),
) -> HashMap<NodeId, diting_css::ComputedStyle> {
    compute_styles_impl(
        tree,
        rules,
        keyframes,
        css_time,
        None,
        transitions,
        Some((base_len, gates)),
        &[],
        viewport,
        None,
    )
}

/// Subtree variant (fabricated iframe documents, obscura #976 family): the
/// orphan root plays the root-element role — no parent cascade, default
/// root font size — and the rule match sets probe only its descendants.
pub fn compute_styles_timed_within(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    root: NodeId,
    transitions: &[diting_css::CssTransition],
    viewport: (f32, f32),
) -> HashMap<NodeId, diting_css::ComputedStyle> {
    compute_styles_impl(
        tree,
        rules,
        keyframes,
        css_time,
        Some(root),
        transitions,
        None,
        &[],
        viewport,
        None,
    )
}
