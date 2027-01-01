//! Specialized watch-batch GC drain helper split out of `table_gc.rs`.
//!
//! Hoists `dense` / `live_bits` slice invariants and specializes the common
//! unarmed (`!arm_w`) path so `drain_pending_gc_for_state_with_extra` avoids
//! per-node `dense_index`, `has_live_bit`, `dense.get`, `clear_live_bit`, and
//! `arm_weak_finalizer` branches when sweeping `UnarmedRootWatch` batches.

use std::collections::HashSet;
use std::rc::Rc;

use super::fast::{FxIntSet, ShadowHostCheck};
use super::{check_subtree_and_queue_free, dom_subtree_root_view};
use crate::dom_wrapper::table::gc_epochs::{
    DrainEpochPlan, WatchRequeueGuards, arm_weak_finalizer,
};
use crate::dom_wrapper::table::{DomWrapperTable, PendingGcQueue, UnarmedRootWatch, WrapperSlot};

/// Branch-minimal unarmed liveness check on hoisted `dense`/`live_bits` slices
/// when `overflow` is empty. Clears dead weak slots in place without arming.
#[inline(always)]
fn check_dense_live_fast(
    dense: &mut [Option<(i32, WrapperSlot)>],
    live_bits: &mut [u64],
    live_words: usize,
    nid: i32,
) -> bool {
    if nid < 0 {
        return false;
    }
    let idx = (nid as usize) & 0x00FF_FFFF;
    let w = idx >> 6;
    let bit = 1u64 << (idx & 63);
    if w >= live_words {
        return false;
    }
    // SAFETY: `w < live_words == live_bits.len()`.
    let word = unsafe { *live_bits.get_unchecked(w) };
    if (word & bit) == 0 {
        return false;
    }
    debug_assert!(idx < dense.len());
    // SAFETY: `live_bits` bits are only ever set for `idx < dense.len()`.
    let cell = unsafe { dense.get_unchecked_mut(idx) };
    let Some((stored_nid, slot)) = cell.as_ref() else {
        return false;
    };
    if *stored_nid != nid {
        return false;
    }
    match slot {
        WrapperSlot::Strong(_) => true,
        WrapperSlot::Weak(wk) | WrapperSlot::WeakArmed(wk) => {
            if wk.is_empty() {
                *cell = None;
                // SAFETY: `w < live_bits.len()`.
                unsafe {
                    *live_bits.get_unchecked_mut(w) &= !bit;
                }
                false
            } else {
                true
            }
        }
    }
}

/// Rare armed-upgrade variant used on Major GC #2 (`arm_w == true`) when
/// `overflow` is empty.
#[cold]
#[inline(never)]
fn check_dense_live_or_arm(
    dense: &mut [Option<(i32, WrapperSlot)>],
    live_bits: &mut [u64],
    live_words: usize,
    pg: &Rc<PendingGcQueue>,
    nid: i32,
) -> bool {
    if nid < 0 {
        return false;
    }
    let idx = (nid as usize) & 0x00FF_FFFF;
    let w = idx >> 6;
    let bit = 1u64 << (idx & 63);
    if w >= live_words {
        return false;
    }
    // SAFETY: `w < live_words == live_bits.len()`.
    let word = unsafe { *live_bits.get_unchecked(w) };
    if (word & bit) == 0 {
        return false;
    }
    debug_assert!(idx < dense.len());
    // SAFETY: `live_bits` bits are only ever set for `idx < dense.len()`.
    let cell = unsafe { dense.get_unchecked_mut(idx) };
    let Some((stored_nid, slot)) = cell.as_ref() else {
        return false;
    };
    if *stored_nid != nid {
        return false;
    }
    match slot {
        WrapperSlot::Strong(_) | WrapperSlot::WeakArmed(_) => {
            if let WrapperSlot::WeakArmed(wk) = slot
                && wk.is_empty()
            {
                *cell = None;
                // SAFETY: `w < live_bits.len()`.
                unsafe {
                    *live_bits.get_unchecked_mut(w) &= !bit;
                }
                return false;
            }
            true
        }
        WrapperSlot::Weak(wk) => {
            if wk.is_empty() {
                *cell = None;
                // SAFETY: `w < live_bits.len()`.
                unsafe {
                    *live_bits.get_unchecked_mut(w) &= !bit;
                }
                false
            } else {
                let armed = arm_weak_finalizer(pg, nid, wk);
                *cell = Some((nid, WrapperSlot::WeakArmed(armed)));
                true
            }
        }
    }
}

