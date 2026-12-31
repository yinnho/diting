//! Independent inherited custom-property propagation (Blink CL 9025431) for
//! [`crate::style_tree::StyleTree`].
//!
//! When an ancestor's incremental style update changes ONLY CSS custom
//! properties (`--*`) while leaving every other inherited field, `root_fs`,
//! and `zoom_accum` unchanged, clean descendants whose matched rules and inline
//! `style` have zero Bloom-mask overlap with `changed_var_mask` (and declare no
//! local `--*` / `all` / `revert` / pseudos / animations) inherit the updated
//! `CustomProps` chain directly via `(old_cs_ptr, new_custom_ptr)` memoization
//! without re-cascading or dirtying layout/paint.

use std::sync::Arc;

use diting_css::{ComputedStyle, ParsedRule};
use diting_dom::tree::{DomTree, NodeId};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::cascade_walk::StyleShareCache;
use crate::style_memo::CachedNodeBuckets;
use crate::style_tree::{SharedStyleMap, StyleNodeMeta, StyleTree};
use crate::style_tree_full::CompactRuleMap;
use crate::style_tree_hash::{
    inherited_fields_eq, inherited_non_custom_fields_eq, style_inherited_hash,
};

pub(crate) fn new_style_tree(within_root: Option<NodeId>) -> StyleTree {
    StyleTree {
        within_root,
        styles: FxHashMap::default(),
        meta: FxHashMap::default(),
        slot_to_node: FxHashMap::default(),
        buckets: None,
        rules_len: 0,
        css_key: None,
        effective_css_key: 0,
        compact_map: CompactRuleMap::default(),
        rule_hashes: Vec::new(),
        layer_ranks: Vec::new(),
        registry: diting_css::props::registry_snapshot(),
        viewport_bits: (0, 0),
        sheet_has_explicit_inherit: false,
        sheet_has_custom_inherit: false,
        sheet_has_relative_url: false,
        tree_has_inline_url: false,
        share_cache: None,
        share_cache_env: None,
        canon_hashes: Vec::new(),
        fixed_cb_cache: FxHashMap::default(),
        tree_has_counters_or_quotes: false,
        tree_has_slots: false,
        has_inline_inherit: false,
        last_dom_tree_id: 0,
        last_mutate_gen: u64::MAX,
        last_layout_epoch: u64::MAX,
        last_structure_epoch: u64::MAX,
        last_within_epoch: u64::MAX,
        last_within_structure_epoch: u64::MAX,
        last_quirks: false,
        last_has_shadows: false,
        last_has_animation: false,
        animated_nodes: FxHashSet::default(),
        last_had_anim_custom: false,
        last_had_transitions: false,
        last_css_time: None,
        run_gen: 0,
        always_check_nodes: Vec::new(),
        pseudo_nodes: FxHashSet::default(),
        dirty_layout_nodes: Vec::new(),
        dirty_paint_nodes: Vec::new(),
        pure_live_check_nodes: Vec::new(),
        removed_nodes: Vec::new(),
        structural_change: false,
        style_revision: 0,
        layout_revision: 0,
        full_rebuild_last_sync: false,
        last_incremental_visited: 0,
    }
}

