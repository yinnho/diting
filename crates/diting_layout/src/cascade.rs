//! Cascade over a `DomTree`: `compute_styles*` and the `@container` plan.
//!
//! The public entry points stay re-exported from the crate root. This
//! module names the neighbors it calls. It does not see the hub's private
//! namespace.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use diting_dom::tree::{DomTree, NodeId};

/// Sparse per-node animated custom-property overrides (WAAPI / CSSTransition)
/// injected into the single Rust cascade pass so `var()` and inheritance resolve
/// identically for animated and static custom properties.
pub type AnimCustomOverrides = HashMap<NodeId, Vec<(String, Option<String>)>>;

thread_local! {
    static ANIM_CUSTOM_OVERRIDES: RefCell<Option<Arc<AnimCustomOverrides>>> = const { RefCell::new(None) };
}

struct AnimCustomGuard(Option<Arc<AnimCustomOverrides>>);
impl Drop for AnimCustomGuard {
    fn drop(&mut self) {
        ANIM_CUSTOM_OVERRIDES.with(|cell| {
            *cell.borrow_mut() = self.0.take();
        });
    }
}

/// Read the current thread-local animated custom-property overrides (if any).
#[inline]
pub(crate) fn current_anim_custom_overrides() -> Option<Arc<AnimCustomOverrides>> {
    ANIM_CUSTOM_OVERRIDES.with(|cell| cell.borrow().clone())
}

/// Scope live WAAPI / `CSSTransition` `--*` custom-property overrides across
/// a `compute_styles*` call without mutating its signature.
pub fn with_anim_custom_overrides<R>(
    overrides: Option<Arc<AnimCustomOverrides>>,
    f: impl FnOnce() -> R,
) -> R {
    let next = overrides.filter(|m| !m.is_empty());
    let prev = ANIM_CUSTOM_OVERRIDES.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), next));
    let _guard = AnimCustomGuard(prev);
    f()
}

use crate::cascade_walk::{
    BuiltCascadeBuckets, CascadeWalkCtx, StyleSink, build_cascade_buckets,
    read_styles_trace_counters, reset_styles_trace_counters, visit,
};
use crate::container_units::bake_container_units;
use crate::counters::CounterState;
use crate::solve_fixup::StyleLookup;
use crate::style_memo;
use crate::style_tree::SharedStyleMap;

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
pub fn container_rules_have_candidates<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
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
    fn dfs<S: StyleLookup>(
        tree: &DomTree,
        styles: &S,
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
                .get_style(&nid)
                .is_some_and(|cs| cs.container_type != ContainerType::Normal);
        let inside = inside_container || is_container;
        tree.children(nid)
            .into_iter()
            .any(|child| dfs(tree, styles, sets, child, inside, depth + 1))
    }
    dfs(tree, styles, &sets, tree.document(), false, 0)
}

