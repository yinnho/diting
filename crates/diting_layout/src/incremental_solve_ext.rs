//! Extended incremental-solve helpers for removed reparented OOF subtrees and
//! rigid-translation external `static_pos` OOF updates.
//!
//! Kept in a sibling module of [`super`] so `incremental_solve.rs` stays well
//! under the 1,500-line production god-file cap.

use diting_css::{ComputedStyle, Display as CssDisplay, Overflow, PositionMode};
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::prelude::{AlignContent, Display, Position, Size};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::composed::render_children;
use crate::flow_tree::FlowTree;
use crate::incremental_solve_helpers::{
    choose_splice_root, collect_taffy_subtree, composed_parent_of, find_oof_cb_dom,
    find_strict_ancestor_in, has_definite_oof_insets, is_descendant_of_single,
    is_opaque_replaced_leaf, is_valid_splice_root, mark_taffy_ancestors, node_is_incremental_safe,
    prune_nested_splice_roots, taffy_ancestor_matches, validate_and_collect_splice_doms,
};
use crate::layout_solve::SolvedGeometry;
use crate::solve_fixup::{AbsNodeState, oof_parent_rel_rect};
use crate::style_map::is_vertical_writing_mode;
use crate::style_tree::SharedStyleMap;
use crate::text_run::{TextLeaf, is_alignment_promote};

/// Snapshot of an external `static_pos` out-of-flow box captured before the
/// incremental Taffy solve so post-solve verification can either confirm zero
/// change or apply a bit-for-bit exact rigid integer translation.
pub(super) struct ExternalOofCheck {
    pub(super) oof_dom: NodeId,
    pub(super) oof_tnid: diting_taffy::tree::NodeId,
    pub(super) p_tnid: diting_taffy::tree::NodeId,
    pub(super) cb_tnid: diting_taffy::tree::NodeId,
    pub(super) old_rel: (f32, f32, f32, f32),
    pub(super) old_cum: (f32, f32),
    pub(super) old_p_ul_size: Size<f32>,
    pub(super) old_oof_size: Size<f32>,
    pub(super) old_cb_size: Size<f32>,
    pub(super) cb_has_xf: bool,
    pub(super) allow_p_height_change: bool,
}

fn cumulative_unrounded_origin(
    taffy_tree: &FlowTree<TextLeaf>,
    icb_node: diting_taffy::tree::NodeId,
    target: diting_taffy::tree::NodeId,
) -> (f32, f32) {
    let mut chain: Vec<diting_taffy::tree::NodeId> = Vec::with_capacity(24);
    let mut cur = target;
    for _ in 0..256 {
        chain.push(cur);
        if cur == icb_node {
            break;
        }
        let Some(p) = taffy_tree.parent(cur) else {
            break;
        };
        cur = p;
    }
    let (mut cx, mut cy) = (0.0f32, 0.0f32);
    for &id in chain.iter().rev() {
        let u = taffy_tree.unrounded_layout(id);
        cx += u.location.x;
        cy += u.location.y;
    }
    (cx, cy)
}

/// True when `oof_dom` is a direct composed child of `p` and strictly precedes
/// every `sr` in `splice_roots` that lies inside `p`.
fn oof_precedes_all_splices_in_block(
    tree: &DomTree,
    p: NodeId,
    oof_dom: NodeId,
    splice_roots: &[NodeId],
    root_id: NodeId,
) -> bool {
    if composed_parent_of(tree, oof_dom) != Some(p) {
        return false;
    }
    let mut sr_branches: Vec<NodeId> = Vec::new();
    let cap = tree.node_slot_count().saturating_add(16);
    for &sr in splice_roots {
        if !is_descendant_of_single(tree, sr, p, root_id) {
            continue;
        }
        if sr == p {
            return false;
        }
        let mut cur = sr;
        let mut found = None;
        for _ in 0..cap {
            let Some(cp) = composed_parent_of(tree, cur) else {
                break;
            };
            if cp == p {
                found = Some(cur);
                break;
            }
            cur = cp;
        }
        let Some(branch) = found else {
            return false;
        };
        if branch == oof_dom {
            return false;
        }
        if !sr_branches.contains(&branch) {
            sr_branches.push(branch);
        }
    }
    if sr_branches.is_empty() {
        return true;
    }
    let kids = crate::composed::render_children(tree, p);
    let Some(oof_pos) = kids.iter().position(|&k| k == oof_dom) else {
        return false;
    };
    sr_branches.iter().all(|b| {
        kids.iter()
            .position(|k| k == b)
            .is_some_and(|bp| oof_pos < bp)
    })
}

/// Validate every surviving `static_pos` OOF against `splice_roots`, recording
/// pre-solve tracking entries for disjoint external OOFs (or setting
/// `*verify_spliced_box_unchanged = true` when a splice sits inside a parent
/// whose OOF cannot be proven invariant). Returns `false` if incremental solve
/// must bail to cold solve.
#[allow(clippy::too_many_arguments)]
pub(super) fn check_and_prepare_static_pos_oofs(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    splice_roots: &[NodeId],
    removed_set: &FxHashSet<NodeId>,
    root_id: NodeId,
    external_oof_checks: &mut Vec<ExternalOofCheck>,
    verify_spliced_box_unchanged: &mut bool,
) -> bool {
    if solved.static_pos.is_empty() {
        return true;
    }
    let splice_set: FxHashSet<NodeId> = splice_roots.iter().copied().collect();
    let mut pre_memo = FxHashMap::default();
    for &oof_dom in solved.static_pos.keys() {
        if removed_set.contains(&oof_dom) {
            continue;
        }
        if splice_set.contains(&oof_dom) {
            return false;
        }
        let cb_dom = find_oof_cb_dom(tree, styles, oof_dom, root_id);
        if let Some(sr) = find_strict_ancestor_in(tree, oof_dom, &splice_set, root_id) {
            let cb_inside_sr =
                cb_dom.is_some_and(|cb| cb == sr || is_descendant_of_single(tree, cb, sr, root_id));
            if !cb_inside_sr {
                let Some(&old_oof_t) = dom_to_taffy.get(&oof_dom) else {
                    return false;
                };
                let cb_t = match cb_dom {
                    Some(cb) => {
                        if splice_set.contains(&cb) {
                            return false;
                        }
                        let Some(&t) = dom_to_taffy.get(&cb) else {
                            return false;
                        };
                        t
                    }
                    None => icb_node,
                };
                if solved.taffy_tree.parent(old_oof_t) != Some(cb_t) {
                    return false;
                }
            }
            continue;
        }
        let cb_encloses = match cb_dom {
            Some(cb) => {
                if splice_set.contains(&cb)
                    || find_strict_ancestor_in(tree, cb, &splice_set, root_id).is_some()
                {
                    return false;
                }
                splice_roots
                    .iter()
                    .any(|&sr| is_descendant_of_single(tree, sr, cb, root_id))
            }
            None => true,
        };
        if !cb_encloses {
            continue;
        }
        if let Some(chk) = prepare_external_oof_check(
            tree,
            styles,
            solved,
            dom_to_taffy,
            icb_node,
            oof_dom,
            cb_dom,
            splice_roots,
            root_id,
            &mut pre_memo,
        ) {
            external_oof_checks.push(chk);
        } else {
            *verify_spliced_box_unchanged = true;
        }
    }
    true
}