pub(crate) fn clear_style_tree(st: &mut StyleTree) {
    const MAP_CAP: usize = 8192;
    st.styles.clear();
    if st.styles.capacity() > MAP_CAP {
        st.styles.shrink_to(1024);
    }
    st.meta.clear();
    if st.meta.capacity() > MAP_CAP {
        st.meta.shrink_to(1024);
    }
    st.slot_to_node.clear();
    if st.slot_to_node.capacity() > MAP_CAP {
        st.slot_to_node.shrink_to(1024);
    }
    st.buckets = None;
    st.rules_len = 0;
    st.css_key = None;
    st.effective_css_key = 0;
    st.compact_map = CompactRuleMap::default();
    st.sheet_has_relative_url = false;
    st.tree_has_inline_url = false;
    st.return_share_cache_to_lru();
    st.share_cache = None;
    st.share_cache_env = None;
    st.canon_hashes.clear();
    st.fixed_cb_cache.clear();
    st.rule_hashes.clear();
    st.layer_ranks.clear();
    st.last_dom_tree_id = 0;
    st.last_mutate_gen = u64::MAX;
    st.last_layout_epoch = u64::MAX;
    st.last_structure_epoch = u64::MAX;
    st.last_within_epoch = u64::MAX;
    st.last_within_structure_epoch = u64::MAX;
    st.tree_has_counters_or_quotes = false;
    st.tree_has_slots = false;
    st.last_has_animation = false;
    st.animated_nodes.clear();
    st.last_had_anim_custom = false;
    st.last_had_transitions = false;
    st.has_inline_inherit = false;
    st.always_check_nodes.clear();
    st.pseudo_nodes.clear();
    st.dirty_layout_nodes.clear();
    st.dirty_paint_nodes.clear();
    st.pure_live_check_nodes.clear();
    st.removed_nodes.clear();
    st.structural_change = false;
    st.full_rebuild_last_sync = false;
    st.last_incremental_visited = 0;
}

/// Mark any live node whose matched rule list was touched by the incremental
/// selector patch, returning true iff at least one already-styled node in
/// scope was touched.
pub(crate) fn mark_patch_touched_slots(
    tree: &DomTree,
    patch_touched_slots: &mut Vec<usize>,
    removed_nodes: &[NodeId],
    slot_to_node: &FxHashMap<u32, NodeId>,
    styles: &SharedStyleMap,
) -> bool {
    if patch_touched_slots.is_empty() {
        return false;
    }
    let mut patch_touched_in_scope = false;
    patch_touched_slots.sort_unstable();
    patch_touched_slots.dedup();
    let removed_slots: FxHashSet<usize> = if removed_nodes.is_empty() {
        FxHashSet::default()
    } else {
        removed_nodes.iter().map(|n| n.index()).collect()
    };
    let mut to_mark: Vec<NodeId> = Vec::with_capacity(patch_touched_slots.len());
    let mut fallback_slots: Vec<usize> = Vec::new();
    {
        let view = tree.read_view();
        let slot_count = view.node_slot_count();
        for &slot in patch_touched_slots.iter() {
            if let Some(&known_nid) = slot_to_node.get(&(slot as u32))
                && view.get(known_nid).is_some()
            {
                if styles.contains_key(&known_nid) {
                    patch_touched_in_scope = true;
                }
                to_mark.push(known_nid);
            } else if slot < slot_count && !removed_slots.contains(&slot) {
                fallback_slots.push(slot);
            }
        }
    }
    for nid in to_mark {
        tree.mark_style_dirty(nid, false);
    }
    for slot in fallback_slots {
        if let Some(nid) = tree.live_node_id_at_slot(slot) {
            if styles.contains_key(&nid) {
                patch_touched_in_scope = true;
            }
            tree.mark_style_dirty(nid, false);
        }
    }
    patch_touched_in_scope
}

/// Per-walk memo deduplicating `(old_cs_ptr, new_custom_ptr) -> (new_cs, new_inherited_hash)`
/// so hundreds of sibling/cousin elements sharing one `Arc<ComputedStyle>` clone
/// and re-hash the style only once during an independent custom-property update.
pub(crate) type CustomSwapMemo = FxHashMap<(usize, usize), (Arc<ComputedStyle>, u64)>;

/// Outcome of comparing an element's previous and newly cascaded `ComputedStyle`
/// for child-propagation purposes.
#[derive(Clone, Copy)]
pub(crate) struct InheritDiff {
    pub(crate) inherited_changed: bool,
    pub(crate) non_inh_changed: bool,
    /// Non-zero 64-bit Bloom mask iff `inherited_changed` is purely due to
    /// inherited CSS custom-property differences (`--*`) with identical
    /// non-custom inherited fields, `child_root_fs`, and `zoom_accum`.
    pub(crate) custom_only_mask: u64,
    /// True when the parent may also have changed a non-inherited field while
    /// the document has explicit non-inherited `inherit` declarations.
    pub(crate) parent_non_inh_dirty: bool,
}

