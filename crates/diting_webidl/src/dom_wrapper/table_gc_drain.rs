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

/// Pre-drain any ready `pending_gc` roots into `DomTree`'s free list and
/// `DomNodeBufPool` BEFORE `fast_html_parse` runs so recently-GC'd detached
/// subtrees replenish `str_32`/`str_64`/`attrs_2`/`attrs_3` before allocation.
#[inline]
pub(crate) fn pre_drain_gc_for_html_parse(st: &crate::realm_state::WebidlRealmState) {
    let should_drain = {
        let Ok(tbl) = st.dom_wrappers.try_borrow() else {
            return;
        };
        if tbl.gc_defer_depth.get() > 0 {
            return;
        }
        tbl.has_pending_gc() || crate::webidl::canvas::canvas2d_raster::has_dead_c2d_ids()
    };
    if !should_drain {
        return;
    }
    let dom_ok = {
        let Ok(dom_g) = st.dom_tree.try_borrow() else {
            return;
        };
        if let Some(dom) = dom_g.as_ref() {
            dom.enable_node_buf_pool();
            true
        } else {
            false
        }
    };
    if !dom_ok || st.dom_core.try_borrow().is_err() {
        return;
    }
    let _ = super::drain_pending_gc_for_state(st);
}

#[inline(always)]
fn bit_is_live(live_bits: &[u64], live_words: usize, raw: i32) -> bool {
    if raw < 0 {
        return true;
    }
    let idx = (raw as usize) & 0x00FF_FFFF;
    let w = idx >> 6;
    w < live_words && (unsafe { *live_bits.get_unchecked(w) } & (1u64 << (idx & 63))) != 0
}