/// Collect all owned subtree NIDs of a newly proved-dead watched root into
/// `cr_buf` only when `creation_realms` has tracked node/attr overrides.
#[cold]
#[inline(never)]
fn collect_dead_watch_cr_nids(
    view: &diting_dom::DomReadView<'_>,
    root_id: diting_dom::NodeId,
    has_shadow: bool,
    has_tmpl: bool,
    shadow_check: ShadowHostCheck,
    cr_buf: &mut Vec<i32>,
) {
    let cap = view.node_slot_count().min(200_000);
    let mut steps = 0usize;
    let mut stack = vec![root_id];
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > cap {
            break;
        }
        cr_buf.push(cur.raw() as i32);
        let Some(node) = view.get(cur) else {
            continue;
        };
        if has_shadow
            && shadow_check.may_contain(cur)
            && let Some(sr) = view.shadow_root(cur)
        {
            stack.push(sr);
        }
        if has_tmpl
            && let diting_dom::NodeData::Element {
                template_contents: Some(tc),
                ..
            } = &node.data
        {
            stack.push(*tc);
        }
        let mut child = node.first_child;
        while let Some(cid) = child {
            stack.push(cid);
            child = view.get(cid).and_then(|c| c.next_sibling);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn drain_watches_batch(
    tbl: &mut DomWrapperTable,
    view: &diting_dom::DomReadView<'_>,
    pg: &Rc<PendingGcQueue>,
    watches: &[UnarmedRootWatch],
    watch_nids: &[i32],
    doc_nid: i32,
    has_shadow: bool,
    has_tmpl: bool,
    shadow_check: ShadowHostCheck,
    has_cr: bool,
    watch_fast_ok: bool,
    epochs_hooked: bool,
    cur_wrap_epoch: u64,
    cur_attach_epoch: u64,
    plan: DrainEpochPlan,
    mo_pinned: Option<&HashSet<i32>>,
    checked_roots: &mut FxIntSet,
    roots_to_free: &mut Vec<diting_dom::NodeId>,
    first_non_leaf_idx: &mut Option<usize>,
    cr_buf: &mut Vec<i32>,
    deferred_mo: &mut Vec<i32>,
    requeue_unarmed: &mut Vec<i32>,
    requeue_major1: &mut Vec<i32>,
) {
    let mut watch_requeue = WatchRequeueGuards::new(pg);
    let fast_dense = watch_fast_ok && tbl.overflow.is_empty();
    let single_if = tbl.single_iframe_root;
    let wn_total = watch_nids.len();

    if fast_dense {
        let sdoc = tbl.single_doc_root;
        let mut doc_roots_to_remove: Vec<i32> = Vec::new();
        let mut mismatch_watches: Vec<(usize, u8, bool)> = Vec::new();
        {
            let d = &mut *tbl;
            let dense = d.dense.as_mut_slice();
            let live_bits = d.live_bits.as_mut_slice();
            let live_words = live_bits.len();
            let iframe_roots = &d.iframe_roots;

            for (w_idx, w) in watches.iter().enumerate() {
                let is_if_root = if single_if >= 0 {
                    w.root == single_if
                } else {
                    single_if == -2 && iframe_roots.contains(&w.root)
                };
                if w.root < 0 || w.root == doc_nid || is_if_root {
                    continue;
                }
                let root_id = diting_dom::NodeId::new(w.root as u32);
                let start = w.start as usize;
                let end = start.saturating_add(w.len as usize).min(wn_total);
                let Some(root_node) = view.get(root_id) else {
                    let _ = check_dense_live_fast(dense, live_bits, live_words, w.root);
                    if start < end {
                        for &wnid in &watch_nids[start..end] {
                            let _ = check_dense_live_fast(dense, live_bits, live_words, wnid);
                        }
                    }
                    checked_roots.insert(w.root);
                    continue;
                };
                let is_frag_or_doc = matches!(
                    root_node.data,
                    diting_dom::NodeData::DocumentFragment | diting_dom::NodeData::Document
                );
                if root_node.parent.is_some()
                    || (is_frag_or_doc
                        && ((has_shadow && view.shadow_host(root_id).is_some())
                            || (has_tmpl && view.template_host(root_id).is_some())))
                {
                    continue;
                }
                if !checked_roots.insert(w.root) {
                    continue;
                }
                let has_children = root_node.first_child.is_some();
                let next_major_age = w.major_age.saturating_add(plan.major_delta);
                let arm_w = !epochs_hooked || next_major_age >= 2;
                if w.wrap_epoch != cur_wrap_epoch || w.attach_epoch != cur_attach_epoch {
                    mismatch_watches.push((w_idx, next_major_age, has_children));
                    continue;
                }
                let root_live = if arm_w {
                    check_dense_live_or_arm(dense, live_bits, live_words, pg, w.root)
                } else {
                    check_dense_live_fast(dense, live_bits, live_words, w.root)
                };
                if root_live {
                    if !arm_w {
                        watch_requeue.push(
                            w.root,
                            &watch_nids[start..end],
                            w.wrap_epoch,
                            w.attach_epoch,
                            w.scav_age,
                            next_major_age,
                            plan.on_scavenge,
                        );
                    }
                    continue;
                }
                let mut any_live = false;
                if start < end {
                    for (off, &wnid) in watch_nids[start..end].iter().enumerate() {
                        if check_dense_live_fast(dense, live_bits, live_words, wnid) {
                            let wn_root = if !has_tmpl {
                                view.root_of_fast(diting_dom::NodeId::new(wnid as u32))
                                    .raw() as i32
                            } else {
                                dom_subtree_root_view(view, wnid, has_shadow, has_tmpl)
                            };
                            if wn_root == w.root {
                                if arm_w {
                                    let _ = check_dense_live_or_arm(
                                        dense, live_bits, live_words, pg, wnid,
                                    );
                                } else {
                                    watch_requeue.push(
                                        w.root,
                                        &watch_nids[start + off..end],
                                        w.wrap_epoch,
                                        w.attach_epoch,
                                        w.scav_age,
                                        next_major_age,
                                        plan.on_scavenge,
                                    );
                                }
                                any_live = true;
                                break;
                            }
                        }
                    }
                }
                if !any_live {
                    if sdoc == w.root || sdoc == -2 {
                        doc_roots_to_remove.push(w.root);
                    }
                    if has_cr {
                        collect_dead_watch_cr_nids(
                            view,
                            root_id,
                            has_shadow,
                            has_tmpl,
                            shadow_check,
                            cr_buf,
                        );
                    }
                    if has_children && first_non_leaf_idx.is_none() {
                        *first_non_leaf_idx = Some(roots_to_free.len());
                    }
                    roots_to_free.push(root_id);
                }
            }
        }
        for r in doc_roots_to_remove {
            tbl.remove_doc_root_nid(r);
        }
        for (w_idx, next_major_age, has_children) in mismatch_watches {
            let w = &watches[w_idx];
            let arm_w = !epochs_hooked || next_major_age >= 2;
            let before = roots_to_free.len();
            let handled = check_subtree_and_queue_free(
                tbl,
                view,
                w.root,
                mo_pinned,
                has_shadow,
                has_tmpl,
                shadow_check,
                arm_w,
                has_cr,
                cr_buf,
                roots_to_free,
                deferred_mo,
            );
            if has_children && first_non_leaf_idx.is_none() && roots_to_free.len() > before {
                *first_non_leaf_idx = Some(before);
            }
            if !handled && !arm_w {
                if next_major_age >= 1 {
                    requeue_major1.push(w.root);
                } else {
                    requeue_unarmed.push(w.root);
                }
            }
        }
        watch_requeue.finish();
        return;
    }

    for w in watches {
        let is_if_root = if single_if >= 0 {
            w.root == single_if
        } else {
            single_if == -2 && tbl.iframe_roots.contains(&w.root)
        };
        if w.root < 0 || w.root == doc_nid || is_if_root {
            continue;
        }
        let root_id = diting_dom::NodeId::new(w.root as u32);
        let start = w.start as usize;
        let end = start.saturating_add(w.len as usize).min(wn_total);
        let Some(root_node) = view.get(root_id) else {
            tbl.clear_dead_weak(w.root);
            if start < end {
                for &wnid in &watch_nids[start..end] {
                    tbl.clear_dead_weak(wnid);
                }
            }
            checked_roots.insert(w.root);
            continue;
        };
        let is_frag_or_doc = matches!(
            root_node.data,
            diting_dom::NodeData::DocumentFragment | diting_dom::NodeData::Document
        );
        if root_node.parent.is_some()
            || (is_frag_or_doc
                && ((has_shadow && view.shadow_host(root_id).is_some())
                    || (has_tmpl && view.template_host(root_id).is_some())))
        {
            continue;
        }
        if !checked_roots.insert(w.root) {
            continue;
        }
        let has_children = root_node.first_child.is_some();
        let next_major_age = w.major_age.saturating_add(plan.major_delta);
        let arm_w = !epochs_hooked || next_major_age >= 2;
        if watch_fast_ok && w.wrap_epoch == cur_wrap_epoch && w.attach_epoch == cur_attach_epoch {
            if tbl.is_live_or_arm(w.root, arm_w) {
                if !arm_w {
                    watch_requeue.push(
                        w.root,
                        &watch_nids[start..end],
                        w.wrap_epoch,
                        w.attach_epoch,
                        w.scav_age,
                        next_major_age,
                        plan.on_scavenge,
                    );
                }
                continue;
            }
            let mut any_live = false;
            if start < end {
                for (off, &wnid) in watch_nids[start..end].iter().enumerate() {
                    if tbl.is_live_or_arm(wnid, false) {
                        let wn_root = if !has_tmpl {
                            view.root_of_fast(diting_dom::NodeId::new(wnid as u32))
                                .raw() as i32
                        } else {
                            dom_subtree_root_view(view, wnid, has_shadow, has_tmpl)
                        };
                        if wn_root == w.root {
                            if arm_w {
                                let _ = tbl.is_live_or_arm(wnid, true);
                            } else {
                                watch_requeue.push(
                                    w.root,
                                    &watch_nids[start + off..end],
                                    w.wrap_epoch,
                                    w.attach_epoch,
                                    w.scav_age,
                                    next_major_age,
                                    plan.on_scavenge,
                                );
                            }
                            any_live = true;
                            break;
                        }
                    }
                }
            }
            if !any_live {
                tbl.remove_doc_root_nid(w.root);
                if has_cr {
                    collect_dead_watch_cr_nids(
                        view,
                        root_id,
                        has_shadow,
                        has_tmpl,
                        shadow_check,
                        cr_buf,
                    );
                }
                if has_children && first_non_leaf_idx.is_none() {
                    *first_non_leaf_idx = Some(roots_to_free.len());
                }
                roots_to_free.push(root_id);
            }
            continue;
        }
        let before = roots_to_free.len();
        let handled = check_subtree_and_queue_free(
            tbl,
            view,
            w.root,
            mo_pinned,
            has_shadow,
            has_tmpl,
            shadow_check,
            arm_w,
            has_cr,
            cr_buf,
            roots_to_free,
            deferred_mo,
        );
        if has_children && first_non_leaf_idx.is_none() && roots_to_free.len() > before {
            *first_non_leaf_idx = Some(before);
        }
        if !handled && !arm_w {
            if next_major_age >= 1 {
                requeue_major1.push(w.root);
            } else {
                requeue_unarmed.push(w.root);
            }
        }
    }
    watch_requeue.finish();
}