/// Classify the difference between `old_cs` and `new_cs` for propagating style
/// changes to children.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn classify_inherit_diff(
    old_cs: &ComputedStyle,
    new_cs: &ComputedStyle,
    old_meta: &StyleNodeMeta,
    new_inherited_hash: u64,
    child_root_fs: f32,
    z: f32,
    any_diff: bool,
    has_any_explicit_inherit: bool,
) -> InheritDiff {
    let root_or_zoom_changed = old_meta.child_root_fs_bits != child_root_fs.to_bits()
        || old_meta.zoom_accum_bits != z.to_bits();
    let inh = old_meta.inherited_hash != new_inherited_hash
        || root_or_zoom_changed
        || (any_diff && !inherited_fields_eq(old_cs, new_cs));
    if !inh {
        let non_inh = any_diff && has_any_explicit_inherit;
        return InheritDiff {
            inherited_changed: false,
            non_inh_changed: non_inh,
            custom_only_mask: 0,
            parent_non_inh_dirty: non_inh,
        };
    }
    let custom_only_mask =
        if !root_or_zoom_changed && inherited_non_custom_fields_eq(old_cs, new_cs) {
            old_cs.custom.diff_key_mask(&new_cs.custom)
        } else {
            0
        };
    InheritDiff {
        inherited_changed: true,
        non_inh_changed: false,
        custom_only_mask,
        parent_non_inh_dirty: custom_only_mask != 0 && has_any_explicit_inherit,
    }
}

/// True iff `matched_idx` and `inline_opt` cannot read any custom property bit
/// in `changed_var_mask` and cannot declare any local `--*`, `all`, or `revert`
/// that would alter `ComputedStyle::custom`.
#[inline]
pub(crate) fn element_independent_of_vars(
    rules: &[ParsedRule],
    matched_idx: &[(usize, u32)],
    inline_opt: Option<&str>,
    changed_var_mask: u64,
) -> bool {
    for &(ri, _) in matched_idx {
        let r = &rules[ri];
        if r.has_custom_prop_decl() || (r.var_ref_mask() & changed_var_mask) != 0 {
            return false;
        }
    }
    if let Some(inline) = inline_opt
        && (diting_css::inline_var_ref_mask(inline) & changed_var_mask) != 0
    {
        return false;
    }
    true
}

/// Bundled parameters for [`try_independent_custom_prop_update`].
pub(crate) struct CustomSwapReq<'a> {
    pub(crate) nid: NodeId,
    pub(crate) rules: &'a [ParsedRule],
    pub(crate) buckets: &'a CachedNodeBuckets,
    pub(crate) old_cs: &'a Arc<ComputedStyle>,
    pub(crate) old_meta: &'a StyleNodeMeta,
    pub(crate) parent_cs: &'a Arc<ComputedStyle>,
    pub(crate) inline_opt: Option<&'a str>,
    pub(crate) live_attr_rev: u32,
    pub(crate) root_fs: f32,
    pub(crate) zoom_accum: f32,
    pub(crate) changed_var_mask: u64,
    pub(crate) parent_non_inh_dirty: bool,
    pub(crate) parent_has_var_inh: bool,
    pub(crate) is_html_slot: bool,
    pub(crate) run_gen: u32,
}

