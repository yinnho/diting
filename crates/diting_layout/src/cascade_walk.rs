//! Tree-walk and rule-bucket helpers for [`crate::cascade`].
//!
//! Split out of `cascade.rs::compute_styles_impl` so rule matching/bucketing,
//! node entry/exit, pseudo-element styling, and composed-tree recursion each
//! live in focused, readable units sharing a compact [`CascadeWalkCtx`].

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;

use diting_dom::tree::{DomTree, NodeId};

use crate::counters::{
    CounterState, apply_counter_modifiers, pop_out_of_scope, resolve_content_into,
};
use crate::style_memo;
pub(crate) use crate::style_tree_hash::{
    LastSiblingStyle, RuleBuckets, ShareKey, StyleShareCache, shareable_element_flags,
};
use crate::style_tree_hash::{
    build_shadowed_rule_mask, contains_inherit_ascii_ci, content_is_element_independent,
    effective_rule_selectors, inspect_style_node_flags, salt_css_key,
};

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

pub(crate) enum CascadeBucketStorage {
    Csr {
        node_rules: RuleBuckets,
        node_pseudo: [RuleBuckets; 2],
        pseudo_content_rule: Vec<bool>,
        has_pseudo: bool,
        matched_rule_sets_len: usize,
    },
    Cached(style_memo::CachedNodeBuckets),
    CachedIframe(NodeId, style_memo::CachedNodeBuckets),
}

impl CascadeBucketStorage {
    #[inline]
    pub(crate) fn get_normal(&self, slot: usize) -> &[(usize, u32)] {
        match self {
            Self::Csr { node_rules, .. } => node_rules.get(slot),
            Self::Cached(c) | Self::CachedIframe(_, c) => c.get_normal(slot),
        }
    }

    #[inline]
    pub(crate) fn get_pseudo(&self, kind: usize, slot: usize) -> &[(usize, u32)] {
        match self {
            Self::Csr { node_pseudo, .. } => node_pseudo[kind].get(slot),
            Self::Cached(c) | Self::CachedIframe(_, c) => c.get_pseudo(kind, slot),
        }
    }

    #[inline]
    pub(crate) fn pseudo_content_rule(&self) -> &[bool] {
        match self {
            Self::Csr {
                pseudo_content_rule,
                ..
            } => pseudo_content_rule,
            Self::Cached(c) | Self::CachedIframe(_, c) => &c.pseudo_content_rule,
        }
    }

    #[inline]
    pub(crate) fn has_pseudo(&self) -> bool {
        match self {
            Self::Csr { has_pseudo, .. } => *has_pseudo,
            Self::Cached(c) | Self::CachedIframe(_, c) => c.has_pseudo,
        }
    }

    #[inline]
    pub(crate) fn has_pseudo_kind(&self, kind: usize) -> bool {
        match self {
            Self::Csr { node_pseudo, .. } => !node_pseudo[kind].entries.is_empty(),
            Self::Cached(c) | Self::CachedIframe(_, c) => !c.node_pseudo[kind].is_empty(),
        }
    }

    #[inline]
    pub(crate) fn matched_rule_sets_len(&self) -> usize {
        match self {
            Self::Csr {
                matched_rule_sets_len,
                ..
            } => *matched_rule_sets_len,
            Self::Cached(c) | Self::CachedIframe(_, c) => c.matched_rule_sets_len,
        }
    }

    pub(crate) fn total_matched_entries(&self) -> usize {
        match self {
            Self::Csr { node_rules, .. } => node_rules.entries.len(),
            Self::Cached(c) | Self::CachedIframe(_, c) => c.total_matched_entries(),
        }
    }

    pub(crate) fn return_to_memo(self, tree: &DomTree) {
        match self {
            Self::Cached(c) => style_memo::put_cached_buckets(tree, c),
            Self::CachedIframe(root, c) => style_memo::put_cached_buckets_within(tree, root, c),
            Self::Csr { .. } => {}
        }
    }
}

pub(crate) struct BuiltCascadeBuckets {
    pub(crate) storage: CascadeBucketStorage,
    pub(crate) t_match: std::time::Duration,
}