/// Prepare a pre-solve tracking record for one external `static_pos` OOF whose
/// containing block encloses at least one splice root. Returns `None` when the
/// caller must enforce `verify_spliced_box_unchanged`.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_external_oof_check(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    oof_dom: NodeId,
    cb_dom: Option<NodeId>,
    splice_roots: &[NodeId],
    root_id: NodeId,
    pre_memo: &mut FxHashMap<diting_taffy::tree::NodeId, AbsNodeState>,
) -> Option<ExternalOofCheck> {
    let &oof_tnid = dom_to_taffy.get(&oof_dom)?;
    let cb_tnid = cb_dom
        .and_then(|c| dom_to_taffy.get(&c).copied())
        .unwrap_or(icb_node);
    let mut p = composed_parent_of(tree, oof_dom)?;
    let mut crossed_flattened = false;
    let cap = tree.node_slot_count().saturating_add(16);
    for _ in 0..cap {
        if !solved.flattened.contains_key(&p) {
            break;
        }
        if p == root_id {
            return None;
        }
        crossed_flattened = true;
        p = composed_parent_of(tree, p)?;
    }
    let &p_tnid = dom_to_taffy.get(&p)?;
    let sr_in_parent = splice_roots
        .iter()
        .any(|&sr| is_descendant_of_single(tree, sr, p, root_id));
    let allow_p_height_change = if !sr_in_parent {
        false
    } else {
        if crossed_flattened {
            return None;
        }
        let p_css = styles.get(&p)?;
        let p_ts = solved.taffy_tree.style(p_tnid).ok()?;
        if p_ts.display != Display::Block
            || p_ts.align_content != AlignContent::NORMAL
            || is_vertical_writing_mode(p_css)
            || is_alignment_promote(p_ts, p_css)
            || !oof_precedes_all_splices_in_block(tree, p, oof_dom, splice_roots, root_id)
        {
            return None;
        }
        true
    };
    let old_rel = oof_parent_rel_rect(
        &solved.taffy_tree,
        styles,
        &solved.node_map,
        icb_node,
        p_tnid,
        cb_tnid,
        pre_memo,
    )?;
    let old_cum = cumulative_unrounded_origin(&solved.taffy_tree, icb_node, p_tnid);
    let old_p_ul_size = solved.taffy_tree.unrounded_layout(p_tnid).size;
    let old_oof_size = solved.taffy_tree.layout(oof_tnid).ok()?.size;
    let old_cb_size = solved.taffy_tree.layout(cb_tnid).ok()?.size;
    let cb_has_xf = cb_dom
        .and_then(|c| styles.get(&c))
        .is_some_and(|s| s.effective_transform().is_some());
    Some(ExternalOofCheck {
        oof_dom,
        oof_tnid,
        p_tnid,
        cb_tnid,
        old_rel,
        old_cum,
        old_p_ul_size,
        old_oof_size,
        old_cb_size,
        cb_has_xf,
        allow_p_height_change,
    })
}

/// Verify all external `static_pos` OOF parents after the incremental Taffy
/// solve. If an untouched parent translated rigidly by an exact integer delta
/// `(dx, dy)` relative to its containing block (with identical box sizes and
/// zero fractional unrounded drift), shift its `static_pos` entry in-place and
/// mark `oof_tnid` dirty for geometry collection instead of bailing to cold.
pub(super) fn verify_or_shift_external_oofs(
    styles: &SharedStyleMap,
    solved_mut: &mut SolvedGeometry,
    icb_node: diting_taffy::tree::NodeId,
    checks: &[ExternalOofCheck],
    dirty_taffy: &mut FxHashSet<diting_taffy::tree::NodeId>,
    any_size_changed: &mut bool,
) -> bool {
    if checks.is_empty() {
        return true;
    }
    let mut post_memo = FxHashMap::default();
    let mut shifts: Vec<(NodeId, diting_taffy::tree::NodeId, f32, f32)> = Vec::new();
    for chk in checks {
        let Some(rel) = oof_parent_rel_rect(
            &solved_mut.taffy_tree,
            styles,
            &solved_mut.node_map,
            icb_node,
            chk.p_tnid,
            chk.cb_tnid,
            &mut post_memo,
        ) else {
            return false;
        };
        let new_cum = cumulative_unrounded_origin(&solved_mut.taffy_tree, icb_node, chk.p_tnid);
        if rel == chk.old_rel && new_cum == chk.old_cum {
            continue;
        }
        // Reject width change, or height change / dirty state on disjoint parents.
        if rel.2 != chk.old_rel.2 {
            return false;
        }
        if !chk.allow_p_height_change
            && (rel.3 != chk.old_rel.3 || dirty_taffy.contains(&chk.p_tnid))
        {
            return false;
        }
        let new_p_ul_size = solved_mut.taffy_tree.unrounded_layout(chk.p_tnid).size;
        if new_p_ul_size.width != chk.old_p_ul_size.width
            || (!chk.allow_p_height_change && new_p_ul_size.height != chk.old_p_ul_size.height)
        {
            return false;
        }
        if solved_mut.taffy_tree.parent(chk.oof_tnid) != Some(chk.cb_tnid) {
            return false;
        }
        let Ok(new_oof_l) = solved_mut.taffy_tree.layout(chk.oof_tnid) else {
            return false;
        };
        if new_oof_l.size != chk.old_oof_size {
            return false;
        }
        if chk.cb_has_xf {
            let Ok(new_cb_l) = solved_mut.taffy_tree.layout(chk.cb_tnid) else {
                return false;
            };
            if new_cb_l.size != chk.old_cb_size {
                return false;
            }
        }
        // Ensure no strict ancestor of `p_tnid` before `cb_tnid` carries its
        // own `static_pos` override (which could decouple `p_tnid`'s origin).
        let mut anc = solved_mut.taffy_tree.parent(chk.p_tnid);
        let mut steps = 0usize;
        while let Some(a) = anc {
            steps += 1;
            if a == chk.cb_tnid || a == icb_node || steps > 256 {
                break;
            }
            if solved_mut
                .node_map
                .get(&a)
                .is_some_and(|d| solved_mut.static_pos.contains_key(d))
            {
                return false;
            }
            anc = solved_mut.taffy_tree.parent(a);
        }
        let dx = rel.0 - chk.old_rel.0;
        let dy = rel.1 - chk.old_rel.1;
        let cum_dx = new_cum.0 - chk.old_cum.0;
        let cum_dy = new_cum.1 - chk.old_cum.1;
        if !dx.is_finite()
            || !dy.is_finite()
            || !cum_dx.is_finite()
            || !cum_dy.is_finite()
            || dx.fract() != 0.0
            || dy.fract() != 0.0
            || cum_dx != dx
            || cum_dy != dy
        {
            return false;
        }
        shifts.push((chk.oof_dom, chk.oof_tnid, dx, dy));
    }
    for (oof_dom, oof_tnid, dx, dy) in shifts {
        if let Some(sp) = solved_mut.static_pos.get_mut(&oof_dom) {
            sp.0 += dx;
            sp.1 += dy;
        }
        mark_taffy_ancestors(&solved_mut.taffy_tree, oof_tnid, dirty_taffy);
        *any_size_changed = true;
    }
    true
}

