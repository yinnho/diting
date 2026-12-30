//! Extended incremental-solve helpers for removed reparented OOF subtrees and
//! rigid-translation external `static_pos` OOF updates.
//!
//! Kept in a sibling module of [`super`] so `incremental_solve.rs` stays well
//! under the 1,500-line production god-file cap.

use diting_css::Overflow;
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::prelude::{AlignContent, Display, Position, Size};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::flow_tree::FlowTree;
use crate::incremental_solve_helpers::{
    collect_taffy_subtree, composed_parent_of, find_oof_cb_dom, find_strict_ancestor_in,
    is_descendant_of_single, mark_taffy_ancestors, taffy_ancestor_matches,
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