/// Match all rules (document, shadow-scoped, or subtree-rooted) and build or
/// incrementally patch per-node rule buckets for the cascade walk.
pub(crate) fn build_cascade_buckets(
    tree: &DomTree,
    rules: &[diting_css::ParsedRule],
    within_root: Option<NodeId>,
    gated: Option<(usize, &HashMap<usize, Vec<usize>>)>,
    shadow_ranges: &[(usize, usize, Vec<NodeId>)],
    css_key: Option<u64>,
    t_styles: Option<std::time::Instant>,
) -> BuiltCascadeBuckets {
    let can_suppress_shadowed = gated.is_none() && shadow_ranges.is_empty();
    let shadowed_mask = if can_suppress_shadowed {
        build_shadowed_rule_mask(rules)
    } else {
        None
    };
    let rule_selectors: Vec<&str> = effective_rule_selectors(rules, shadowed_mask.as_deref());
    let has_shadowed = shadowed_mask.is_some();
    // Persistent O(dirty) patched buckets for main-document and iframe-subtree
    // incremental cascades: skips rebuilding CSR arrays on every flush.
    if gated.is_none()
        && shadow_ranges.is_empty()
        && let Some(key) = css_key
        && key != 0
    {
        let match_key = salt_css_key(key, has_shadowed);
        let mut cached = match within_root {
            None => style_memo::take_cached_buckets(tree),
            Some(root) => style_memo::take_cached_buckets_within(tree, root),
        }
        .filter(|b| b.css_key == match_key && b.rules_len == rules.len());
        let expected_rev = cached.as_ref().map(|b| b.match_rev);
        let mut apply = |op: u8, a1: &[usize], a2: &[usize], triples: &[(usize, usize, u32)]| {
            if let Some(b) = cached.as_mut() {
                b.apply_patch_op(op, a1, a2, triples, rules);
            }
        };
        let (sets, prev_rev, new_rev, mode) = match within_root {
            None => tree.rule_match_sets_incremental_patched(
                &rule_selectors,
                match_key,
                tree.has_connected_shadow_roots(),
                &mut apply,
            ),
            Some(root) => tree.rule_match_sets_within_incremental_patched(
                &rule_selectors,
                root,
                match_key,
                &mut apply,
            ),
        };
        let t_match = t_styles.map(|t| t.elapsed()).unwrap_or_default();
        let built = match (mode, cached, expected_rev) {
            (0, Some(b), Some(exp)) if exp == new_rev => b,
            (1, Some(mut b), Some(exp)) if exp == prev_rev => {
                b.finalize_patched(new_rev, sets.hits.len());
                b
            }
            _ => style_memo::CachedNodeBuckets::build_from_sets(match_key, rules, new_rev, &sets),
        };
        let storage = match within_root {
            None => CascadeBucketStorage::Cached(built),
            Some(root) => CascadeBucketStorage::CachedIframe(root, built),
        };
        return BuiltCascadeBuckets { storage, t_match };
    }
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
        let (ml, tm) = crate::style_tree_shadow::match_shadow_scoped_rows(
            tree,
            &rule_selectors,
            within_root,
            shadow_ranges,
            gated.is_some(),
            css_key,
            t_styles,
            &mut normal_rows,
            &mut pseudo_rows,
        );
        matched_rule_sets_len = ml;
        t_match = tm;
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
        storage: CascadeBucketStorage::Csr {
            node_rules,
            node_pseudo,
            pseudo_content_rule,
            has_pseudo,
            matched_rule_sets_len,
        },
        t_match,
    }
}

enum FrameChildren {
    Direct(Option<NodeId>),
    Slotted {
        pairs: Vec<(NodeId, NodeId)>,
        idx: usize,
    },
}

struct WalkFrame {
    nid: NodeId,
    cs: Arc<diting_css::ComputedStyle>,
    before_pseudo: Option<Arc<diting_css::ComputedStyle>>,
    before_shared: bool,
    my_version: Option<u64>,
    my_share_id: u64,
    my_inherit_face: Option<(u64, bool)>,
    cached_raw_layout_hash: Option<u64>,
    pseudo_cacheable: bool,
    in_shadow_tree: bool,
    node_flags: u8,
    attr_rev: u32,
    z: f32,
    root_fs: f32,
    child_root_fs: f32,
    depth: usize,
    children: FrameChildren,
    share_sig: Option<(u8, bool)>,
    from_alt_inherit: bool,
    reused_sibling: bool,
    last_sibling: Option<LastSiblingStyle>,
}

/// Immutable per-pass parameters shared across recursive cascade walk frames.
pub(crate) struct CascadeWalkCtx<'a> {
    pub(crate) tree: &'a DomTree,
    pub(crate) rules: &'a [diting_css::ParsedRule],
    pub(crate) buckets: &'a CascadeBucketStorage,
    pub(crate) has_pseudo: bool,
    pub(crate) has_shadows: bool,
    pub(crate) keyframes: &'a diting_css::KeyframesMap,
    pub(crate) css_time: Option<f64>,
    pub(crate) gated: Option<(usize, &'a HashMap<usize, Vec<usize>>)>,
    pub(crate) viewport: (f32, f32),
    pub(crate) styles_trace: bool,
    pub(crate) anim_custom: Option<&'a crate::cascade::AnimCustomOverrides>,
}