/// Identify removed DOM subtrees in `pending_removed` that were previously
/// reparented as `Position::Absolute` out-of-flow boxes under a containing
/// block outside `old_plan_tnids` (for example `<ul class="filters">` inside a
/// removed `<footer class="footer">` whose CB is `<section class="todoapp">`).
///
/// Returns `Some((removed_oofs, removed_oof_tnids))` when every such removed
/// node is safely covered by recycling its reparented OOF root directly from
/// its containing block, or `None` if any non-OOF removed node sits outside
/// `old_plan_tnids` (requiring a cold fallback).
pub(super) type RemovedReparentedOofs = (
    Vec<(diting_taffy::tree::NodeId, diting_taffy::tree::NodeId)>,
    FxHashSet<diting_taffy::tree::NodeId>,
);

pub(super) fn collect_removed_reparented_oofs(
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    old_plan_tnids: &FxHashSet<diting_taffy::tree::NodeId>,
    pending_removed: &[NodeId],
    icb_node: diting_taffy::tree::NodeId,
    root_id: NodeId,
) -> Option<RemovedReparentedOofs> {
    let mut removed_oofs: Vec<(diting_taffy::tree::NodeId, diting_taffy::tree::NodeId)> =
        Vec::new();
    let mut removed_oof_tnids: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
    let check_scrollbars = !crate::scrollbars::active_bars_suppressed();

    for &rm in pending_removed {
        let Some(&tnid) = dom_to_taffy.get(&rm) else {
            continue;
        };
        if taffy_ancestor_matches(&solved.taffy_tree, Some(tnid), |id| {
            old_plan_tnids.contains(&id) || removed_oof_tnids.contains(&id)
        }) {
            continue;
        }
        // Climb to the outermost removed DOM node along `tnid -> cb_t`.
        let mut top_rm = tnid;
        let mut cur = tnid;
        for _ in 0..512 {
            let Some(p) = solved.taffy_tree.parent(cur) else {
                break;
            };
            if p == icb_node || old_plan_tnids.contains(&p) || removed_oof_tnids.contains(&p) {
                break;
            }
            if let Some(&pd) = solved.node_map.get(&p) {
                if styles.contains_key(&pd) {
                    break;
                }
                top_rm = p;
            }
            cur = p;
        }
        if removed_oof_tnids.contains(&top_rm) {
            continue;
        }
        if solved
            .taffy_tree
            .style(top_rm)
            .ok()
            .is_none_or(|ts| ts.position != Position::Absolute)
        {
            return None;
        }
        let cb_t = solved.taffy_tree.parent(top_rm)?;
        if solved.run_wrappers.contains(&cb_t) {
            return None;
        }
        if cb_t != icb_node {
            let &cb_dom = solved.node_map.get(&cb_t)?;
            if cb_dom != root_id {
                if solved.used_scrollbars.contains_key(&cb_dom) {
                    return None;
                }
                if check_scrollbars
                    && styles.get(&cb_dom).is_some_and(|s| {
                        matches!(s.overflow_x, Some(Overflow::Auto | Overflow::Scroll))
                            || matches!(s.overflow_y, Some(Overflow::Auto | Overflow::Scroll))
                    })
                {
                    return None;
                }
            }
        }
        // Verify no live DOM node remains inside `top_rm`'s Taffy subtree.
        for sub_t in collect_taffy_subtree(&solved.taffy_tree, top_rm) {
            if let Some(&sub_dom) = solved.node_map.get(&sub_t)
                && styles.contains_key(&sub_dom)
            {
                return None;
            }
        }
        removed_oof_tnids.insert(top_rm);
        removed_oofs.push((top_rm, cb_t));
    }
    Some((removed_oofs, removed_oof_tnids))
}

#[inline]
fn is_oof_position(s: &ComputedStyle) -> bool {
    matches!(
        s.position,
        Some(PositionMode::Absolute | PositionMode::Fixed)
    )
}