/// Attempt the Blink CL 9025431 fast path on a clean descendant whose parent
/// changed only custom properties (`changed_var_mask != 0`).
///
/// Returns `Some((new_cs, new_meta))` when the element can inherit
/// `parent_cs.custom` directly without re-cascading or dirtying layout/paint.
pub(crate) fn try_independent_custom_prop_update(
    req: CustomSwapReq<'_>,
    share_cache: &mut StyleShareCache,
    swap_memo: &mut CustomSwapMemo,
) -> Option<(Arc<ComputedStyle>, StyleNodeMeta)> {
    let CustomSwapReq {
        nid,
        rules,
        buckets,
        old_cs,
        old_meta,
        parent_cs,
        inline_opt,
        live_attr_rev,
        root_fs,
        zoom_accum,
        changed_var_mask,
        parent_non_inh_dirty,
        parent_has_var_inh,
        is_html_slot,
        run_gen,
    } = req;
    if changed_var_mask == 0
        || is_html_slot
        || old_meta.is_uncacheable
        || old_meta.has_pseudo
        || old_meta.attr_rev != live_attr_rev
        || old_cs.animation.is_some()
        || zoom_accum != 1.0
        || old_meta.zoom_accum_bits != 1.0f32.to_bits()
        || old_cs.zoom_accum != 1.0
        || old_meta.child_root_fs_bits != root_fs.to_bits()
        || diting_css::props::has_non_inherited_registered()
    {
        return None;
    }
    let slot = nid.index();
    if buckets.has_pseudo
        && (!buckets.get_pseudo(0, slot).is_empty() || !buckets.get_pseudo(1, slot).is_empty())
    {
        return None;
    }
    let matched_idx = buckets.get_normal(slot);
    if parent_non_inh_dirty
        && (old_meta.has_inline_inherit
            || !share_cache.can_use_inherit_face(
                rules,
                matched_idx,
                inline_opt,
                parent_has_var_inh,
            ))
    {
        return None;
    }
    if !element_independent_of_vars(rules, matched_idx, inline_opt, changed_var_mask) {
        return None;
    }

    let (new_cs, new_inh) = if old_cs.custom.ptr_eq(&parent_cs.custom) {
        (Arc::clone(old_cs), old_meta.inherited_hash)
    } else {
        let key = (
            Arc::as_ptr(old_cs) as usize,
            parent_cs.custom.scope_ptr_id(),
        );
        if let Some((cached_cs, cached_inh)) = swap_memo.get(&key) {
            (Arc::clone(cached_cs), *cached_inh)
        } else {
            let mut cloned = (**old_cs).clone();
            cloned.custom = parent_cs.custom.clone();
            let ih = style_inherited_hash(&cloned);
            let arc = Arc::new(cloned);
            swap_memo.insert(key, (Arc::clone(&arc), ih));
            (arc, ih)
        }
    };

    let mut new_meta = old_meta.clone();
    new_meta.inherited_hash = new_inh;
    new_meta.last_seen = run_gen;
    new_meta.share_id = 0;
    new_meta.inherit_face_id = 0;
    new_meta.inherit_face_var = false;
    Some((new_cs, new_meta))
}

