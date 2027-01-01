//! Tier 1B (in-place style-only OOF re-position) and Tier 2 (isolated OOF
//! subtree rebuild + in-place solve) executors for Blink LayoutNG-style
//! Out-Of-Flow `SimplifiedLayout`.
//!
//! Companion module to [`super::oof_simplified`].

use std::rc::Rc;
use std::sync::Arc;

use diting_css::ContainerType;
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::style::Position;
use rustc_hash::{FxHashMap, FxHashSet};

use super::oof_simplified::{
    OofTarget, build_simple_oof_taffy_style, is_oof_pos, oof_text_children_match_style,
    viewport_scrollbar_safe_for_oof,
};
use crate::Rect;
use crate::element_build::build_element_with_flags;
use crate::incremental_solve::PersistentLayoutSession;
use crate::incremental_solve_helpers::{
    ImgHydrateCtx, collect_taffy_subtree, find_oof_cb_dom, has_definite_oof_insets,
    hydrate_subtree_imgs, is_descendant_of_single, mark_taffy_ancestors,
    purge_taffy_subtree_side_maps, validate_and_collect_splice_doms,
};
use crate::layout_solve::{SolvedGeometry, compute_baseline_shifts};
use crate::style_tree::SharedStyleMap;
use crate::table::TableBuildMeta;
use crate::text::FontBook;
use crate::text_src;

pub(super) struct Tier1BPlan {
    tnid: diting_taffy::tree::NodeId,
    cb_tnid: diting_taffy::tree::NodeId,
    child_idx: usize,
    new_style: diting_taffy::Style,
    old_rect: Option<Rect>,
    sub_doms: Vec<NodeId>,
}

type DeltaTextSrc = Rc<FxHashMap<diting_taffy::tree::NodeId, Arc<[(NodeId, i32, u32)]>>>;