/// True when `d` is a newly inserted (not yet in `dom_to_taffy`)
/// out-of-flow box whose containing block is the initial containing block
/// (`find_oof_cb_dom == None`, e.g. a `<canvas style="position:absolute;left:0;top:0">`
/// or `<ul class="filters" style="position:absolute;left:0;right:0">` inside a `ShadowRoot`).
pub(super) fn is_new_icb_oof(
    tree: &DomTree,
    styles: &SharedStyleMap,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    d: NodeId,
    root_id: NodeId,
) -> bool {
    if dom_to_taffy.contains_key(&d) {
        return false;
    }
    let Some(st) = styles.get(&d) else {
        return false;
    };
    let pos_ok = match st.position {
        Some(PositionMode::Absolute) => true,
        Some(PositionMode::Fixed) => has_definite_oof_insets(st),
        _ => false,
    };
    pos_ok
        && st.display != Some(CssDisplay::None)
        && !st.display_contents
        && find_oof_cb_dom(tree, styles, d, root_id).is_none()
}

/// Extension of `choose_splice_root` that lifts newly-added definite-inset
/// ICB-parented OOF elements (such as shadow-root children with `position:
/// absolute; left: 0; top: 0`) to their enclosing composed parent's splice root.
#[allow(clippy::too_many_arguments)]
pub(super) fn choose_splice_root_or_icb_oof(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    dirty_dom: NodeId,
    root_id: NodeId,
    structural_change: bool,
    own_style_dirty: bool,
) -> Option<NodeId> {
    if let Some(sr) = choose_splice_root(
        tree,
        styles,
        solved,
        dom_to_taffy,
        icb_node,
        dirty_dom,
        root_id,
        structural_change,
        own_style_dirty,
    ) {
        return Some(sr);
    }
    if is_new_icb_oof(tree, styles, dom_to_taffy, dirty_dom, root_id) {
        let parent = composed_parent_of(tree, dirty_dom)?;
        if parent != root_id {
            return choose_splice_root(
                tree,
                styles,
                solved,
                dom_to_taffy,
                icb_node,
                parent,
                root_id,
                structural_change,
                false,
            );
        }
    }
    None
}

/// Resolve minimal safe splice roots for `dirty_nodes`, memoizing composed
/// ancestry into `covered` so a batch of newly inserted descendants (e.g. 100
/// TodoMVC `<li>` items under one `<ul class="todo-list">`) runs full
/// `choose_splice_root` + `table_ancestry_incremental_safe` once per root
/// instead of O(dirty × depth).
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_splice_roots_fast(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    dirty_nodes: &[NodeId],
    style_dirty_layout_set: &FxHashSet<NodeId>,
    root_id: NodeId,
    structural_change: bool,
) -> Option<Vec<NodeId>> {
    let mut splice_roots: Vec<NodeId> = Vec::new();
    if dirty_nodes.len() <= 2 {
        for &d in dirty_nodes {
            let sr = choose_splice_root_or_icb_oof(
                tree,
                styles,
                solved,
                dom_to_taffy,
                icb_node,
                d,
                root_id,
                structural_change,
                style_dirty_layout_set.contains(&d),
            )?;
            if !splice_roots.contains(&sr) {
                splice_roots.push(sr);
            }
        }
        return Some(splice_roots);
    }

    let has_shadows = tree.subtree_has_shadow_roots(root_id);
    let mut covered: FxHashMap<NodeId, NodeId> =
        FxHashMap::with_capacity_and_hasher(dirty_nodes.len().min(1024), Default::default());
    let mut trail: Vec<NodeId> = Vec::with_capacity(16);

    for &d in dirty_nodes {
        if d == root_id {
            return None;
        }
        let pos = styles.get(&d).and_then(|s| s.position);
        let is_oof = matches!(pos, Some(PositionMode::Absolute | PositionMode::Fixed));
        let mut hit_sr: Option<NodeId> = None;

        if !covered.is_empty() {
            if !is_oof {
                if let Some(&sr) = covered.get(&d) {
                    hit_sr = Some(sr);
                } else {
                    let view = tree.read_view();
                    trail.clear();
                    trail.push(d);
                    let mut cur = if has_shadows {
                        view.composed_parent(d)
                    } else {
                        view.get(d).and_then(|n| n.parent)
                    };
                    for _ in 0..16 {
                        let Some(anc) = cur else { break };
                        if let Some(&sr) = covered.get(&anc) {
                            hit_sr = Some(sr);
                            break;
                        }
                        if anc == root_id {
                            break;
                        }
                        trail.push(anc);
                        cur = if has_shadows {
                            view.composed_parent(anc)
                        } else {
                            view.get(anc).and_then(|n| n.parent)
                        };
                    }
                    if let Some(sr) = hit_sr {
                        for &t in &trail {
                            covered.insert(t, sr);
                        }
                    }
                }
            } else if pos == Some(PositionMode::Absolute) && !dom_to_taffy.contains_key(&d) {
                let view = tree.read_view();
                let mut cur = if has_shadows {
                    view.composed_parent(d)
                } else {
                    view.get(d).and_then(|n| n.parent)
                };
                let mut cb = None;
                for _ in 0..view.node_slot_count().saturating_add(16) {
                    let Some(nid) = cur else { break };
                    if styles.get(&nid).is_some_and(|anc| {
                        anc.creates_fixed_containing_block()
                            || matches!(
                                anc.position,
                                Some(
                                    PositionMode::Relative
                                        | PositionMode::Absolute
                                        | PositionMode::Fixed
                                )
                            )
                    }) {
                        cb = Some(nid);
                        break;
                    }
                    if nid == root_id {
                        break;
                    }
                    cur = if has_shadows {
                        view.composed_parent(nid)
                    } else {
                        view.get(nid).and_then(|n| n.parent)
                    };
                }
                if let Some(cb_dom) = cb
                    && let Some(&sr) = covered.get(&cb_dom)
                {
                    covered.insert(d, sr);
                    hit_sr = Some(sr);
                }
            }
        }

        if hit_sr.is_some() {
            continue;
        }

        let sr = choose_splice_root_or_icb_oof(
            tree,
            styles,
            solved,
            dom_to_taffy,
            icb_node,
            d,
            root_id,
            structural_change,
            style_dirty_layout_set.contains(&d),
        )?;
        covered.insert(sr, sr);
        if !is_oof {
            let view = tree.read_view();
            let mut cur = Some(d);
            for _ in 0..32 {
                let Some(nid) = cur else { break };
                covered.insert(nid, sr);
                if nid == sr || nid == root_id {
                    break;
                }
                cur = if has_shadows {
                    view.composed_parent(nid)
                } else {
                    view.get(nid).and_then(|n| n.parent)
                };
            }
        }
        if !splice_roots.contains(&sr) {
            splice_roots.push(sr);
        }
    }
    Some(splice_roots)
}