/// Apply staged incremental walk deltas (removed nodes, dirty layout/paint
/// lists, and updated `ComputedStyle` + metadata entries) into `StyleTree`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn commit_staged_updates(
    styles: &mut SharedStyleMap,
    meta_map: &mut FxHashMap<NodeId, StyleNodeMeta>,
    slot_to_node: &mut FxHashMap<u32, NodeId>,
    pseudo_nodes: &mut FxHashSet<NodeId>,
    animated_nodes: &mut FxHashSet<NodeId>,
    always_check_nodes: &mut Vec<NodeId>,
    removed_nodes: &mut Vec<NodeId>,
    dirty_layout_nodes: &mut Vec<NodeId>,
    dirty_paint_nodes: &mut Vec<NodeId>,
    staged_removed: Vec<NodeId>,
    staged_dirty_layout: Vec<NodeId>,
    staged_dirty_paint: Vec<NodeId>,
    staged_updates: Vec<(NodeId, Arc<ComputedStyle>, StyleNodeMeta, bool)>,
) {
    for rm in staged_removed {
        if styles.remove(&rm).is_some() {
            meta_map.remove(&rm);
            pseudo_nodes.remove(&rm);
            animated_nodes.remove(&rm);
            if slot_to_node.get(&(rm.index() as u32)) == Some(&rm) {
                slot_to_node.remove(&(rm.index() as u32));
            }
            removed_nodes.push(rm);
        }
    }
    dirty_layout_nodes.extend(staged_dirty_layout);
    dirty_paint_nodes.extend(staged_dirty_paint);
    for (nid, cs, meta, is_uncacheable) in staged_updates {
        if is_uncacheable && !always_check_nodes.contains(&nid) {
            always_check_nodes.push(nid);
        }
        if meta.has_pseudo {
            pseudo_nodes.insert(nid);
        } else {
            pseudo_nodes.remove(&nid);
        }
        if cs.animation.is_some() {
            animated_nodes.insert(nid);
        } else {
            animated_nodes.remove(&nid);
        }
        styles.insert(nid, cs);
        slot_to_node.insert(nid.index() as u32, nid);
        meta_map.insert(nid, meta);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use diting_css::{CssMediaType, parse_stylesheet_full};
    use diting_dom::tree_sink::parse_html;

    use crate::compute_styles_timed;
    use crate::style_tree::StyleTree;

    fn assert_matches_cold(
        st: &StyleTree,
        tree: &diting_dom::tree::DomTree,
        rules: &[diting_css::ParsedRule],
        kf: &diting_css::KeyframesMap,
        vp: (f32, f32),
    ) {
        let cold = compute_styles_timed(tree, rules, kf, None, &[], vp, None);
        assert_eq!(st.styles().len(), cold.len(), "styled node count mismatch");
        for (nid, expected) in &cold {
            let actual = st.styles().get(nid).map(Arc::as_ref);
            assert_eq!(
                actual,
                Some(expected),
                "style mismatch on node {:?} ({:?})",
                nid,
                tree.with_node(*nid, |n| n
                    .as_element()
                    .map(|e| e.local.to_string())
                    .unwrap_or_default())
            );
        }
    }

    #[test]
    fn independent_inherited_custom_prop_skips_unrelated_descendants_with_cold_parity() {
        let mut body = String::from("<div id=\"theme\" class=\"t1\">");
        for i in 0..200 {
            body.push_str(&format!(
                "<section class=\"card\"><div class=\"row\"><span class=\"lbl\">item {i}</span></div></section>"
            ));
        }
        // Elements exercising every subtle edge case:
        // 1. Direct `var(--accent)` consumer
        body.push_str("<div id=\"accent-box\" class=\"uses-accent\">A</div>");
        // 2. Nested fallback `var(--missing, var(--accent))`
        body.push_str("<div id=\"fb-box\" class=\"uses-fallback\">B</div>");
        // 3. Inline `style="color: var(--accent)"`
        body.push_str("<div id=\"inl-var\" style=\"color: var(--accent)\">C</div>");
        // 4. Local override initially matching parent `--accent: rgb(1, 2, 3)` (no-op overlay before flip!)
        body.push_str("<div id=\"local-same\" class=\"overrides-accent\"><span id=\"local-same-child\" class=\"uses-accent\">D</span></div>");
        // 5. `::before` pseudo whose `content: var(--badge)` activates from undefined -> string
        body.push_str("<div id=\"pseudo-var\" class=\"has-var-before\">E</div>");
        // 6. Explicit non-inherited `border-color: inherit` alongside custom prop change
        body.push_str("<div id=\"explicit-inh\" class=\"inh-border\">F</div>");
        body.push_str("</div>");

        let html = format!("<html><body>{body}</body></html>");
        let tree = parse_html(&html);
        let vp = (1024.0, 768.0);
        let css = r#"
            body { --base: 14px; font-size: 16px; color: rgb(10, 10, 10); }
            .t1 { --accent: rgb(1, 2, 3); --unused: 10px; border-color: rgb(11, 22, 33); }
            .t2 { --accent: rgb(9, 8, 7); --unused: 10px; --badge: "NEW"; border-color: rgb(44, 55, 66); }
            .card { padding: 4px; margin: 2px; background: rgb(250, 250, 250); }
            .row { display: flex; gap: 4px; }
            .lbl { font-weight: 500; }
            .uses-accent { background-color: var(--accent); }
            .uses-fallback { color: var(--missing, var(--accent)); }
            .overrides-accent { --accent: rgb(1, 2, 3); }
            .has-var-before::before { content: var(--badge); color: rgb(200, 0, 0); }
            .inh-border { border-color: inherit; }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());

        let mut st = StyleTree::new(None);
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(77));
        assert_matches_cold(&st, &tree, &rules, &kf, vp);

        // Toggle `.t1` -> `.t2`: changes `--accent`, adds `--badge`, and changes `border-color`.
        // The 200 `.card` subtrees (600 elements!) do NOT reference `--accent`/`--badge` or
        // `border-color: inherit`, so they must skip full cascade via Blink CL 9025431!
        let theme = tree.get_element_by_id("theme").unwrap();
        tree.set_attribute_noted(theme, "class", "t2");
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(77));
        assert!(
            !st.full_rebuild_last_sync,
            "expected incremental recalc, got full rebuild"
        );
        assert!(
            st.last_incremental_visited() <= 16,
            "expected <= 16 full-cascade visits out of 600+ nodes, got {}",
            st.last_incremental_visited()
        );
        assert_matches_cold(&st, &tree, &rules, &kf, vp);

        // Verify local override stayed `rgb(1, 2, 3)` while `.t2` propagated `rgb(9, 8, 7)`
        // to independent descendants (visible via `cs.custom`).
        let local_child = tree.get_element_by_id("local-same-child").unwrap();
        assert_eq!(
            st.styles()[&local_child]
                .custom
                .get("--accent")
                .map(String::as_str),
            Some("rgb(1, 2, 3)")
        );
        let pseudo_var = tree.get_element_by_id("pseudo-var").unwrap();
        assert_eq!(
            st.styles()[&pseudo_var]
                .pseudos
                .as_deref()
                .and_then(|p| p.before.as_ref())
                .and_then(|b| b.content_resolved.as_deref()),
            Some("NEW")
        );

        // Flip back `.t2` -> `.t1` and verify parity again!
        tree.set_attribute_noted(theme, "class", "t1");
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(77));
        assert!(!st.full_rebuild_last_sync);
        assert!(st.last_incremental_visited() <= 16);
        assert_matches_cold(&st, &tree, &rules, &kf, vp);
    }

    #[test]
    #[ignore = "Wave 17D Target 2 microbench: Blink CL 9025431 independent custom-prop propagation vs full cascade"]
    fn bench_wave17d_independent_custom_prop_propagation() {
        let mut body = String::from("<div id=\"root-vars\" class=\"v1\">");
        for i in 0..400 {
            body.push_str(&format!(
                "<div class=\"item\"><span class=\"a\">x{i}</span><span class=\"b\">y{i}</span></div>"
            ));
        }
        for i in 0..5 {
            body.push_str(&format!("<div class=\"reader\">r{i}</div>"));
        }
        body.push_str("</div>");
        let tree = parse_html(&format!("<html><body>{body}</body></html>"));
        let vp = (1024.0, 768.0);
        let css = r#"
            .v1 { --theme-accent: rgb(10, 20, 30); --s0: 1px; --s1: 2px; --s2: 3px; --s3: 4px; }
            .v2 { --theme-accent: rgb(30, 20, 10); --s0: 1px; --s1: 2px; --s2: 3px; --s3: 4px; }
            .item { padding: 4px; margin: 2px; display: flex; }
            .a { padding-left: 2px; }
            .b { padding-right: 2px; }
            .reader { background-color: var(--theme-accent); }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());
        let root_vars = tree.get_element_by_id("root-vars").unwrap();

        let mut st = StyleTree::new(None);
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(91));

        let iters = 50usize;
        let t0 = Instant::now();
        for i in 0..iters {
            tree.set_attribute_noted(root_vars, "class", if i % 2 == 0 { "v2" } else { "v1" });
            let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(91));
        }
        let inc_us = t0.elapsed().as_micros() as f64 / iters as f64;

        let t1 = Instant::now();
        for i in 0..iters {
            tree.set_attribute_noted(root_vars, "class", if i % 2 == 0 { "v2" } else { "v1" });
            let _ = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);
        }
        let cold_us = t1.elapsed().as_micros() as f64 / iters as f64;
        eprintln!(
            "[bench_wave17d_independent_custom_prop] nodes={} inc={:.1}us (visited={}) cold={:.1}us speedup={:.2}x",
            st.styles().len(),
            inc_us,
            st.last_incremental_visited(),
            cold_us,
            cold_us / inc_us.max(0.1)
        );
    }
}