struct Tier2Stage {
    o_dom: NodeId,
    old_tnid: diting_taffy::tree::NodeId,
    new_tnid: diting_taffy::tree::NodeId,
    cb_tnid: diting_taffy::tree::NodeId,
    child_idx: usize,
    old_rect: Option<Rect>,
    subtree_doms: Vec<NodeId>,
    sub_node_map: FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    sub_flattened: FxHashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    sub_run_wrappers: FxHashSet<diting_taffy::tree::NodeId>,
    sub_has_any_table: bool,
    sub_collapsed_edges: FxHashMap<NodeId, [bool; 4]>,
    delta_src: DeltaTextSrc,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn try_plan_tier1b(
    tree: &DomTree,
    styles: &SharedStyleMap,
    fonts: &FontBook,
    solved: &SolvedGeometry,
    targets: &[OofTarget],
    icb_node: diting_taffy::tree::NodeId,
    root_id: NodeId,
    viewport: (f32, f32),
    last_vp_sb: diting_css::UsedScrollbar,
    prev_rects: &FxHashMap<NodeId, Rect>,
) -> Option<Vec<Tier1BPlan>> {
    let mut plans = Vec::with_capacity(targets.len());
    for tgt in targets {
        let st = styles.get(&tgt.o_dom)?;
        let new_ts = build_simple_oof_taffy_style(tree, styles, tgt.o_dom, st)?;
        let old_ts = solved.taffy_tree.style(tgt.old_tnid).ok()?;
        if old_ts.position != Position::Absolute
            || new_ts.position != Position::Absolute
            || old_ts.display != new_ts.display
            || old_ts.flex_direction != new_ts.flex_direction
        {
            return None;
        }
        if !oof_text_children_match_style(tree, styles, fonts, solved, tgt.o_dom, tgt.old_tnid, st)
        {
            return None;
        }
        // When `o` has children, restrict Tier 1B to pure inset changes
        // (any non-inset style change falls into Tier 2).
        if !solved.taffy_tree.children_slice(tgt.old_tnid).is_empty() {
            let mut probe_ts = old_ts.clone();
            probe_ts.inset = new_ts.inset;
            if probe_ts != new_ts {
                return None;
            }
        }
        if !solved
            .taffy_tree
            .can_solve_oof_child_in_place(tgt.cb_tnid, icb_node, tgt.old_tnid)
        {
            return None;
        }
        let old_rect = prev_rects.get(&tgt.o_dom).copied();
        if !viewport_scrollbar_safe_for_oof(
            tree, styles, root_id, viewport, last_vp_sb, old_rect, None,
        ) {
            return None;
        }
        let sub_doms: Vec<NodeId> = collect_taffy_subtree(&solved.taffy_tree, tgt.old_tnid)
            .into_iter()
            .filter_map(|t| solved.node_map.get(&t).copied())
            .collect();
        plans.push(Tier1BPlan {
            tnid: tgt.old_tnid,
            cb_tnid: tgt.cb_tnid,
            child_idx: tgt.child_idx,
            new_style: new_ts,
            old_rect,
            sub_doms,
        });
    }
    Some(plans)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_tier1b(
    sess: &mut PersistentLayoutSession,
    tree: &DomTree,
    fonts: &FontBook,
    viewport: (f32, f32),
    plans: Vec<Tier1BPlan>,
    svg_visual_roots: &[NodeId],
    icb_node: diting_taffy::tree::NodeId,
    root_id: NodeId,
) -> Option<bool> {
    let mut shows: Vec<(
        diting_taffy::tree::NodeId,
        diting_taffy::tree::NodeId,
        usize,
    )> = Vec::with_capacity(plans.len());
    let mut dirty_taffy: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
    let solved_mut = sess.solved.as_mut()?;

    for p in &plans {
        solved_mut
            .taffy_tree
            .update_oof_style_preserving_caches(p.tnid, p.new_style.clone())
            .ok()?;
        shows.push((p.cb_tnid, p.tnid, p.child_idx));
    }

    crate::float_lines::reset();
    let ok = solved_mut
        .taffy_tree
        .compute_oof_children_in_place_with_block_measure(
            icb_node,
            viewport.0,
            &shows,
            |inputs, id, ctx, style, block| {
                crate::float_lines::measure_node(fonts, inputs, id, ctx, style, block)
            },
        )
        .ok()?;
    if !ok {
        for &(cb_tnid, _, _) in &shows {
            let _ = solved_mut.taffy_tree.mark_dirty_node(cb_tnid);
            solved_mut.taffy_tree.invalidate_round_subtree(cb_tnid);
        }
        let available = diting_taffy::prelude::Size {
            width: diting_taffy::prelude::AvailableSpace::Definite(viewport.0),
            height: diting_taffy::prelude::AvailableSpace::MaxContent,
        };
        crate::float_lines::reset();
        crate::solve_fixup::re_solve_taffy(&mut solved_mut.taffy_tree, fonts, icb_node, available)
            .ok()?;
    }
    let delta_fl = crate::float_lines::take_slots();
    if !delta_fl.is_empty() {
        let fl = Rc::make_mut(&mut solved_mut.float_lines);
        for (&t, slots) in delta_fl.iter() {
            fl.insert(t, slots.clone());
        }
    }

    for p in &plans {
        mark_taffy_ancestors(&solved_mut.taffy_tree, p.tnid, &mut dirty_taffy);
        sess.last_override_dirty_doms.extend_from_slice(&p.sub_doms);
    }

    let paint_dirty_set: FxHashSet<NodeId> = sess.pending_dirty_paint.iter().copied().collect();
    crate::incremental_solve_helpers::mark_paint_dirty_taffy(
        tree,
        solved_mut,
        &sess.dom_to_taffy,
        &paint_dirty_set,
        &mut dirty_taffy,
        Some(&mut sess.last_override_dirty_doms),
        true,
    );
    sess.last_size_changed = false;
    sess.collect_into_output(
        tree,
        fonts,
        viewport.0,
        Some(&dirty_taffy),
        &paint_dirty_set,
        &[],
        &[],
        Some(&[]),
        true,
    );

    // Post-check viewport scrollbar against new rects.
    let styles = sess.style_tree.styles();
    for p in &plans {
        let new_r = p
            .sub_doms
            .first()
            .and_then(|d| sess.output.rects.get(d).copied());
        if !viewport_scrollbar_safe_for_oof(
            tree,
            styles,
            root_id,
            viewport,
            sess.last_vp_scrollbar,
            p.old_rect,
            new_r,
        ) {
            return None;
        }
    }
    for &svg_root in svg_visual_roots {
        if let Some(&r) = sess.output.rects.get(&svg_root)
            && (r.width > 0.0 || r.height > 0.0)
        {
            sess.output.dirty_visual_rects.push(r);
        }
    }
    #[cfg(test)]
    {
        sess.last_oof_simplified_tier = 2;
    }
    Some(true)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_tier2(
    sess: &mut PersistentLayoutSession,
    tree: &DomTree,
    fonts: &FontBook,
    viewport: (f32, f32),
    img_ctx: ImgHydrateCtx<'_>,
    targets: &[OofTarget],
    pending_removed: &[NodeId],
    svg_visual_roots: &[NodeId],
    icb_node: diting_taffy::tree::NodeId,
    root_id: NodeId,
) -> Option<bool> {
    let styles = sess.style_tree.styles();
    let solved_ref = sess.solved.as_ref()?;
    let mut validated_doms: Vec<Vec<NodeId>> = Vec::with_capacity(targets.len());
    for tgt in targets {
        let mut subtree_doms = Vec::new();
        let mut oof_swaps = Vec::new();
        if !validate_and_collect_splice_doms(
            tree,
            styles,
            solved_ref,
            &sess.dom_to_taffy,
            icb_node,
            Some(tgt.old_tnid),
            tgt.o_dom,
            root_id,
            &mut subtree_doms,
            &mut oof_swaps,
        ) {
            return None;
        }
        // Reject escaping nested OOF swaps or `@container` queries inside `o`.
        if !oof_swaps.is_empty()
            || subtree_doms.iter().any(|d| {
                styles
                    .get(d)
                    .is_some_and(|s| s.container_type != ContainerType::Normal)
            })
        {
            return None;
        }
        validated_doms.push(subtree_doms);
    }

    // Stage all newly built OOF subtrees BEFORE mutating `cb_tnid` so any
    // bailout leaves the persistent `FlowTree` 100% pristine.
    let mut stages: Vec<Tier2Stage> = Vec::with_capacity(targets.len());
    let mut build_ok = true;
    {
        let solved_mut = sess.solved.as_mut()?;
        for (tgt, subtree_doms) in targets.iter().zip(validated_doms) {
            text_src::reset();
            let mut sub_node_map: FxHashMap<diting_taffy::tree::NodeId, NodeId> =
                FxHashMap::default();
            let mut sub_flattened: FxHashMap<NodeId, Vec<diting_taffy::tree::NodeId>> =
                FxHashMap::default();
            let mut sub_run_wrappers: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
            let mut sub_table_meta = TableBuildMeta::default();

            let sub_has_floats = subtree_doms
                .iter()
                .any(|d| styles.get(d).is_some_and(|s| s.float_side.is_some()));
            let sub_has_table = subtree_doms.iter().any(|&d| {
                styles
                    .get(&d)
                    .is_some_and(|s| s.display == Some(diting_css::Display::Table))
                    || tree
                        .with_node(d, |n| {
                            n.as_element().is_some_and(|e| e.local.as_str() == "table")
                        })
                        .unwrap_or(false)
            });
            let clean_round_snap =
                sub_has_table.then(|| solved_mut.taffy_tree.snapshot_clean_round_flags());
            hydrate_subtree_imgs(tree, &subtree_doms, viewport.0, img_ctx, solved_mut);
            let build_res = build_element_with_flags(
                tree,
                tgt.o_dom,
                styles,
                &solved_mut.images,
                fonts,
                &mut solved_mut.taffy_tree,
                &mut sub_node_map,
                &mut sub_flattened,
                &mut sub_run_wrappers,
                &mut sub_table_meta,
                sub_has_floats,
            );
            if let Some((cn, cw)) = clean_round_snap {
                solved_mut.taffy_tree.restore_clean_round_flags(&cn, &cw);
            }
            let Some(new_tnid) = build_res else {
                build_ok = false;
                break;
            };
            let delta_src = text_src::take();
            if !sub_table_meta.span_jobs.is_empty()
                || !solved_mut.taffy_tree.can_solve_oof_child_in_place(
                    tgt.cb_tnid,
                    icb_node,
                    new_tnid,
                )
            {
                solved_mut.taffy_tree.recycle_detached_oof_subtree(new_tnid);
                build_ok = false;
                break;
            }
            // Reject if any inner descendant needs static_pos harvesting or
            // escapes `o_dom` to an outer containing block.
            let has_escaping_inner_oof = sub_node_map.values().any(|&d| {
                d != tgt.o_dom
                    && styles.get(&d).is_some_and(|s| {
                        is_oof_pos(s)
                            && (!has_definite_oof_insets(s)
                                || find_oof_cb_dom(tree, styles, d, root_id).is_none_or(|cb| {
                                    cb != tgt.o_dom
                                        && !is_descendant_of_single(tree, cb, tgt.o_dom, root_id)
                                }))
                    })
            });
            if has_escaping_inner_oof {
                solved_mut.taffy_tree.recycle_detached_oof_subtree(new_tnid);
                build_ok = false;
                break;
            }
            stages.push(Tier2Stage {
                o_dom: tgt.o_dom,
                old_tnid: tgt.old_tnid,
                new_tnid,
                cb_tnid: tgt.cb_tnid,
                child_idx: tgt.child_idx,
                old_rect: sess.output.rects.get(&tgt.o_dom).copied(),
                subtree_doms,
                sub_node_map,
                sub_flattened,
                sub_run_wrappers,
                sub_has_any_table: sub_table_meta.has_any_table,
                sub_collapsed_edges: sub_table_meta.collapsed_edges,
                delta_src,
            });
        }
        if !build_ok {
            for stg in stages {
                solved_mut
                    .taffy_tree
                    .recycle_detached_oof_subtree(stg.new_tnid);
            }
            return None;
        }
    }

    // Commit staged OOF swaps in place without touching ancestor Taffy caches.
    let solved_mut = sess.solved.as_mut()?;
    let mut dirty_taffy: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
    let mut local_node_map: FxHashMap<diting_taffy::tree::NodeId, NodeId> = FxHashMap::default();
    let mut stale_cands: Vec<NodeId> = Vec::new();
    let mut newly_flattened: Vec<NodeId> = Vec::new();
    let mut affected_wrappers: FxHashSet<diting_taffy::tree::NodeId> = FxHashSet::default();
    let mut in_place_shows: Vec<(
        diting_taffy::tree::NodeId,
        diting_taffy::tree::NodeId,
        usize,
    )> = Vec::with_capacity(stages.len());
    let mut post_checks: Vec<(NodeId, Option<Rect>)> = Vec::with_capacity(stages.len());

    for stg in stages {
        solved_mut
            .taffy_tree
            .replace_oof_child_preserving_caches(
                stg.cb_tnid,
                stg.child_idx,
                stg.old_tnid,
                stg.new_tnid,
            )
            .ok()?;
        purge_taffy_subtree_side_maps(
            solved_mut,
            &mut sess.dom_to_taffy,
            &mut sess.collect_cache,
            &mut stale_cands,
            stg.old_tnid,
        );
        let (hf, hs, hc) = (
            !solved_mut.flattened.is_empty(),
            !solved_mut.static_pos.is_empty(),
            !solved_mut.collapsed_edges.is_empty(),
        );
        for dom_k in stg.subtree_doms {
            stale_cands.push(dom_k);
            if hf && let Some(k) = solved_mut.flattened.remove(&dom_k) {
                sess.collect_cache.unregister_flattened(dom_k, &k);
            }
            if hs {
                solved_mut.static_pos.remove(&dom_k);
            }
            if hc {
                solved_mut.collapsed_edges.remove(&dom_k);
            }
        }
        solved_mut.has_any_table |= stg.sub_has_any_table;
        solved_mut.collapsed_edges.extend(stg.sub_collapsed_edges);
        solved_mut
            .taffy_tree
            .recycle_detached_oof_subtree(stg.old_tnid);

        for (t, d) in stg.sub_node_map {
            solved_mut.node_map.insert(t, d);
            sess.dom_to_taffy.insert(d, t);
            local_node_map.insert(t, d);
        }
        for (dom, kids) in stg.sub_flattened {
            newly_flattened.push(dom);
            sess.collect_cache.register_flattened(dom, &kids);
            solved_mut.flattened.insert(dom, kids);
        }
        affected_wrappers.extend(stg.sub_run_wrappers.iter().copied());
        solved_mut.run_wrappers.extend(stg.sub_run_wrappers);
        if !stg.delta_src.is_empty() {
            let old_text_src = Rc::make_mut(&mut solved_mut.text_src);
            for (&t, segs) in stg.delta_src.iter() {
                old_text_src.insert(t, Arc::clone(segs));
            }
        }
        mark_taffy_ancestors(&solved_mut.taffy_tree, stg.new_tnid, &mut dirty_taffy);
        in_place_shows.push((stg.cb_tnid, stg.new_tnid, stg.child_idx));
        post_checks.push((stg.o_dom, stg.old_rect));
    }
    for &rm in pending_removed {
        stale_cands.push(rm);
        if let Some(old_kids) = solved_mut.flattened.remove(&rm) {
            sess.collect_cache.unregister_flattened(rm, &old_kids);
        }
        solved_mut.static_pos.remove(&rm);
        solved_mut.collapsed_edges.remove(&rm);
    }

    // Reparent any strictly-contained inner OOFs inside the rebuilt OOF subtrees.
    let reparent_roots: Vec<NodeId> = targets.iter().map(|t| t.o_dom).collect();
    let did_reparent = crate::solve_fixup::reparent_out_of_flow_subset(
        tree,
        styles,
        &mut solved_mut.taffy_tree,
        &solved_mut.node_map,
        &local_node_map,
        Some(&sess.dom_to_taffy),
        icb_node,
        &reparent_roots,
    );

    crate::float_lines::reset();
    let solved_in_place = !did_reparent
        && solved_mut
            .taffy_tree
            .compute_oof_children_in_place_with_block_measure(
                icb_node,
                viewport.0,
                &in_place_shows,
                |inputs, id, ctx, style, block| {
                    crate::float_lines::measure_node(fonts, inputs, id, ctx, style, block)
                },
            )
            .ok()?;
    if !solved_in_place {
        for &(cb_tnid, _, _) in &in_place_shows {
            let _ = solved_mut.taffy_tree.mark_dirty_node(cb_tnid);
            solved_mut.taffy_tree.invalidate_round_subtree(cb_tnid);
        }
        let available = diting_taffy::prelude::Size {
            width: diting_taffy::prelude::AvailableSpace::Definite(viewport.0),
            height: diting_taffy::prelude::AvailableSpace::MaxContent,
        };
        crate::float_lines::reset();
        crate::solve_fixup::re_solve_taffy(&mut solved_mut.taffy_tree, fonts, icb_node, available)
            .ok()?;
    }
    let delta_fl = crate::float_lines::take_slots();
    if !delta_fl.is_empty() {
        let fl = Rc::make_mut(&mut solved_mut.float_lines);
        for (&t, slots) in delta_fl.iter() {
            fl.insert(t, slots.clone());
        }
    }

    // Recompute baseline shifts strictly for affected inline run wrappers inside `o`.
    if solved_mut.run_wrappers.is_empty() {
        solved_mut.baseline_shifts.clear();
    } else if !affected_wrappers.is_empty() {
        let nested_wrappers: Vec<diting_taffy::tree::NodeId> = affected_wrappers
            .iter()
            .flat_map(|&w| solved_mut.taffy_tree.children_slice(w).iter().copied())
            .filter(|c| solved_mut.run_wrappers.contains(c))
            .collect();
        affected_wrappers.extend(nested_wrappers);
        for &w in &affected_wrappers {
            for &c in solved_mut.taffy_tree.children_slice(w) {
                solved_mut.baseline_shifts.remove(&c);
            }
        }
        let delta_shifts = compute_baseline_shifts(
            tree,
            &solved_mut.node_map,
            styles,
            &solved_mut.taffy_tree,
            &affected_wrappers,
            fonts,
        );
        solved_mut.baseline_shifts.extend(delta_shifts);
    }

    let paint_dirty_set: FxHashSet<NodeId> = sess.pending_dirty_paint.iter().copied().collect();
    crate::incremental_solve::ext::mark_ext_paint_dirty_and_collect_override_doms(
        solved_mut,
        &sess.dom_to_taffy,
        &local_node_map,
        &paint_dirty_set,
        &newly_flattened,
        &mut dirty_taffy,
        &mut sess.last_override_dirty_doms,
    );
    sess.last_override_removed_doms
        .extend_from_slice(pending_removed);
    sess.last_override_removed_doms
        .extend_from_slice(&stale_cands);
    sess.last_size_changed = false;
    sess.collect_into_output(
        tree,
        fonts,
        viewport.0,
        Some(&dirty_taffy),
        &paint_dirty_set,
        pending_removed,
        &newly_flattened,
        Some(&stale_cands),
        true,
    );

    let styles = sess.style_tree.styles();
    for (o_dom, old_r) in post_checks {
        let new_r = sess.output.rects.get(&o_dom).copied();
        if !viewport_scrollbar_safe_for_oof(
            tree,
            styles,
            root_id,
            viewport,
            sess.last_vp_scrollbar,
            old_r,
            new_r,
        ) {
            return None;
        }
    }
    for &svg_root in svg_visual_roots {
        if let Some(&r) = sess.output.rects.get(&svg_root)
            && (r.width > 0.0 || r.height > 0.0)
        {
            sess.output.dirty_visual_rects.push(r);
        }
    }
    #[cfg(test)]
    {
        sess.last_oof_simplified_tier = 3;
    }
    Some(true)
}