/// Mark Taffy ancestors only for paint-dirty DOM nodes that lie OUTSIDE
/// `local_node_map` (every node inside `local_node_map` is freshly constructed,
/// guaranteed absent from `SubtreeCollectCache`, and already sits beneath a
/// dirty splice root or reparented CB), and populate `override_dirty_doms`
/// without triplicating `local_node_map` entries.
#[allow(clippy::too_many_arguments)]
pub(super) fn mark_ext_paint_dirty_and_collect_override_doms(
    solved_mut: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    local_node_map: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    paint_dirty_set: &FxHashSet<NodeId>,
    newly_flattened: &[NodeId],
    dirty_taffy: &mut FxHashSet<diting_taffy::tree::NodeId>,
    override_dirty_doms: &mut Vec<NodeId>,
) {
    let newly_flat_set: Option<FxHashSet<NodeId>> =
        (!newly_flattened.is_empty()).then(|| newly_flattened.iter().copied().collect());
    let mut ext_paint_doms: Vec<NodeId> = Vec::new();
    for &dom_id in paint_dirty_set {
        if let Some(&t) = dom_to_taffy.get(&dom_id) {
            if !local_node_map.contains_key(&t) {
                crate::incremental_solve_helpers::mark_taffy_ancestors_and_pseudos(
                    &solved_mut.taffy_tree,
                    t,
                    dirty_taffy,
                );
                ext_paint_doms.push(dom_id);
            }
        } else if newly_flat_set.as_ref().is_none_or(|s| !s.contains(&dom_id))
            && let Some(kids) = solved_mut.flattened.get(&dom_id)
        {
            let mut any_ext = false;
            for &k in kids {
                if !local_node_map.contains_key(&k) {
                    mark_taffy_ancestors(&solved_mut.taffy_tree, k, dirty_taffy);
                    any_ext = true;
                }
            }
            if any_ext {
                ext_paint_doms.push(dom_id);
            }
        }
    }
    for &t in dirty_taffy.iter() {
        if !local_node_map.contains_key(&t)
            && let Some(&d) = solved_mut.node_map.get(&t)
        {
            override_dirty_doms.push(d);
        }
    }
    override_dirty_doms.extend(local_node_map.values().copied());
    override_dirty_doms.extend(ext_paint_doms);
    override_dirty_doms.extend(newly_flattened.iter().copied());
}

/// Validate `sr`'s composed subtree, collecting element DOMs, pre-existing
/// external OOF swaps, and newly-inserted definite-inset ICB-parented OOFs.
#[allow(clippy::too_many_arguments)]
pub(super) fn validate_and_collect_splice_doms_with_icb_oofs(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    old_sr_tnid: Option<diting_taffy::tree::NodeId>,
    sr: NodeId,
    root_id: NodeId,
    out_doms: &mut Vec<NodeId>,
    out_oof_swaps: &mut Vec<(
        NodeId,
        diting_taffy::tree::NodeId,
        diting_taffy::tree::NodeId,
    )>,
    out_new_icb_oofs: &mut Vec<NodeId>,
) -> bool {
    let base_doms = out_doms.len();
    let base_swaps = out_oof_swaps.len();
    if validate_and_collect_splice_doms(
        tree,
        styles,
        solved,
        dom_to_taffy,
        icb_node,
        old_sr_tnid,
        sr,
        root_id,
        out_doms,
        out_oof_swaps,
    ) {
        return true;
    }
    let Some(sr_t) = old_sr_tnid else {
        return false;
    };
    out_doms.truncate(base_doms);
    out_oof_swaps.truncate(base_swaps);
    let base_new = out_new_icb_oofs.len();

    let mut check_elem = |nid: NodeId| -> bool {
        if nid != sr
            && let Some(&old_t) = dom_to_taffy.get(&nid)
            && !taffy_ancestor_matches(&solved.taffy_tree, Some(old_t), |a| {
                a == sr_t || out_oof_swaps.iter().any(|&(_, oof_t, _)| a == oof_t)
            })
        {
            let Some(old_cb_t) = solved.taffy_tree.parent(old_t) else {
                return false;
            };
            let st = styles.get(&nid);
            if st.is_some_and(|s| s.display == Some(CssDisplay::None)) {
                out_oof_swaps.push((nid, old_t, old_cb_t));
                return node_is_incremental_safe(tree, styles, nid, root_id, None);
            }
            if st.is_some_and(|s| is_oof_position(s)) {
                let new_cb_t = find_oof_cb_dom(tree, styles, nid, root_id)
                    .and_then(|c| dom_to_taffy.get(&c).copied())
                    .unwrap_or(icb_node);
                if new_cb_t != old_cb_t {
                    return false;
                }
                out_oof_swaps.push((nid, old_t, old_cb_t));
                return node_is_incremental_safe(tree, styles, nid, root_id, None);
            }
            return false;
        }
        if nid != sr && is_new_icb_oof(tree, styles, dom_to_taffy, nid, root_id) {
            if !node_is_incremental_safe(tree, styles, nid, root_id, None) {
                return false;
            }
            out_new_icb_oofs.push(nid);
            return true;
        }
        node_is_incremental_safe(tree, styles, nid, root_id, Some(sr))
    };

    let has_shadows = tree.subtree_has_shadow_roots(sr);
    let cap = tree.node_slot_count().saturating_add(16);
    let (mut stack, mut steps) = (vec![sr], 0usize);
    if !has_shadows {
        let view = tree.read_view();
        while let Some(nid) = stack.pop() {
            steps += 1;
            if steps > cap {
                out_new_icb_oofs.truncate(base_new);
                return false;
            }
            let Some(node) = view.get(nid) else {
                continue;
            };
            if node.is_element() {
                if nid != sr
                    && styles
                        .get(&nid)
                        .is_some_and(|s| s.display == Some(CssDisplay::None))
                    && !dom_to_taffy.contains_key(&nid)
                    && !solved.flattened.contains_key(&nid)
                {
                    continue;
                }
                if !check_elem(nid) {
                    out_new_icb_oofs.truncate(base_new);
                    return false;
                }
                out_doms.push(nid);
                if is_opaque_replaced_leaf(tree, nid) {
                    continue;
                }
            }
            let mut c = node.last_child;
            while let Some(cid) = c {
                stack.push(cid);
                c = view.get(cid).and_then(|cn| cn.prev_sibling);
            }
        }
    } else {
        while let Some(nid) = stack.pop() {
            steps += 1;
            if steps > cap {
                out_new_icb_oofs.truncate(base_new);
                return false;
            }
            if tree.with_node(nid, |n| n.is_element()).unwrap_or(false) {
                if nid != sr
                    && styles
                        .get(&nid)
                        .is_some_and(|s| s.display == Some(CssDisplay::None))
                    && !dom_to_taffy.contains_key(&nid)
                    && !solved.flattened.contains_key(&nid)
                {
                    continue;
                }
                if !check_elem(nid) {
                    out_new_icb_oofs.truncate(base_new);
                    return false;
                }
                out_doms.push(nid);
                if is_opaque_replaced_leaf(tree, nid) {
                    continue;
                }
            }
            stack.extend(render_children(tree, nid).into_iter().rev());
        }
    }
    out_new_icb_oofs.len() > base_new
}