pub fn container_plan<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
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
    fn dfs<S: StyleLookup>(
        tree: &DomTree,
        styles: &S,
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
                    if let Some(c) = target
                        && condition.as_ref().is_none_or(|cond| cond.matches(c.w, c.h))
                    {
                        acc[ri].push((nid.index(), c.w, c.h));
                    }
                }
            }
            if let Some(cs) = styles.get_style(&nid)
                && cs.container_type != ContainerType::Normal
                && let Some(&(w, h)) = boxes.get(&nid)
            {
                stack.push(ContainerStackEntry {
                    name: cs.container_name.clone(),
                    w,
                    h,
                });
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
        if is_element
            && let Some(cs) = styles.get_style(&nid)
            && cs.container_type != ContainerType::Normal
            && boxes.contains_key(&nid)
        {
            stack.pop();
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
fn compute_styles_impl<S: StyleSink>(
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
) -> S {
    let styles_trace = std::env::var("DITING_LAYOUT_TRACE").is_ok();
    if styles_trace {
        reset_styles_trace_counters();
    }
    let t_styles = styles_trace.then(std::time::Instant::now);
    let BuiltCascadeBuckets { storage, t_match } = build_cascade_buckets(
        tree,
        rules,
        within_root,
        gated,
        shadow_ranges,
        css_key,
        t_styles,
    );
    let t_buckets = t_styles.map(|t| t.elapsed()).unwrap_or_default();

    let anim_custom_arc = ANIM_CUSTOM_OVERRIDES.with(|cell| cell.borrow().clone());
    let anim_custom = anim_custom_arc.as_deref();
    let use_memo = anim_custom.is_none()
        && match (
            within_root,
            !shadow_ranges.is_empty() || gated.is_some(),
            css_key,
        ) {
            (Some(_), false, Some(_)) => true,
            (Some(_), _, _) => false,
            (None, true, _) => true,
            (None, false, Some(_)) => true,
            (None, false, None) => false,
        }
        && std::env::var("DITING_STYLE_MEMO").as_deref() != Ok("0");
    let memo_css_key = if gated.is_some() { None } else { css_key };
    let walk_ctx = CascadeWalkCtx {
        tree,
        rules,
        buckets: &storage,
        has_pseudo: storage.has_pseudo(),
        has_shadows: match within_root {
            Some(root) => tree.subtree_has_shadow_roots(root),
            None => tree.has_connected_shadow_roots(),
        },
        keyframes,
        css_time,
        gated,
        viewport,
        styles_trace,
        anim_custom,
    };
    let mut memo = use_memo
        .then(|| style_memo::MemoRun::begin(tree, rules, viewport, memo_css_key, within_root));
    let init_cap = memo.as_ref().map_or(64, |m| m.entry_count().max(64));
    let mut out = S::with_capacity(init_cap);
    let mut counters = CounterState::default();
    let root_nodes: Vec<NodeId> = match within_root {
        Some(root) if tree.with_node(root, |n| n.is_element()).unwrap_or(false) => vec![root],
        Some(root) => tree.children(root),
        None => tree.children(tree.document()),
    };
    for node in root_nodes {
        visit(
            &walk_ctx,
            node,
            None,
            diting_css::DEFAULT_ROOT_FONT_SIZE,
            &mut out,
            &mut counters,
            0,
            1.0,
            &mut memo,
            Some(style_memo::ROOT_PARENT),
        );
    }
    out.apply_transitions(transitions, css_time);
    let (memo_hits, memo_misses) = memo.as_ref().map_or((0, 0), |m| (m.hits, m.misses));
    let record_layout_summary = transitions.is_empty()
        && anim_custom.is_none()
        && memo.as_ref().is_some_and(|m| m.layout_count == out.len());
    if let Some(m) = memo {
        m.finish(tree, record_layout_summary);
    } else if let Some(root) = within_root {
        style_memo::clear_last_layout_summary_within(tree, root);
    } else {
        style_memo::clear_last_layout_summary(tree);
    }
    let matched_rule_sets_len = storage.matched_rule_sets_len();
    let total_matched = if t_styles.is_some() {
        storage.total_matched_entries()
    } else {
        0
    };
    storage.return_to_memo(tree);
    if let Some(t_styles) = t_styles {
        let (a_cascade, a_pseudo, a_children, p_hits, p_misses) = read_styles_trace_counters();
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
    compute_styles_timed_within_cached(
        tree,
        rules,
        keyframes,
        css_time,
        root,
        transitions,
        viewport,
        None,
    )
}

/// Subtree cascade variant with an optional `css_key` enabling per-element
/// `StyleMemo` reuse in the separate iframe memo slot.
#[allow(clippy::too_many_arguments)]
pub fn compute_styles_timed_within_cached(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    root: NodeId,
    transitions: &[diting_css::CssTransition],
    viewport: (f32, f32),
    css_key: Option<u64>,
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
        css_key,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compute_styles_timed_shared(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    transitions: &[diting_css::CssTransition],
    viewport: (f32, f32),
    css_key: Option<u64>,
) -> SharedStyleMap {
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
pub fn compute_styles_shadow_scoped_shared(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    transitions: &[diting_css::CssTransition],
    shadow_ranges: &[(usize, usize, Vec<NodeId>)],
    gated: Option<(usize, &HashMap<usize, Vec<usize>>)>,
    viewport: (f32, f32),
) -> SharedStyleMap {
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
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compute_styles_shadow_scoped_cached_shared(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    transitions: &[diting_css::CssTransition],
    shadow_ranges: &[(usize, usize, Vec<NodeId>)],
    gated: Option<(usize, &HashMap<usize, Vec<usize>>)>,
    viewport: (f32, f32),
    css_key: Option<u64>,
) -> SharedStyleMap {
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

#[allow(clippy::too_many_arguments)]
pub fn compute_styles_shadow_scoped_within_cached_shared(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    root: NodeId,
    transitions: &[diting_css::CssTransition],
    shadow_ranges: &[(usize, usize, Vec<NodeId>)],
    viewport: (f32, f32),
    css_key: Option<u64>,
) -> SharedStyleMap {
    compute_styles_impl(
        tree,
        rules,
        keyframes,
        css_time,
        Some(root),
        transitions,
        None,
        shadow_ranges,
        viewport,
        css_key,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compute_styles_gated_shared(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    transitions: &[diting_css::CssTransition],
    base_len: usize,
    gates: &HashMap<usize, Vec<usize>>,
    viewport: (f32, f32),
) -> SharedStyleMap {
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

#[allow(clippy::too_many_arguments)]
pub fn compute_styles_timed_within_shared(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    root: NodeId,
    transitions: &[diting_css::CssTransition],
    viewport: (f32, f32),
) -> SharedStyleMap {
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

#[allow(clippy::too_many_arguments)]
pub fn compute_styles_timed_within_cached_shared(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    root: NodeId,
    transitions: &[diting_css::CssTransition],
    viewport: (f32, f32),
    css_key: Option<u64>,
) -> SharedStyleMap {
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
        css_key,
    )
}

#[cfg(test)]
mod within_incremental_tests {
    use super::*;
    use diting_dom::tree::{Attribute, NodeData};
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

    #[test]
    fn compute_styles_timed_within_cached_matches_uncached_including_root_and_mutations() {
        let tree = diting_dom::parse_html(
            "<!DOCTYPE html><html><body><div id=\"host\" class=\"box\"></div></body></html>",
        );
        let iframe_root = tree.new_node(mk_el("html", &[]));
        tree.set_subdoc_root(iframe_root, true);
        let iframe_body = tree.new_node(mk_el("body", &[]));
        let card = tree.new_node(mk_el("div", &[("class", "card")]));
        let item = tree.new_node(mk_el("span", &[("class", "item")]));
        tree.append_child(iframe_root, iframe_body);
        tree.append_child(iframe_body, card);
        tree.append_child(card, item);

        let iframe_css = r#"
            :root { --accent: rgb(10, 20, 30); color: rgb(1, 2, 3); }
            .card { color: var(--accent); }
            .card.hot { opacity: 0.5; }
            .card:has(.flag) { width: 120px; }
        "#;
        let main_css = ".box { width: 200px; } .box.active { opacity: 0.25; }";
        let (iframe_rules, iframe_kf) = diting_css::parse_stylesheet_timed(
            iframe_css,
            (800.0, 600.0),
            diting_css::CssMediaType::Screen,
        );
        let (main_rules, main_kf) = diting_css::parse_stylesheet_timed(
            main_css,
            (800.0, 600.0),
            diting_css::CssMediaType::Screen,
        );

        // Prime both main-doc and iframe cached cascades.
        let main0 = compute_styles_timed(
            &tree,
            &main_rules,
            &main_kf,
            None,
            &[],
            (800.0, 600.0),
            Some(1),
        );
        let sub0 = compute_styles_timed_within_cached(
            &tree,
            &iframe_rules,
            &iframe_kf,
            None,
            iframe_root,
            &[],
            (400.0, 300.0),
            Some(2),
        );
        let sub0_uncached = compute_styles_timed_within(
            &tree,
            &iframe_rules,
            &iframe_kf,
            None,
            iframe_root,
            &[],
            (400.0, 300.0),
        );
        assert_eq!(sub0, sub0_uncached);
        assert_eq!(
            sub0.get(&iframe_root).and_then(|s| s.color),
            Some(diting_css::Color(1, 2, 3, 255)),
            ":root rule must apply to subdoc_root in within cascade"
        );
        assert_eq!(
            sub0.get(&card).and_then(|s| s.color),
            Some(diting_css::Color(10, 20, 30, 255)),
            ":root custom property must inherit into subdoc_root descendants"
        );

        // Mutate iframe + interleave main-doc cascade: neither loses dirty stamps.
        tree.set_attribute_noted(card, "class", "card hot");
        tree.set_attribute_noted(item, "class", "item flag");
        let host = tree.get_element_by_id("host").unwrap();
        tree.set_attribute_noted(host, "class", "box active");

        let main1 = compute_styles_timed(
            &tree,
            &main_rules,
            &main_kf,
            None,
            &[],
            (800.0, 600.0),
            Some(1),
        );
        assert_ne!(
            main0.get(&host).and_then(|s| s.opacity),
            main1.get(&host).and_then(|s| s.opacity)
        );

        let sub1 = compute_styles_timed_within_cached(
            &tree,
            &iframe_rules,
            &iframe_kf,
            None,
            iframe_root,
            &[],
            (400.0, 300.0),
            Some(2),
        );
        // Incremental iframe layout identity must match compute_layout_identity bit-for-bit.
        assert_eq!(
            crate::last_cascade_layout_identity_within(&tree, iframe_root),
            Some(crate::compute_layout_identity(&sub1))
        );
        let sub1_uncached = compute_styles_timed_within(
            &tree,
            &iframe_rules,
            &iframe_kf,
            None,
            iframe_root,
            &[],
            (400.0, 300.0),
        );
        assert_eq!(sub1, sub1_uncached);
        assert_eq!(sub1.get(&card).and_then(|s| s.opacity), Some(0.5));
        assert_eq!(
            sub1.get(&card).and_then(|s| s.width),
            Some(diting_css::Length::Px(120.0))
        );
    }

    #[test]
    fn style_share_and_iframe_patched_buckets_match_cold_cascade_across_special_nodes_and_pseudos()
    {
        let css = r#"
            .list { display: flex; flex-direction: column; color: rgb(10, 20, 30); --accent: rgb(1, 2, 3); }
            .item { padding: 4px; color: var(--accent); }
            .item.badged::before { content: "*"; width: 8px; display: inline-block; }
            .item a { text-decoration: none; }
            svg.icon { width: 16px; height: 16px; }
            path.fill { fill: currentColor; }
            .item[data-hi] { opacity: 0.75; }
        "#;
        let (rules, kf) = diting_css::parse_stylesheet_timed(
            css,
            (800.0, 600.0),
            diting_css::CssMediaType::Screen,
        );
        let html = r#"<html><body>
            <div class="list">
                <div class="item badged" id="i0"><a href="https://example.com">link</a><svg class="icon"><path class="fill"/></svg></div>
                <div class="item badged" id="i1"><a>nohref</a><svg class="icon"><path class="fill" clip-path="url(#c)"/></svg></div>
                <div class="item badged" id="i2" style="padding: 9px"><a href="https://example.com">link2</a><svg class="icon"><path class="fill"/></svg></div>
                <div class="item" id="i3" hidden><span dir="auto">שלום</span></div>
                <div class="item" id="i4"><a href="https://example.com">link4</a><svg class="icon"><path class="fill"/></svg></div>
                <div class="item" id="i5"><a href="https://example.com">link5</a><svg class="icon"><path class="fill"/></svg></div>
            </div>
            <div class="list">
                <div class="item badged" id="j0"><a href="https://example.com">link</a><svg class="icon"><path class="fill"/></svg></div>
                <div class="item badged" id="j1"><a href="https://example.com">link</a><svg class="icon"><path class="fill"/></svg></div>
            </div>
        </body></html>"#;
        let tree = diting_dom::tree_sink::parse_html(html);
        let root = tree
            .children(tree.document())
            .into_iter()
            .find(|&c| tree.with_node(c, |n| n.is_element()).unwrap_or(false))
            .unwrap();

        // Cold cascade with StyleShareCache + iframe patched buckets.
        let s0 = compute_styles_timed_within_cached(
            &tree,
            &rules,
            &kf,
            None,
            root,
            &[],
            (800.0, 600.0),
            Some(99),
        );
        assert_eq!(
            crate::last_cascade_layout_identity_within(&tree, root),
            Some(crate::compute_layout_identity(&s0))
        );
        let s0_ref =
            compute_styles_timed_within(&tree, &rules, &kf, None, root, &[], (800.0, 600.0));
        assert_eq!(
            s0, s0_ref,
            "cold shared cascade must match uncached cascade"
        );
        assert_eq!(
            crate::last_cascade_layout_identity_within(&tree, root),
            None,
            "uncached cascade must clear cached iframe layout identity"
        );

        // Warm no-op hit (pseudos hit cache AND cached layout hash!).
        let s0_warm = compute_styles_timed_within_cached(
            &tree,
            &rules,
            &kf,
            None,
            root,
            &[],
            (800.0, 600.0),
            Some(99),
        );
        assert_eq!(s0_warm, s0_ref);
        assert_eq!(
            crate::last_cascade_layout_identity_within(&tree, root),
            Some(crate::compute_layout_identity(&s0_warm))
        );

        // Remove `badged` from i0 so its `::before` disappears — cached layout hash must update!
        let i0 = tree.get_element_by_id("i0").unwrap();
        tree.set_attribute_noted(i0, "class", "item");
        let s1 = compute_styles_timed_within_cached(
            &tree,
            &rules,
            &kf,
            None,
            root,
            &[],
            (800.0, 600.0),
            Some(99),
        );
        assert_eq!(
            crate::last_cascade_layout_identity_within(&tree, root),
            Some(crate::compute_layout_identity(&s1)),
            "cached iframe layout identity must reflect removed ::before"
        );
        let s1_ref =
            compute_styles_timed_within(&tree, &rules, &kf, None, root, &[], (800.0, 600.0));
        assert_eq!(s1, s1_ref, "pseudo removal must match uncached cascade");
        assert!(s1.get(&i0).and_then(|s| s.pseudos.as_ref()).is_none());
    }
}