#[inline]
fn first_element_child(
    view: &diting_dom::DomReadView<'_>,
    mut cur: Option<NodeId>,
) -> Option<NodeId> {
    while let Some(cid) = cur {
        let cn = view.get(cid)?;
        if cn.is_element() {
            return Some(cid);
        }
        cur = cn.next_sibling;
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn cascade_enter<S: StyleSink>(
    ctx: &CascadeWalkCtx<'_>,
    view: &diting_dom::DomReadView<'_>,
    nid: NodeId,
    parent: Option<&diting_css::ComputedStyle>,
    root_fs: f32,
    counters: &mut CounterState,
    depth: usize,
    zoom_accum: f32,
    in_shadow_tree: bool,
    memo: &mut Option<style_memo::MemoRun>,
    parent_version: Option<u64>,
    parent_share_id: Option<u64>,
    parent_inherit_face: Option<(u64, bool)>,
    share_cache: &mut StyleShareCache,
) -> Option<WalkFrame> {
    let node = view.get(nid)?;
    let el = node.as_element()?;
    let tag_str = el.local.as_str();
    let is_html_ns = &*el.ns == "http://www.w3.org/1999/xhtml";
    let mut node_flags: u8 = if is_html_ns && tag_str == "slot" {
        4
    } else {
        0
    };
    let mut flags_scanned = false;
    let attr_rev = if S::NEEDS_META { view.attr_rev(nid) } else { 0 };
    let filtered_idx: Vec<(usize, u32)>;
    let matched_idx: &[(usize, u32)] = match ctx.gated {
        None => ctx.buckets.get_normal(nid.index()),
        Some((base, gates)) => {
            filtered_idx = ctx
                .buckets
                .get_normal(nid.index())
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
    let focus_visible = view.is_focus_visible(nid);
    let key = style_memo::ElemKey {
        nid,
        tag: tag_str,
        matched: matched_idx,
        parent_version,
        root_fs,
        focus_visible,
    };
    let t_c = ctx.styles_trace.then(std::time::Instant::now);
    let mut inline_cached: Option<Option<&str>> = None;
    let mut cs: Arc<diting_css::ComputedStyle>;
    let my_version: Option<u64>;
    let mut cached_raw_layout_hash: Option<u64>;
    let my_share_id: u64;
    let mut my_inherit_face: Option<(u64, bool)> = None;
    let mut anim_custom_changed = false;
    let mut share_sig: Option<(u8, bool)> = None;

    // Fused single-lookup memo hit fast path when `anim_custom` is absent and
    // the cached element carries no animation.
    if ctx.anim_custom.is_none()
        && let Some(m) = memo.as_mut()
        && let Some((remembered, ver, raw_hash)) =
            m.lookup_and_touch_fast(view, &key, ctx.has_pseudo)
    {
        cs = remembered;
        my_version = Some(ver);
        cached_raw_layout_hash = raw_hash;
        my_share_id = share_cache.alloc_unique_id();
        if let Some(t_c) = t_c {
            T_CASCADE.with(|c| c.set(c.get() + t_c.elapsed().as_nanos() as u64));
        }
    } else {
        let mut shared_id_candidate: Option<u64> = None;
        let mut shared_face_candidate: Option<(u64, bool)> = None;
        let fresh: Option<Arc<diting_css::ComputedStyle>>;
        if let Some(remembered) = memo.as_ref().and_then(|m| m.lookup_with_view(view, &key)) {
            cs = remembered;
            fresh = None;
        } else {
            let share_probe = if ctx.anim_custom.is_none() {
                shareable_element_flags(tag_str, is_html_ns, node.attrs()).and_then(
                    |(extra_flags, inline_style)| {
                        if S::NEEDS_META {
                            flags_scanned = true;
                            if let Some(s) = inline_style {
                                if contains_inherit_ascii_ci(s) {
                                    node_flags |= 2;
                                }
                                if s.len() >= 5
                                    && s.as_bytes()
                                        .windows(4)
                                        .any(|w| w.eq_ignore_ascii_case(b"url("))
                                {
                                    node_flags |= 8;
                                }
                            }
                        }
                        let parent_key = share_cache.select_parent_key(
                            ctx.rules,
                            matched_idx,
                            inline_style,
                            parent_share_id,
                            parent_inherit_face,
                        )?;
                        let flags = (is_html_ns as u8) | ((focus_visible as u8) << 1) | extra_flags;
                        if memo.is_none() && ctx.gated.is_none() {
                            share_sig = Some((flags, inline_style.is_some()));
                        }
                        let sk = ShareKey {
                            parent_share_id: parent_key,
                            root_fs_bits: root_fs.to_bits(),
                            flags,
                            tag: tag_str,
                            inline_style,
                            matched: matched_idx,
                        };
                        Some((sk, StyleShareCache::key_hash(sk)))
                    },
                )
            } else {
                None
            };
            let raw = if let Some((sk, hash)) = share_probe {
                if let Some((sid, face, hit_style)) = share_cache.lookup(hash, sk) {
                    shared_id_candidate = Some(sid);
                    shared_face_candidate = face;
                    inline_cached = Some(sk.inline_style);
                    Arc::clone(hit_style)
                } else {
                    let mut computed = diting_css::cascade_element_indexed(
                        tag_str,
                        ctx.tree,
                        nid,
                        ctx.rules,
                        matched_idx,
                        parent,
                        sk.inline_style,
                        root_fs,
                        ctx.viewport,
                    );
                    computed.zoom_accum = 1.0;
                    inline_cached = Some(sk.inline_style);
                    let has_var_inh = share_cache.compute_has_var_inherit(
                        ctx.rules,
                        matched_idx,
                        sk.inline_style,
                        parent_inherit_face.is_some_and(|(_, v)| v),
                    );
                    let (sid, face, shared) =
                        share_cache.insert(hash, sk, Arc::new(computed), has_var_inh);
                    shared_id_candidate = Some(sid);
                    shared_face_candidate = face;
                    shared
                }
            } else {
                let inline = node.get_attribute_ns("", "style");
                inline_cached = Some(inline);
                let mut computed = diting_css::cascade_element_indexed(
                    tag_str,
                    ctx.tree,
                    nid,
                    ctx.rules,
                    matched_idx,
                    parent,
                    inline,
                    root_fs,
                    ctx.viewport,
                );
                computed.zoom_accum = 1.0;
                Arc::new(computed)
            };
            match memo {
                Some(_) => {
                    cs = Arc::clone(&raw);
                    fresh = Some(raw);
                }
                None => {
                    cs = raw;
                    fresh = None;
                }
            }
        }
        if let Some(t_c) = t_c {
            T_CASCADE.with(|c| c.set(c.get() + t_c.elapsed().as_nanos() as u64));
        }
        let mut direct_kf_props: Vec<&str> = Vec::new();
        if let Some(entries) = ctx.anim_custom.and_then(|m| m.get(&nid))
            && !entries.is_empty()
        {
            let cs_mut = Arc::make_mut(&mut cs);
            for (k, v) in entries {
                match v {
                    Some(val) => {
                        cs_mut.custom.insert(k.clone(), val.clone());
                    }
                    None => {
                        cs_mut.custom.remove(k);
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
                Arc::make_mut(&mut cs),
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
            let cs_mut = Arc::make_mut(&mut cs);
            if let Some(with_var) = cs_mut.raw_custom_with_var.as_deref().cloned() {
                for (k, raw_v) in with_var {
                    if let Some(sub) = diting_css::substitute_vars(raw_v.trim(), &cs_mut.custom, 0)
                    {
                        let resolved =
                            match diting_css::props::compute_registered(&k, &sub, &anim_fonts) {
                                None => Some(sub),
                                Some(Some(c)) => Some(c),
                                Some(None) => None,
                            };
                        if let Some(rv) = resolved {
                            cs_mut.custom.insert(k, rv);
                        }
                    }
                }
            }
            let inline_ref = inline_cached.unwrap_or_else(|| node.get_attribute_ns("", "style"));
            diting_css::reapply_var_decls(
                cs_mut,
                ctx.rules,
                matched_idx,
                inline_ref,
                &anim_fonts,
                parent,
                &direct_kf_props,
            );
        }
        let (v, h) = match memo.as_mut() {
            Some(m) => {
                let (v, h) = m.record_with_view(view, &key, fresh, &cs);
                (Some(v), h)
            }
            None => (None, None),
        };
        my_version = v;
        cached_raw_layout_hash = h;
        my_share_id = match shared_id_candidate {
            Some(sid) if !anim_custom_changed && cs.animation.is_none() => sid,
            _ => share_cache.alloc_unique_id(),
        };
        my_inherit_face = if !anim_custom_changed && cs.animation.is_none() {
            shared_face_candidate
        } else {
            None
        };
    }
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
    let mut pseudo_cacheable = true;
    let (before_pseudo, before_shared) = eval_pseudo_slot(
        ctx,
        nid,
        &cs,
        root_fs,
        counters,
        (depth, 0),
        memo,
        (my_version, my_share_id),
        share_cache,
        (&mut cached_raw_layout_hash, &mut pseudo_cacheable),
    );
    let child_root_fs = if parent.is_none() {
        cs.font_size.unwrap_or(diting_css::DEFAULT_ROOT_FONT_SIZE)
    } else {
        root_fs
    };
    let t_ch = ctx.styles_trace.then(std::time::Instant::now);
    let mut child_in_shadow = in_shadow_tree;
    let children = if !ctx.has_shadows {
        FrameChildren::Direct(first_element_child(view, node.first_child))
    } else {
        let sr_opt = view.shadow_root(nid);
        child_in_shadow = sr_opt.is_some() || in_shadow_tree;
        if !child_in_shadow {
            FrameChildren::Direct(first_element_child(view, node.first_child))
        } else {
            match crate::style_tree_shadow::collect_shadow_frame_children(
                ctx.tree, view, nid, node, sr_opt,
            ) {
                Err(first) => FrameChildren::Direct(first),
                Ok(pairs) => FrameChildren::Slotted { pairs, idx: 0 },
            }
        }
    };
    if S::NEEDS_META && !flags_scanned {
        let (unc, inl_inh) = inspect_style_node_flags(node);
        node_flags |= u8::from(unc) | (u8::from(inl_inh) << 1);
    }
    if let Some(t_ch) = t_ch {
        T_CHILDREN.with(|c| c.set(c.get() + t_ch.elapsed().as_nanos() as u64));
    }
    let has_child_frames = match &children {
        FrameChildren::Direct(first) => first.is_some(),
        FrameChildren::Slotted { pairs, .. } => !pairs.is_empty(),
    };
    if my_inherit_face.is_none() && has_child_frames {
        let inline_ref = inline_cached.unwrap_or_else(|| node.get_attribute("style"));
        let has_var_inh = anim_custom_changed
            || cs.animation.is_some()
            || share_cache.compute_has_var_inherit(
                ctx.rules,
                matched_idx,
                inline_ref,
                parent_inherit_face.is_some_and(|(_, v)| v),
            );
        my_inherit_face = share_cache.register_inherit_face(&cs, has_var_inh);
    }
    let _ = anim_custom_changed;
    Some(WalkFrame {
        nid,
        cs,
        before_pseudo,
        before_shared,
        my_version,
        my_share_id,
        my_inherit_face,
        cached_raw_layout_hash,
        pseudo_cacheable,
        in_shadow_tree: child_in_shadow,
        node_flags,
        attr_rev,
        z,
        root_fs,
        child_root_fs,
        depth,
        children,
        share_sig,
        from_alt_inherit: false,
        reused_sibling: false,
        last_sibling: None,
    })
}

pub(crate) trait StyleSink {
    const NEEDS_META: bool = false;
    fn with_capacity(cap: usize) -> Self;
    fn len(&self) -> usize;
    fn get_style(&self, id: NodeId) -> Option<&diting_css::ComputedStyle>;
    fn insert_arc(&mut self, id: NodeId, style: Arc<diting_css::ComputedStyle>);
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn insert_arc_meta(
        &mut self,
        id: NodeId,
        style: Arc<diting_css::ComputedStyle>,
        _share_id: u64,
        _inherit_face: Option<(u64, bool)>,
        _child_root_fs: f32,
        _attr_rev: u32,
        _node_flags: u8,
    ) {
        self.insert_arc(id, style);
    }
    fn apply_transitions(
        &mut self,
        transitions: &[diting_css::CssTransition],
        css_time: Option<f64>,
    );
}

impl StyleSink for HashMap<NodeId, diting_css::ComputedStyle> {
    #[inline]
    fn with_capacity(cap: usize) -> Self {
        HashMap::with_capacity(cap)
    }

    #[inline]
    fn len(&self) -> usize {
        HashMap::len(self)
    }

    #[inline]
    fn get_style(&self, id: NodeId) -> Option<&diting_css::ComputedStyle> {
        self.get(&id)
    }

    #[inline]
    fn insert_arc(&mut self, id: NodeId, style: Arc<diting_css::ComputedStyle>) {
        let owned = Arc::try_unwrap(style).unwrap_or_else(|a| (*a).clone());
        self.insert(id, owned);
    }

    fn apply_transitions(
        &mut self,
        transitions: &[diting_css::CssTransition],
        css_time: Option<f64>,
    ) {
        if !transitions.is_empty() {
            diting_css::sample_css_transitions(transitions, css_time, self);
        }
    }
}

impl StyleSink for rustc_hash::FxHashMap<NodeId, Arc<diting_css::ComputedStyle>> {
    #[inline]
    fn with_capacity(cap: usize) -> Self {
        rustc_hash::FxHashMap::with_capacity_and_hasher(cap, Default::default())
    }

    #[inline]
    fn len(&self) -> usize {
        rustc_hash::FxHashMap::len(self)
    }

    #[inline]
    fn get_style(&self, id: NodeId) -> Option<&diting_css::ComputedStyle> {
        self.get(&id).map(Arc::as_ref)
    }

    #[inline]
    fn insert_arc(&mut self, id: NodeId, style: Arc<diting_css::ComputedStyle>) {
        self.insert(id, style);
    }

    fn apply_transitions(
        &mut self,
        transitions: &[diting_css::CssTransition],
        css_time: Option<f64>,
    ) {
        if transitions.is_empty() || css_time.is_none() {
            return;
        }
        let mut tmp: HashMap<NodeId, diting_css::ComputedStyle> =
            HashMap::with_capacity(transitions.len());
        for tr in transitions {
            let nid = NodeId(tr.nid as u32);
            if !tmp.contains_key(&nid)
                && let Some(cs) = self.get(&nid)
            {
                tmp.insert(nid, (**cs).clone());
            }
        }
        diting_css::sample_css_transitions(transitions, css_time, &mut tmp);
        for (k, v) in tmp {
            if self.get(&k).is_none_or(|old| old.as_ref() != &v) {
                self.insert(k, Arc::new(v));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn eval_pseudo_slot(
    ctx: &CascadeWalkCtx<'_>,
    nid: NodeId,
    host: &diting_css::ComputedStyle,
    root_fs: f32,
    counters: &mut CounterState,
    (depth, kind): (usize, usize),
    memo: &mut Option<style_memo::MemoRun>,
    (host_version, host_share_id): (Option<u64>, u64),
    share_cache: &mut StyleShareCache,
    (cached_raw_layout_hash, pseudo_cacheable): (&mut Option<u64>, &mut bool),
) -> (Option<Arc<diting_css::ComputedStyle>>, bool) {
    if !ctx.has_pseudo || (memo.is_none() && !ctx.buckets.has_pseudo_kind(kind)) {
        return (None, true);
    }
    let bucket = ctx.buckets.get_pseudo(kind, nid.index());
    if memo.is_none() && bucket.is_empty() {
        return (None, true);
    }
    let t_p = ctx.styles_trace.then(std::time::Instant::now);
    let (res, hash_valid, cacheable, shared) = pseudo_styles(
        ctx,
        bucket,
        nid,
        host,
        root_fs,
        counters,
        depth,
        kind,
        memo,
        host_version.unwrap_or(style_memo::ROOT_PARENT),
        host_share_id,
        share_cache,
    );
    if !hash_valid {
        *cached_raw_layout_hash = None;
    }
    *pseudo_cacheable &= cacheable;
    if let Some(t_p) = t_p {
        T_PSEUDO.with(|c| c.set(c.get() + t_p.elapsed().as_nanos() as u64));
    }
    (res, shared)
}

#[allow(clippy::too_many_arguments)]
fn cascade_leave<S: StyleSink>(
    ctx: &CascadeWalkCtx<'_>,
    mut frame: WalkFrame,
    out: &mut S,
    counters: &mut CounterState,
    memo: &mut Option<style_memo::MemoRun>,
    share_cache: &mut StyleShareCache,
) -> Option<LastSiblingStyle> {
    if frame.reused_sibling {
        pop_out_of_scope(counters, frame.depth);
        if S::NEEDS_META {
            out.insert_arc_meta(
                frame.nid,
                frame.cs,
                frame.my_share_id,
                frame.my_inherit_face,
                frame.child_root_fs,
                frame.attr_rev,
                frame.node_flags,
            );
        } else {
            out.insert_arc(frame.nid, frame.cs);
        }
        return None;
    }
    let (after_pseudo, after_shared) = eval_pseudo_slot(
        ctx,
        frame.nid,
        &frame.cs,
        frame.root_fs,
        counters,
        (frame.depth, 1),
        memo,
        (frame.my_version, frame.my_share_id),
        share_cache,
        (
            &mut frame.cached_raw_layout_hash,
            &mut frame.pseudo_cacheable,
        ),
    );
    pop_out_of_scope(counters, frame.depth);
    let zoomed = (frame.z - 1.0).abs() > f32::EPSILON;
    if frame.before_pseudo.is_some() || after_pseudo.is_some() {
        if !zoomed
            && frame.cs.zoom_accum == 1.0
            && StyleShareCache::is_canonical_id(frame.my_share_id)
            && frame.before_shared
            && after_shared
        {
            frame.cs = share_cache.get_or_insert_with_pseudos(
                frame.my_share_id,
                &frame.cs,
                frame.before_pseudo.as_ref(),
                after_pseudo.as_ref(),
            );
        } else {
            Arc::make_mut(&mut frame.cs).pseudos = Some(Box::new(diting_css::PseudoPair {
                before: frame
                    .before_pseudo
                    .map(|a| Arc::try_unwrap(a).unwrap_or_else(|s| (*s).clone())),
                after: after_pseudo.map(|a| Arc::try_unwrap(a).unwrap_or_else(|s| (*s).clone())),
                overflow_extent: None,
            }));
        }
    }
    if zoomed {
        let cs_mut = Arc::make_mut(&mut frame.cs);
        diting_css::scale_computed_px(cs_mut, frame.z);
        if let Some(pp) = cs_mut.pseudos.as_mut() {
            if let Some(before) = pp.before.as_mut() {
                diting_css::scale_computed_px(before, frame.z);
            }
            if let Some(after) = pp.after.as_mut() {
                diting_css::scale_computed_px(after, frame.z);
            }
        }
        cs_mut.zoom_accum = frame.z;
    } else if frame.cs.zoom_accum != 1.0 {
        Arc::make_mut(&mut frame.cs).zoom_accum = 1.0;
    }
    if let Some(m) = memo.as_mut() {
        let can_cache_hash = !zoomed
            && frame.pseudo_cacheable
            && frame.cs.animation.is_none()
            && ctx.anim_custom.is_none();
        m.record_final_layout_hash(
            frame.nid,
            &frame.cs,
            frame.cached_raw_layout_hash,
            can_cache_hash,
        );
    }
    let sib_entry = LastSiblingStyle::from_leave(
        memo.is_none()
            && ctx.anim_custom.is_none()
            && ctx.gated.is_none()
            && !frame.from_alt_inherit,
        zoomed,
        frame.pseudo_cacheable,
        frame.before_shared,
        after_shared,
        frame.node_flags,
        &frame.cs,
        frame.share_sig,
        frame.nid,
        frame.my_share_id,
        frame.my_inherit_face,
    );
    if S::NEEDS_META {
        out.insert_arc_meta(
            frame.nid,
            frame.cs,
            frame.my_share_id,
            if zoomed { None } else { frame.my_inherit_face },
            frame.child_root_fs,
            frame.attr_rev,
            frame.node_flags,
        );
    } else {
        out.insert_arc(frame.nid, frame.cs);
    }
    sib_entry
}

enum SiblingReuse {
    Miss,
    EmittedLeaf,
    PushContainer(WalkFrame),
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn try_reuse_sibling<S: StyleSink>(
    ctx: &CascadeWalkCtx<'_>,
    view: &diting_dom::DomReadView<'_>,
    prev: &LastSiblingStyle,
    child_id: NodeId,
    child_shadow: bool,
    child_root_fs: f32,
    child_z: f32,
    child_depth: usize,
    out: &mut S,
) -> SiblingReuse {
    if (child_z - 1.0).abs() > f32::EPSILON {
        return SiblingReuse::Miss;
    }
    let Some(cnode) = view.get(child_id) else {
        return SiblingReuse::Miss;
    };
    let (ci, pi) = (child_id.index(), prev.prev_nid.index());
    let ok = prev.matches_sibling(
        view,
        child_id,
        cnode,
        ctx.buckets.get_normal(ci),
        ctx.buckets.get_normal(pi),
        || {
            !ctx.has_pseudo
                || (ctx.buckets.get_pseudo(0, ci) == ctx.buckets.get_pseudo(0, pi)
                    && ctx.buckets.get_pseudo(1, ci) == ctx.buckets.get_pseudo(1, pi))
        },
    );
    if !ok || (ctx.has_shadows && (child_shadow || view.shadow_root(child_id).is_some())) {
        return SiblingReuse::Miss;
    }
    let first_kid = first_element_child(view, cnode.first_child);
    if first_kid.is_none() {
        if S::NEEDS_META {
            out.insert_arc_meta(
                child_id,
                Arc::clone(&prev.final_cs),
                prev.my_share_id,
                prev.my_inherit_face,
                child_root_fs,
                view.attr_rev(child_id),
                prev.node_flags,
            );
        } else {
            out.insert_arc(child_id, Arc::clone(&prev.final_cs));
        }
        return SiblingReuse::EmittedLeaf;
    }
    if prev.my_inherit_face.is_none() {
        return SiblingReuse::Miss;
    }
    SiblingReuse::PushContainer(WalkFrame {
        nid: child_id,
        cs: Arc::clone(&prev.final_cs),
        before_pseudo: None,
        before_shared: true,
        my_version: None,
        my_share_id: prev.my_share_id,
        my_inherit_face: prev.my_inherit_face,
        cached_raw_layout_hash: None,
        pseudo_cacheable: true,
        in_shadow_tree: false,
        node_flags: prev.node_flags,
        attr_rev: if S::NEEDS_META {
            view.attr_rev(child_id)
        } else {
            0
        },
        z: 1.0,
        root_fs: child_root_fs,
        child_root_fs,
        depth: child_depth,
        children: FrameChildren::Direct(first_kid),
        share_sig: None,
        from_alt_inherit: false,
        reused_sibling: true,
        last_sibling: None,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn visit<S: StyleSink>(
    ctx: &CascadeWalkCtx<'_>,
    nid: NodeId,
    parent: Option<&diting_css::ComputedStyle>,
    root_fs: f32,
    out: &mut S,
    counters: &mut CounterState,
    depth: usize,
    zoom_accum: f32,
    memo: &mut Option<style_memo::MemoRun>,
    parent_version: Option<u64>,
) {
    let mut sc = StyleShareCache::new();
    visit_with_share_cache(
        ctx,
        nid,
        parent,
        root_fs,
        out,
        counters,
        depth,
        zoom_accum,
        memo,
        parent_version,
        &mut sc,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn visit_with_share_cache<S: StyleSink>(
    ctx: &CascadeWalkCtx<'_>,
    nid: NodeId,
    parent: Option<&diting_css::ComputedStyle>,
    root_fs: f32,
    out: &mut S,
    counters: &mut CounterState,
    depth: usize,
    zoom_accum: f32,
    memo: &mut Option<style_memo::MemoRun>,
    parent_version: Option<u64>,
    share_cache: &mut StyleShareCache,
) {
    const MAX_CASCADE_DEPTH: usize = 512;
    if depth > MAX_CASCADE_DEPTH {
        return;
    }
    let view = ctx.tree.read_view();
    let root_share_id = if parent.is_none() { Some(0) } else { None };
    let Some(root_frame) = cascade_enter::<S>(
        ctx,
        &view,
        nid,
        parent,
        root_fs,
        counters,
        depth,
        zoom_accum,
        false,
        memo,
        parent_version,
        root_share_id,
        None,
        share_cache,
    ) else {
        return;
    };
    let root_has_children = match &root_frame.children {
        FrameChildren::Direct(first) => first.is_some(),
        FrameChildren::Slotted { pairs, .. } => !pairs.is_empty(),
    };
    if !root_has_children {
        cascade_leave(ctx, root_frame, out, counters, memo, share_cache);
        return;
    }
    let mut stack: Vec<WalkFrame> = Vec::with_capacity(32);
    stack.push(root_frame);
    while !stack.is_empty() {
        let next_step: Option<(NodeId, Option<NodeId>)> = {
            let top = stack.last_mut().expect("non-empty stack");
            match &mut top.children {
                FrameChildren::Direct(cur) => {
                    let mut chosen = None;
                    while let Some(cid) = *cur {
                        let Some(cn) = view.get(cid) else {
                            *cur = None;
                            break;
                        };
                        *cur = cn.next_sibling;
                        if cn.is_element() {
                            chosen = Some((cid, None));
                            break;
                        }
                    }
                    chosen
                }
                FrameChildren::Slotted { pairs, idx } => {
                    let mut chosen = None;
                    while *idx < pairs.len() {
                        let (cid, inherit_from) = pairs[*idx];
                        *idx += 1;
                        if view.get(cid).is_some_and(|n| n.is_element()) {
                            let alt = (inherit_from != top.nid).then_some(inherit_from);
                            chosen = Some((cid, alt));
                            break;
                        }
                    }
                    chosen
                }
            }
        };
        if let Some((child_id, alt_inherit)) = next_step {
            let (child_depth, child_root_fs, child_z, child_shadow, p_ver, p_share, p_face) = {
                let top = stack.last().expect("non-empty");
                let (p_ver, p_share, p_face) = match alt_inherit {
                    None => (top.my_version, Some(top.my_share_id), top.my_inherit_face),
                    Some(_) => (None, None, None),
                };
                (
                    top.depth + 1,
                    top.child_root_fs,
                    top.z,
                    top.in_shadow_tree,
                    p_ver,
                    p_share,
                    p_face,
                )
            };
            if child_depth > MAX_CASCADE_DEPTH {
                continue;
            }
            if memo.is_none()
                && ctx.anim_custom.is_none()
                && ctx.gated.is_none()
                && alt_inherit.is_none()
                && let Some(prev) = stack.last().and_then(|t| t.last_sibling.as_ref())
            {
                match try_reuse_sibling(
                    ctx,
                    &view,
                    prev,
                    child_id,
                    child_shadow,
                    child_root_fs,
                    child_z,
                    child_depth,
                    out,
                ) {
                    SiblingReuse::EmittedLeaf => continue,
                    SiblingReuse::PushContainer(frame) => {
                        stack.push(frame);
                        continue;
                    }
                    SiblingReuse::Miss => {}
                }
            }
            let next_frame = {
                let top = stack.last().expect("non-empty");
                let p_style = match alt_inherit {
                    None => Some(top.cs.as_ref()),
                    Some(inherit_from) => Some(out.get_style(inherit_from).unwrap_or(&top.cs)),
                };
                cascade_enter::<S>(
                    ctx,
                    &view,
                    child_id,
                    p_style,
                    child_root_fs,
                    counters,
                    child_depth,
                    child_z,
                    child_shadow,
                    memo,
                    p_ver,
                    p_share,
                    p_face,
                    share_cache,
                )
            };
            if let Some(mut frame) = next_frame {
                frame.from_alt_inherit = alt_inherit.is_some();
                let has_children = match &frame.children {
                    FrameChildren::Direct(first) => first.is_some(),
                    FrameChildren::Slotted { pairs, .. } => !pairs.is_empty(),
                };
                if has_children {
                    stack.push(frame);
                } else if let Some(sib) =
                    cascade_leave(ctx, frame, out, counters, memo, share_cache)
                    && let Some(parent_frame) = stack.last_mut()
                {
                    parent_frame.last_sibling = Some(sib);
                }
            }
        } else {
            let done = stack.pop().expect("non-empty");
            if let Some(sib) = cascade_leave(ctx, done, out, counters, memo, share_cache)
                && let Some(parent_frame) = stack.last_mut()
            {
                parent_frame.last_sibling = Some(sib);
            }
        }
    }
}

/// Returns `(pseudo_style, existing_layout_hash_still_valid, pseudo_cacheable,
/// backed_by_share_cache)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn pseudo_styles(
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
    host_share_id: u64,
    share_cache: &mut StyleShareCache,
) -> (Option<Arc<diting_css::ComputedStyle>>, bool, bool, bool) {
    if bucket.is_empty() {
        let valid = memo.as_mut().is_none_or(|m| m.confirm_no_pseudo(nid, kind));
        return (None, valid, true, true);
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
                let valid = memo.as_mut().is_none_or(|m| m.confirm_no_pseudo(nid, kind));
                return (None, valid, true, true);
            }
            &filtered_idx
        }
    };
    let pseudo_content_rule = ctx.buckets.pseudo_content_rule();
    if !matched_idx
        .iter()
        .any(|&(ri, _)| pseudo_content_rule.get(ri).copied().unwrap_or(false))
    {
        let valid = memo.as_mut().is_none_or(|m| m.confirm_no_pseudo(nid, kind));
        return (None, valid, true, true);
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
            style_memo::PseudoLookup::Style(style) => (Some(style), true, true, false),
            style_memo::PseudoLookup::NoContent => (None, true, true, true),
        };
    }
    if let Some(m) = memo.as_mut() {
        m.pseudo_misses += 1;
    }
    if ctx.styles_trace {
        P_MISSES.with(|c| c.set(c.get() + 1));
    }
    let can_share_pseudo = ctx.gated.is_none()
        && ctx.anim_custom.is_none()
        && StyleShareCache::is_canonical_id(host_share_id);
    if can_share_pseudo
        && let Some(hit) =
            share_cache.lookup_pseudo(host_share_id, kind, root_fs.to_bits(), matched_idx)
    {
        if let Some(m) = memo.as_mut() {
            m.record_pseudo(nid, kind, matched_idx, host_version, hit.as_ref(), true);
        }
        return (hit, false, true, true);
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
    let elem_independent = can_share_pseudo
        && cacheable
        && p.content
            .as_ref()
            .is_none_or(content_is_element_independent);
    let Some(cv) = p.content.as_ref() else {
        if let Some(m) = memo.as_mut() {
            m.record_pseudo(nid, kind, matched_idx, host_version, None, cacheable);
        }
        if elem_independent {
            share_cache.insert_pseudo(host_share_id, kind, root_fs.to_bits(), matched_idx, None);
        }
        return (None, false, cacheable, true);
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
    p.zoom_accum = 1.0;
    let p_arc = Arc::new(p);
    if let Some(m) = memo.as_mut() {
        m.record_pseudo(
            nid,
            kind,
            matched_idx,
            host_version,
            Some(&p_arc),
            cacheable,
        );
    }
    let backed = if elem_independent {
        share_cache.insert_pseudo(
            host_share_id,
            kind,
            root_fs.to_bits(),
            matched_idx,
            Some(Arc::clone(&p_arc)),
        )
    } else {
        false
    };
    (Some(p_arc), false, cacheable, backed)
}