/// Move newly-built definite-inset ICB OOF Taffy nodes from their temporary
/// parent inside a spliced subtree directly into `icb_node` at their exact
/// composed pre-order index so `paint_order` and layout match cold solve.
#[allow(clippy::too_many_arguments)]
pub(crate) fn attach_new_icb_oofs(
    tree: &DomTree,
    solved_mut: &mut SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    root_id: NodeId,
    reparent_slot_swaps: &[(
        NodeId,
        diting_taffy::tree::NodeId,
        diting_taffy::tree::NodeId,
    )],
    new_icb_oofs: &[NodeId],
    dirty_taffy: &mut FxHashSet<diting_taffy::tree::NodeId>,
) -> bool {
    if new_icb_oofs.is_empty() {
        return true;
    }
    let mut seen: FxHashSet<NodeId> = FxHashSet::default();
    for &oof_dom in new_icb_oofs {
        if !seen.insert(oof_dom) {
            continue;
        }
        let Some(&oof_t) = dom_to_taffy.get(&oof_dom) else {
            // Inside a `display: none` ancestor — no Taffy box was constructed.
            continue;
        };
        if solved_mut
            .taffy_tree
            .style(oof_t)
            .ok()
            .is_none_or(|ts| ts.position != Position::Absolute)
        {
            return false;
        }
        if solved_mut.taffy_tree.parent(oof_t) == Some(icb_node) {
            continue;
        }
        let prev_parent = solved_mut.taffy_tree.parent(oof_t);
        let idx = {
            let icb_kids = solved_mut.taffy_tree.children_slice(icb_node);
            if icb_kids.is_empty() {
                return false;
            }
            let mut target_idx = icb_kids.len();
            for (i, &kid) in icb_kids.iter().enumerate().skip(1) {
                let Some(kid_dom) = solved_mut.node_map.get(&kid).copied().or_else(|| {
                    reparent_slot_swaps
                        .iter()
                        .find(|&&(_, old_t, _)| old_t == kid)
                        .map(|&(d, _, _)| d)
                }) else {
                    return false;
                };
                let Some(ord) =
                    crate::solve_fixup::composed_preorder_cmp(tree, oof_dom, kid_dom, root_id)
                else {
                    return false;
                };
                if ord == std::cmp::Ordering::Less {
                    target_idx = i;
                    break;
                }
            }
            target_idx
        };
        if solved_mut
            .taffy_tree
            .insert_child_at(icb_node, idx, oof_t)
            .is_err()
        {
            return false;
        }
        if let Some(pp) = prev_parent {
            mark_taffy_ancestors(&solved_mut.taffy_tree, pp, dirty_taffy);
        }
        mark_taffy_ancestors(&solved_mut.taffy_tree, oof_t, dirty_taffy);
    }
    true
}

/// Insert a freshly built `OofShow` child into `parent_tnid`, preserving
/// ancestor Taffy caches whenever `in_place_oof_ok` holds and the containing
/// block supports in-place OOF positioning; otherwise marks any previously
/// deferred in-place parents dirty and falls back to `insert_child_at`.
#[allow(clippy::too_many_arguments)]
pub(super) fn insert_oof_show_child(
    taffy_tree: &mut crate::flow_tree::FlowTree<crate::text_run::TextLeaf>,
    parent_tnid: diting_taffy::tree::NodeId,
    icb_node: diting_taffy::tree::NodeId,
    live_insert_idx: usize,
    new_tnid: diting_taffy::tree::NodeId,
    in_place_oof_ok: &mut bool,
    in_place_oof_shows: &mut Vec<(
        diting_taffy::tree::NodeId,
        diting_taffy::tree::NodeId,
        usize,
    )>,
) -> bool {
    let use_in_place = *in_place_oof_ok
        && taffy_tree.can_solve_oof_child_in_place(parent_tnid, icb_node, new_tnid);
    let insert_res = if use_in_place {
        taffy_tree.insert_oof_child_preserving_caches(parent_tnid, live_insert_idx, new_tnid)
    } else {
        if *in_place_oof_ok {
            *in_place_oof_ok = false;
            for (p_t, _, _) in in_place_oof_shows.drain(..) {
                let _ = taffy_tree.mark_dirty_node(p_t);
                taffy_tree.invalidate_round_subtree(p_t);
            }
        }
        taffy_tree.insert_child_at(parent_tnid, live_insert_idx, new_tnid)
    };
    if insert_res.is_err() {
        taffy_tree.recycle_subtree(new_tnid);
        return false;
    }
    if use_in_place {
        in_place_oof_shows.push((parent_tnid, new_tnid, live_insert_idx));
    }
    true
}