/// Immediately unlink and recycle direct children of `target` whose entire
/// subtrees have ZERO live JS wrappers BEFORE `fast_html_parse` runs, feeding
/// their `NodeId` slots and `String`/`Vec<Attribute>` buffers directly into
/// `DomTree`'s `DomNodeBufPool` with zero `pending_gc` / `mi_free` / `mi_malloc`
/// round-trip.
///
/// Returns `true` iff ALL direct children of `target` were unlinked and freed
/// (allowing `try_fast_replace_fragment_into_with_old_summary` to run with
/// `had_old_children = false`).
pub(crate) fn try_reclaim_wrapperless_children_before_parse(
    dom: &diting_dom::DomTree,
    target: diting_dom::NodeId,
    detached_roots: &mut Vec<i32>,
    old_style_summary: &mut Option<(usize, usize, bool)>,
) -> bool {
    let Some(st_ptr) = crate::dom_wrapper::table::gc_epochs::active_html_pool_state(dom.tree_id())
    else {
        return false;
    };
    // SAFETY: `active_html_pool_state` is only installed by an active `PooledV8Str`
    // (or test guard) whose `IsolateFastPtrs` is alive on the current stack frame.
    let st = unsafe { &*st_ptr };

    // First, if GC ran between string read and here (or caller bypassed PooledV8Str),
    // pre-drain ready pending GC roots into DomTree's pool before inspecting children.
    let need_pre_drain = {
        let Ok(tbl) = st.dom_wrappers.try_borrow() else {
            return false;
        };
        if tbl.gc_defer_depth.get() > 0 {
            return false;
        }
        tbl.has_pending_gc()
    };
    if need_pre_drain {
        dom.enable_node_buf_pool();
        let _ = super::drain_pending_gc_for_state(st);
    }

    if detached_roots.is_empty() {
        return false;
    }

    let (wrapperless, kept) = {
        let Ok(tbl) = st.dom_wrappers.try_borrow() else {
            return false;
        };
        if !tbl.overflow.is_empty() || tbl.creation_realms.has_any_tracked_nodes_or_attrs() {
            return false;
        }
        let view = dom.read_view();
        if view.has_shadow_roots() || view.has_template_hosts() {
            return false;
        }
        let doc_nid = view.document().raw() as i32;
        let nodes = view.raw_nodes_slice();
        let nodes_ptr = nodes.as_ptr();
        let nodes_len = nodes.len();
        let live_bits = tbl.live_bits.as_slice();
        let live_words = live_bits.len();
        let single_if = tbl.single_iframe_root;
        let single_doc = tbl.single_doc_root;
        let has_child_iframes = tbl.has_child_iframes;

        let mut wrapperless: Vec<diting_dom::NodeId> = Vec::with_capacity(detached_roots.len());
        let mut kept: Vec<i32> = Vec::new();
        let mut stack_inline = [std::mem::MaybeUninit::<diting_dom::NodeId>::uninit(); 32];
        let mut stack_overflow: Vec<diting_dom::NodeId> = Vec::new();

        for &raw in detached_roots.iter() {
            let is_special_root = raw < 0
                || raw == doc_nid
                || (single_if >= 0 && raw == single_if)
                || (single_if == -2 && tbl.iframe_roots.contains(&raw))
                || (single_doc >= 0 && raw == single_doc)
                || (single_doc == -2 && tbl.doc_root_nids.contains(&raw));
            if is_special_root || bit_is_live(live_bits, live_words, raw) {
                kept.push(raw);
                continue;
            }
            let rid = diting_dom::NodeId::new(raw as u32);
            let r_idx = rid.index();
            if r_idx >= nodes_len {
                kept.push(raw);
                continue;
            }
            // SAFETY: `r_idx < nodes_len == nodes.len()`.
            let Some(rnode) = (unsafe { &*nodes_ptr.add(r_idx) }).as_ref() else {
                kept.push(raw);
                continue;
            };
            if has_child_iframes
                && let diting_dom::NodeData::Element { name, .. } = &rnode.data
                && name.local == diting_dom::diting_html5ever::local_name!("iframe")
            {
                kept.push(raw);
                continue;
            }
            let Some(first_child) = rnode.first_child else {
                // O(1) leaf fast path (e.g. unwrapped whitespace Text / empty elements).
                wrapperless.push(rid);
                continue;
            };
            // DFS descendants; abort immediately on first wrapped/special node.
            let mut has_live = false;
            let mut sp = 0usize;
            stack_overflow.clear();
            let mut cur = first_child;
            let mut steps = 0usize;
            loop {
                steps += 1;
                if steps > nodes_len {
                    has_live = true;
                    break;
                }
                let c_raw = cur.raw() as i32;
                let c_special = c_raw == doc_nid
                    || (single_if >= 0 && c_raw == single_if)
                    || (single_if == -2 && tbl.iframe_roots.contains(&c_raw))
                    || (single_doc >= 0 && c_raw == single_doc)
                    || (single_doc == -2 && tbl.doc_root_nids.contains(&c_raw));
                if c_special || bit_is_live(live_bits, live_words, c_raw) {
                    has_live = true;
                    break;
                }
                let c_idx = cur.index();
                if c_idx >= nodes_len {
                    has_live = true;
                    break;
                }
                // SAFETY: `c_idx < nodes_len == nodes.len()`.
                let Some(cnode) = (unsafe { &*nodes_ptr.add(c_idx) }).as_ref() else {
                    has_live = true;
                    break;
                };
                if has_child_iframes
                    && let diting_dom::NodeData::Element { name, .. } = &cnode.data
                    && name.local == diting_dom::diting_html5ever::local_name!("iframe")
                {
                    has_live = true;
                    break;
                }
                if let Some(gc) = cnode.first_child
                    && gc != cur
                {
                    if let Some(sib) = cnode.next_sibling
                        && sib != cur
                    {
                        if sp < stack_inline.len() {
                            // SAFETY: `sp < stack_inline.len()`.
                            unsafe { stack_inline.get_unchecked_mut(sp) }.write(sib);
                            sp += 1;
                        } else {
                            stack_overflow.push(sib);
                        }
                    }
                    cur = gc;
                    continue;
                }
                if let Some(sib) = cnode.next_sibling
                    && sib != cur
                {
                    cur = sib;
                    continue;
                }
                if sp == stack_inline.len() && !stack_overflow.is_empty() {
                    cur = stack_overflow.pop().unwrap();
                } else if sp > 0 {
                    sp -= 1;
                    // SAFETY: `sp` only increments after `stack_inline[sp].write(sib)`.
                    cur = unsafe { stack_inline.get_unchecked(sp).assume_init() };
                } else {
                    break;
                }
            }
            if has_live {
                kept.push(raw);
            } else {
                wrapperless.push(rid);
            }
        }
        (wrapperless, kept)
    };

    if wrapperless.is_empty() {
        return false;
    }
    let all_removed = kept.is_empty();
    let Some(actual_all) = dom.unlink_children_subset_for_replace(
        target,
        &wrapperless,
        all_removed,
        *old_style_summary,
    ) else {
        return false;
    };
    dom.enable_node_buf_pool();
    let _ = super::finish_bulk_free_and_cleanup(st, dom, &wrapperless);
    *detached_roots = kept;
    if actual_all {
        *old_style_summary = Some((0, 0, false));
    }
    actual_all
}