/// Drop container nodes from `dirty_nodes` whose only layout-dirty trigger was
/// a no-op DOM `childList` mutation (e.g. Vue/Nuxt inserting or removing
/// comment anchors or `display: none` `<Teleport>` / message nodes inside
/// `<body>` or `<div id="page">`) while their rendered Taffy child list is
/// still 100% identical in exact order and their own `ComputedStyle` did not
/// change. Keeps splice roots tight around `<main>` instead of climbing to
/// `<body>` / `<div id="page">`.
#[allow(clippy::too_many_arguments)]
pub(super) fn filter_noop_child_list_dirty(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    style_dirty_layout: &FxHashSet<NodeId>,
    dirty_nodes: &mut Vec<NodeId>,
    root_id: NodeId,
) {
    if dirty_nodes.is_empty() {
        return;
    }
    let view = tree.read_view();
    let has_shadows = view.has_shadow_roots() && tree.subtree_has_shadow_roots(root_id);
    let cap = view.node_slot_count().saturating_add(16);

    dirty_nodes.retain(|&d| {
        if d == root_id || style_dirty_layout.contains(&d) {
            return true;
        }
        let Some(&d_tnid) = dom_to_taffy.get(&d) else {
            return true;
        };
        if solved.flattened.contains_key(&d) || solved.run_wrappers.contains(&d_tnid) {
            return true;
        }
        if has_shadows && (view.shadow_root(d).is_some() || view.is_html_slot_element(d)) {
            return true;
        }
        let Some(dn) = view.get(d) else {
            return true;
        };
        if let Some(el) = dn.as_element() {
            let tag = el.local.as_str();
            if matches!(
                tag,
                "svg"
                    | "img"
                    | "input"
                    | "textarea"
                    | "select"
                    | "canvas"
                    | "video"
                    | "audio"
                    | "iframe"
                    | "object"
                    | "embed"
                    | "table"
                    | "thead"
                    | "tbody"
                    | "tfoot"
                    | "tr"
                    | "td"
                    | "th"
                    | "caption"
                    | "col"
                    | "colgroup"
            ) {
                return true;
            }
        }
        if let Some(ds) = styles.get(&d)
            && matches!(
                ds.display,
                Some(
                    CssDisplay::Table
                        | CssDisplay::TableRow
                        | CssDisplay::TableCell
                        | CssDisplay::TableCaption
                )
            )
        {
            return true;
        }
        let d_kids = solved.taffy_tree.children_slice(d_tnid);
        for &k in d_kids {
            if solved.run_wrappers.contains(&k) || solved.taffy_tree.is_word(k) {
                return true;
            }
            if let Some(ctx) = solved.taffy_tree.get_node_context(k)
                && !matches!(ctx, TextLeaf::Pseudo { .. })
            {
                return true;
            }
        }

        // Advance `ki` over `::before`/`::after` pseudos and live reparented
        // descendant OOFs whose DOM parent is not `d`, returning the next
        // expected direct-child Taffy box.
        let mut ki = 0usize;
        let next_direct_taffy_kid =
            |ki: &mut usize| -> Result<Option<diting_taffy::tree::NodeId>, ()> {
                while *ki < d_kids.len() {
                    let k = d_kids[*ki];
                    *ki += 1;
                    if matches!(
                        solved.taffy_tree.get_node_context(k),
                        Some(TextLeaf::Pseudo { .. })
                    ) {
                        continue;
                    }
                    let Some(&k_dom) = solved.node_map.get(&k) else {
                        return Err(());
                    };
                    if view.get(k_dom).and_then(|n| n.parent) != Some(d) {
                        // Reparented descendant OOF whose CB is `d`: keep skipping
                        // only while it is still live and positioned OOF.
                        if styles.get(&k_dom).is_some_and(|s| is_oof_position(s))
                            && view.get(k_dom).is_some()
                        {
                            continue;
                        }
                        return Err(());
                    }
                    return Ok(Some(k));
                }
                Ok(None)
            };

        let mut cur = dn.first_child;
        let mut steps = 0usize;
        let mut last_oof_pos: Option<(diting_taffy::tree::NodeId, usize)> = None;
        while let Some(cid) = cur {
            steps += 1;
            if steps > cap {
                return true;
            }
            let Some(cn) = view.get(cid) else {
                return true;
            };
            cur = cn.next_sibling;
            match &cn.data {
                diting_dom::NodeData::Element { .. } => {
                    let Some(cst) = styles.get(&cid) else {
                        return true;
                    };
                    if cst.display == Some(CssDisplay::None) {
                        if dom_to_taffy.contains_key(&cid) || solved.flattened.contains_key(&cid) {
                            return true;
                        }
                        continue;
                    }
                    if cst.display_contents {
                        return true;
                    }
                    let Some(&c_tnid) = dom_to_taffy.get(&cid) else {
                        return true;
                    };
                    if solved.taffy_tree.parent(c_tnid) == Some(d_tnid) {
                        match next_direct_taffy_kid(&mut ki) {
                            Ok(Some(expected)) if expected == c_tnid => {}
                            _ => return true,
                        }
                    } else if is_oof_position(cst)
                        && let Some(cb_tnid) = solved.taffy_tree.parent(c_tnid)
                    {
                        // A moved/dirty/static-pos reparented OOF or a reordered
                        // pair under the same CB changes DOM paint/hit-test order
                        // (e.g. `elementFromPoint` tie-breaking), so keep `d` dirty.
                        if view.dirty_bits(cid) != 0 || solved.static_pos.contains_key(&cid) {
                            return true;
                        }
                        let Some(pos) = solved
                            .taffy_tree
                            .children_slice(cb_tnid)
                            .iter()
                            .position(|&k| k == c_tnid)
                        else {
                            return true;
                        };
                        if let Some((prev_cb, prev_pos)) = last_oof_pos
                            && prev_cb == cb_tnid
                            && pos <= prev_pos
                        {
                            return true;
                        }
                        last_oof_pos = Some((cb_tnid, pos));
                        continue;
                    } else {
                        return true;
                    }
                }
                diting_dom::NodeData::Text { contents } if !contents.trim().is_empty() => {
                    return true;
                }
                _ => {}
            }
        }
        // Verify no removed direct DOM-child Taffy box remains in `d_kids[ki..]`.
        match next_direct_taffy_kid(&mut ki) {
            Ok(None) => false, // Drop `d` from `dirty_nodes` — rendered children are identical!
            _ => true,
        }
    });
}

/// If a `static_pos` OOF inside a splice root `sr` has its CB at a safe
/// enclosing ancestor `cb` AND does NOT already have an existing slot under
/// `cb_tnid`, lift `sr` to `cb` so the OOF stays local.
#[allow(clippy::too_many_arguments)]
pub(super) fn lift_static_pos_oofs_to_cb(
    tree: &DomTree,
    styles: &SharedStyleMap,
    solved: &SolvedGeometry,
    dom_to_taffy: &FxHashMap<NodeId, diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    removed_set: &FxHashSet<NodeId>,
    root_id: NodeId,
    splice_roots: &mut Vec<NodeId>,
) {
    if solved.static_pos.is_empty() {
        return;
    }
    let mut lifted = false;
    let mut splice_set: FxHashSet<NodeId> = splice_roots.iter().copied().collect();
    for &oof_dom in solved.static_pos.keys() {
        if removed_set.contains(&oof_dom) {
            continue;
        }
        let Some(sr) = find_strict_ancestor_in(tree, oof_dom, &splice_set, root_id) else {
            continue;
        };
        let Some(cb) = find_oof_cb_dom(tree, styles, oof_dom, root_id) else {
            continue;
        };
        if cb == sr || is_descendant_of_single(tree, cb, sr, root_id) {
            continue;
        }
        if let (Some(&old_oof_t), Some(&cb_t)) = (dom_to_taffy.get(&oof_dom), dom_to_taffy.get(&cb))
            && !splice_set.contains(&cb)
            && solved.taffy_tree.parent(old_oof_t) == Some(cb_t)
        {
            continue;
        }
        if cb != root_id
            && is_descendant_of_single(tree, sr, cb, root_id)
            && is_valid_splice_root(tree, styles, solved, dom_to_taffy, icb_node, cb, root_id)
            && let Some(slot) = splice_roots.iter_mut().find(|x| **x == sr)
        {
            *slot = cb;
            splice_set.remove(&sr);
            splice_set.insert(cb);
            lifted = true;
        }
    }
    if lifted {
        splice_roots.sort_unstable_by_key(|n| n.raw());
        splice_roots.dedup();
        prune_nested_splice_roots(tree, splice_roots, root_id);
    }
}

/// Clear all `PersistentLayoutSession` buffers in place while keeping bounded
/// capacity warm across session resets (prevents `madvise` churn on large maps).
impl super::PersistentLayoutSession {
    pub(super) fn clear_keep_capacity(&mut self) {
        self.style_tree.clear();
        self.clear_layout_keep_styles_inner();
        self.pending_full_rebuild = false;
    }

    pub(super) fn clear_layout_keep_styles_inner(&mut self) {
        const MAP_CAP: usize = 8192;
        const VEC_CAP: usize = 8192;
        drop(self.solved.take());
        self.dom_to_taffy.clear();
        if self.dom_to_taffy.capacity() > MAP_CAP {
            self.dom_to_taffy.shrink_to(1024);
        }
        self.collect_cache.clear();
        if self.collect_cache.entries.capacity() > MAP_CAP {
            self.collect_cache.entries.clear();
            self.collect_cache.entries.shrink_to(1024);
        }
        if self.collect_cache.prev_paint_order.capacity() > VEC_CAP {
            self.collect_cache.prev_paint_order.shrink_to(1024);
        }
        if self.collect_cache.abs_by_node.capacity() > MAP_CAP {
            self.collect_cache.abs_by_node.shrink_to(1024);
        }
        if self.collect_cache.kid_to_flattened.capacity() > MAP_CAP {
            self.collect_cache.kid_to_flattened.shrink_to(1024);
        }
        self.output.rects.clear();
        if self.output.rects.capacity() > MAP_CAP {
            self.output.rects.shrink_to(1024);
        }
        self.output.paint_order.clear();
        if self.output.paint_order.capacity() > VEC_CAP {
            self.output.paint_order.shrink_to(1024);
        }
        self.output.local_geom.clear();
        if self.output.local_geom.capacity() > MAP_CAP {
            self.output.local_geom.shrink_to(1024);
        }
        self.output.dirty_visual_rects.clear();
        if self.output.dirty_visual_rects.capacity() > VEC_CAP {
            self.output.dirty_visual_rects.shrink_to(512);
        }
        self.output.text_ink_extent = (0.0, 0.0);
        for v in [
            &mut self.pending_dirty_layout,
            &mut self.pending_dirty_paint,
            &mut self.pending_pure_live_checks,
            &mut self.pending_removed,
            &mut self.last_override_dirty_doms,
            &mut self.last_override_removed_doms,
        ] {
            v.clear();
            if v.capacity() > VEC_CAP {
                v.shrink_to(256);
            }
        }
        self.cached_overrides.clear();
        self.last_viewport = (0.0, 0.0);
        self.last_style_rev = u64::MAX;
        self.last_layout_rev = u64::MAX;
        self.last_dom_tree_id = 0;
        self.last_can_incremental_solve = false;
        self.last_vp_scrollbar = diting_css::UsedScrollbar::default();
        self.last_used_incremental_solve = false;
        self.last_skipped_harvest = false;
        self.last_size_changed = true;
        self.pending_structural_change = false;
        self.pending_full_rebuild = true;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_cold_solve_keep_caches(
        &mut self,
        tree: &DomTree,
        fonts: &crate::text::FontBook,
        viewport: (f32, f32),
        image_cache: &crate::image::PersistentImageCache,
        decode_mode: crate::layout_solve::ImageDecodeMode,
        network_bytes: Option<&std::collections::HashMap<String, std::sync::Arc<Vec<u8>>>>,
        base_url: Option<&str>,
        root_id: Option<NodeId>,
    ) {
        // Drop previous `SolvedGeometry` BEFORE `layout_solve_rooted_core` so
        // its warm `FlowTree` chunks & cache buffer recycle straight into the
        // new pass without triggering `madvise` or doubling peak RSS.
        drop(self.solved.take());
        let (solved, vp, dom_of) = crate::layout_solve::layout_solve_rooted_core(
            tree,
            self.style_tree.styles(),
            fonts,
            viewport.0,
            viewport.1,
            network_bytes,
            base_url,
            root_id,
            Some(image_cache),
            decode_mode,
            true,
        );
        self.dom_to_taffy = dom_of;
        self.collect_cache.clear();
        self.last_can_incremental_solve = solved.icb_node.is_some() && !solved.floats_continued;
        self.last_vp_scrollbar = vp;
        self.solved = Some(solved);
        let paint_dirty_set: FxHashSet<NodeId> = self.pending_dirty_paint.iter().copied().collect();
        let removed = self.pending_removed.clone();
        self.collect_into_output(
            tree,
            fonts,
            viewport.0,
            None,
            &paint_dirty_set,
            &removed,
            &[],
            None,
            false,
        );
    }
}
