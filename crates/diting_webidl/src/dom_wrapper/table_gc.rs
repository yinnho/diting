//! GC sweep & detached-wrapper demotion helpers for [`super::table::DomWrapperTable`].
//!
//! Split out of `dom_wrapper/table.rs` to keep `table.rs` well below the
//! 1,500-line cap while keeping all `RefCell` borrows strictly non-overlapping.

#[path = "table_gc_drain.rs"]
mod drain;
#[path = "table_gc_fast.rs"]
mod fast;
pub(crate) use drain::{
    pre_drain_gc_for_html_parse, try_reclaim_wrapperless_children_before_parse,
};
pub(super) use fast::{FxIntMap, HotIframeTmplCache, wrapper_insert_fast_with_root};
pub(crate) use fast::{FxIntSet, alloc_dom_node_from_template_ptr, resolve_fast_wrap_template};

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use v8::Local;

use super::table::gc_epochs::{PooledNodeIds, arm_weak_finalizer};
use super::table::iframe_fast::with_fast_realm_mut;
use super::table::{
    DENSE_SLOT_CAP, DomWrapperTable, PENDING_GC_AUTO_BATCH, PendingGcQueue, WrapperSlot,
    ensure_isolate_fast_ptrs_synced, with_fast_dom_tree, with_fast_realm, with_wrappers_ref,
    with_wrappers_ref_mut, wrapper_demote_nids, wrapper_promote_nids,
};
use crate::dom_direct::DirectDom;

#[inline]
fn push_pending_roots(pg: &PendingGcQueue, nids: &[i32], filter_live: Option<&DomWrapperTable>) {
    if let Ok(mut q) = pg.queue.try_borrow_mut() {
        let before = q.len();
        for &nid in nids {
            if nid >= 0 && filter_live.is_none_or(|t| !t.is_live_ref(nid)) {
                q.push(nid);
            }
        }
        if q.len() > before {
            pg.flag.set(true);
            if q.len() >= PENDING_GC_AUTO_BATCH {
                pg.auto_drain_ready.set(true);
            }
        }
    }
}

#[inline]
fn single_id_after_remove(set: &FxIntSet) -> i32 {
    match set.len() {
        0 => -1,
        1 => set.iter().next().copied().unwrap_or(-1),
        _ => -2,
    }
}

impl DomWrapperTable {
    #[inline]
    pub(super) fn insert_iframe_root(&mut self, nid: i32) {
        self.iframe_roots.insert(nid);
        self.iframe_root_realms.remove(&nid);
        self.hot_iframe_tmpls.get_mut().clear();
        self.single_iframe_root = if self.iframe_roots.len() == 1 {
            nid
        } else {
            -2
        };
    }

    #[inline]
    pub(super) fn remove_iframe_root(&mut self, nid: i32) {
        if self.iframe_roots.remove(&nid) {
            self.iframe_root_realms.remove(&nid);
            self.hot_iframe_tmpls.get_mut().clear();
            self.ev_proto_tmpls.get_mut().clear();
            self.single_iframe_root = single_id_after_remove(&self.iframe_roots);
        }
    }

    #[inline]
    pub(super) fn insert_doc_root_nid(&mut self, nid: i32) {
        self.doc_root_nids.insert(nid);
        self.single_doc_root = if self.doc_root_nids.len() == 1 {
            nid
        } else {
            -2
        };
    }

    #[inline]
    pub(super) fn remove_doc_root_nid(&mut self, nid: i32) {
        if self.single_doc_root == -1 || (self.single_doc_root >= 0 && self.single_doc_root != nid)
        {
            return;
        }
        if self.doc_root_nids.remove(&nid) {
            self.single_doc_root = single_id_after_remove(&self.doc_root_nids);
        }
    }

    /// Remove a dead weak slot for an already-freed DOM node without ever arming.
    #[inline]
    pub(super) fn clear_dead_weak(&mut self, nid: i32) {
        if let Some(idx) = Self::dense_index(nid) {
            if self.has_live_bit(idx)
                && let Some((stored_nid, WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w))) =
                    self.dense[idx].as_ref()
                && *stored_nid == nid
                && w.is_empty()
            {
                self.dense[idx] = None;
                self.clear_live_bit(idx);
            }
            return;
        }
        if matches!(
            self.overflow.get(&nid),
            Some(WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w)) if w.is_empty()
        ) {
            self.overflow.remove(&nid);
        }
    }

    #[inline(never)]
    fn is_live_or_arm_overflow(&mut self, nid: i32, arm_survivors: bool) -> bool {
        let upgrade_armed = match self.overflow.get(&nid) {
            Some(WrapperSlot::Strong(_)) => return true,
            Some(WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w)) if w.is_empty() => {
                self.overflow.remove(&nid);
                return false;
            }
            Some(WrapperSlot::WeakArmed(_)) => return true,
            Some(WrapperSlot::Weak(w)) => {
                if !arm_survivors {
                    return true;
                }
                Some(arm_weak_finalizer(&self.pending_gc, nid, w))
            }
            None => return false,
        };
        if let Some(armed) = upgrade_armed {
            self.overflow.insert(nid, WrapperSlot::WeakArmed(armed));
            return true;
        }
        false
    }

    #[inline(always)]
    fn check_dense_slot(&mut self, idx: usize, nid: i32, arm_survivors: bool) -> bool {
        let Some((stored_nid, slot)) = self.dense[idx].as_ref() else {
            return false;
        };
        if *stored_nid != nid {
            return false;
        }
        match slot {
            WrapperSlot::Strong(_) => true,
            WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w) if w.is_empty() => {
                self.dense[idx] = None;
                self.clear_live_bit(idx);
                false
            }
            WrapperSlot::WeakArmed(_) => true,
            WrapperSlot::Weak(w) => {
                if arm_survivors {
                    let armed = arm_weak_finalizer(&self.pending_gc, nid, w);
                    self.dense[idx] = Some((nid, WrapperSlot::WeakArmed(armed)));
                }
                true
            }
        }
    }

    #[inline(always)]
    pub(crate) fn resolve_hc_elem_template_ptr(
        &self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        tag_id: u8,
        root_nid: i32,
        dom_rid: u32,
    ) -> Option<(*const v8::ObjectTemplate, bool)> {
        self.resolve_wrap_template_ptr_inner(scope, nid, tag_id, None, false, root_nid, dom_rid)
    }

    /// True if `nid` currently maps to a live wrapper. Cleans up dead weak
    /// slots in place; upgrades surviving unarmed `Weak` to `WeakArmed` ONLY
    /// when `arm_survivors` is true (a GC cycle actually fired since last drain).
    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(super) fn is_live_or_arm(&mut self, nid: i32, arm_survivors: bool) -> bool {
        if let Some(idx) = Self::dense_index(nid) {
            return self.has_live_bit(idx) && self.check_dense_slot(idx, nid, arm_survivors);
        }
        self.is_live_or_arm_overflow(nid, arm_survivors)
    }

    #[inline(always)]
    fn demote_slot_action(
        scope: &mut v8::PinScope<'_, '_>,
        slot: &WrapperSlot,
    ) -> (u8, Option<v8::Weak<v8::Object>>) {
        match slot {
            WrapperSlot::Strong(g) => (1, Some(v8::Weak::new(scope, g))),
            WrapperSlot::Weak(w) => (if w.is_empty() { 0 } else { 2 }, None),
            WrapperSlot::WeakArmed(w) => (if w.is_empty() { 0 } else { 3 }, None),
        }
    }

    /// Demote `Strong` -> `Weak` for a single node `n` in place. Returns
    /// `(is_live, needs_unarmed_sentinel)`.
    #[inline(always)]
    fn demote_one_slot(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        idx: usize,
        n: i32,
        has_overflow: bool,
    ) -> (bool, bool) {
        if self.has_live_bit(idx) {
            let Some((sn, slot)) = self.dense[idx].as_ref() else {
                return (false, false);
            };
            if *sn != n {
                return (false, false);
            }
            return match Self::demote_slot_action(scope, slot) {
                (1, Some(w)) => {
                    self.dense[idx] = Some((n, WrapperSlot::Weak(w)));
                    (true, true)
                }
                (2, _) => (true, true),
                (3, _) => (true, false),
                _ => {
                    self.dense[idx] = None;
                    self.clear_live_bit(idx);
                    (false, false)
                }
            };
        }
        if has_overflow && idx >= DENSE_SLOT_CAP {
            let Some(slot) = self.overflow.get(&n) else {
                return (false, false);
            };
            return match Self::demote_slot_action(scope, slot) {
                (1, Some(w)) => {
                    self.overflow.insert(n, WrapperSlot::Weak(w));
                    (true, true)
                }
                (2, _) => (true, true),
                (3, _) => (true, false),
                _ => {
                    self.overflow.remove(&n);
                    (false, false)
                }
            };
        }
        (false, false)
    }

    /// Stack-buffered preorder live-wrapper scan over an already-borrowed
    /// `DomReadView` using hoisted `live_bits` checks and `ShadowHostCheck`.
    #[allow(clippy::too_many_arguments)]
    fn has_live_in_subtree_view(
        &mut self,
        view: &diting_dom::DomReadView<'_>,
        root: i32,
        pinned: Option<&HashSet<i32>>,
        has_shadow: bool,
        has_tmpl: bool,
        shadow_check: fast::ShadowHostCheck,
        arm_survivors: bool,
        visited_out: Option<&mut Vec<i32>>,
    ) -> bool {
        fast::has_live_in_subtree_fast(
            self,
            view,
            root,
            pinned,
            has_shadow,
            has_tmpl,
            shadow_check,
            arm_survivors,
            visited_out,
        )
    }
}

#[inline(always)]
fn step_preorder(
    view: &diting_dom::DomReadView<'_>,
    cur: diting_dom::NodeId,
    cur_node: &diting_dom::tree::Node,
    sub_root: diting_dom::NodeId,
) -> Option<diting_dom::NodeId> {
    if let Some(child) = cur_node.first_child
        && child != cur
    {
        return Some(child);
    }
    if cur == sub_root {
        return None;
    }
    if let Some(next) = cur_node.next_sibling
        && next != cur
    {
        return Some(next);
    }
    let mut parent = cur_node.parent;
    loop {
        let p = parent?;
        if p == sub_root {
            return None;
        }
        let pnode = view.get(p)?;
        if let Some(next) = pnode.next_sibling
            && next != p
        {
            return Some(next);
        }
        parent = pnode.parent.filter(|&gp| gp != p);
    }
}

#[inline]
pub(crate) fn dom_subtree_root_in_view(
    view: &diting_dom::DomReadView<'_>,
    nid: i32,
    has_shadow: bool,
    has_tmpl: bool,
) -> i32 {
    dom_subtree_root_view(view, nid, has_shadow, has_tmpl)
}

#[inline]
fn dom_subtree_root_view(
    view: &diting_dom::DomReadView<'_>,
    nid: i32,
    has_shadow: bool,
    has_tmpl: bool,
) -> i32 {
    if nid < 0 {
        return nid;
    }
    let mut cur = diting_dom::NodeId::new(nid as u32);
    for _ in 0..100_000 {
        if let Some(p) = view.get(cur).and_then(|n| n.parent) {
            cur = p;
            continue;
        }
        if has_shadow && let Some(host) = view.shadow_host(cur) {
            cur = host;
            continue;
        }
        if has_tmpl && let Some(thost) = view.template_host(cur) {
            cur = thost;
            continue;
        }
        break;
    }
    cur.raw() as i32
}

pub(super) fn dom_subtree_root(dom: DirectDom<'_>, nid: i32) -> i32 {
    if nid < 0 {
        return nid;
    }
    let view = dom.0.read_view();
    dom_subtree_root_view(
        &view,
        nid,
        view.has_shadow_roots(),
        view.has_template_hosts(),
    )
}

pub(super) fn collect_subtree_nids(dom: DirectDom<'_>, root: i32) -> Vec<i32> {
    if root < 0 {
        return Vec::new();
    }
    if dom.first_child(root) < 0
        && dom.shadow_root_nid(root) < 0
        && dom.template_contents_existing(root) < 0
    {
        return vec![root];
    }
    collect_subtrees_nids_inner(dom, &[root])
}

pub(super) fn collect_subtrees_nids(dom: DirectDom<'_>, roots: &[i32]) -> Vec<i32> {
    if roots.is_empty() {
        return Vec::new();
    }
    if roots.len() == 1 {
        return collect_subtree_nids(dom, roots[0]);
    }
    collect_subtrees_nids_inner(dom, roots)
}

fn collect_subtrees_nids_inner(dom: DirectDom<'_>, roots: &[i32]) -> Vec<i32> {
    let view = dom.0.read_view();
    let has_shadow = view.has_shadow_roots();
    let has_tmpl = view.has_template_hosts();
    let cap = view.node_slot_count().min(200_000);
    let mut out = Vec::with_capacity(roots.len().saturating_mul(4));
    let mut extra_roots: Vec<diting_dom::NodeId> = Vec::new();
    for &r in roots {
        if r < 0 {
            continue;
        }
        let mut next_sub_root = Some(diting_dom::NodeId::new(r as u32));
        while let Some(sub_root) = next_sub_root {
            let mut cur = sub_root;
            loop {
                if out.len() >= cap {
                    return out;
                }
                out.push(cur.raw() as i32);
                let Some(cur_node) = view.get(cur) else {
                    break;
                };
                if has_shadow && let Some(sr) = view.shadow_root(cur) {
                    extra_roots.push(sr);
                }
                if has_tmpl
                    && let diting_dom::NodeData::Element {
                        template_contents: Some(tc),
                        ..
                    } = &cur_node.data
                {
                    extra_roots.push(*tc);
                }
                let Some(next) = step_preorder(&view, cur, cur_node, sub_root) else {
                    break;
                };
                cur = next;
            }
            next_sub_root = extra_roots.pop();
        }
    }
    out
}

/// Set `_isIframeDocRoot` on `node` and keep `DomWrapperTable::iframe_roots`,
/// `doc_root_nids`, and wrapper strong/weak promotion in sync so wrappers
/// inside a live `<iframe>` document (and their event listeners / expandos)
/// cannot be collected by V8 GC.
pub(crate) fn set_iframe_doc_root_flag(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    active: bool,
) {
    crate::webidl::core::v8_util::set_prop_bool(scope, node, "_isIframeDocRoot", active);
    let Some(nid) = super::dom_node_nid(scope, node) else {
        return;
    };
    if nid < 0 {
        return;
    }
    if active {
        let od_opt = crate::webidl::fetch::blob_form::get_prop(scope, node, "_ownerDoc")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let is_xml_owner = od_opt
            .is_some_and(|od| !crate::webidl::dom::live_collections::is_html_document(scope, od));
        let nids = with_fast_dom_tree(scope, |dom| {
            dom.set_subdoc_root(nid, true);
            collect_subtree_nids(dom, nid)
        })
        .unwrap_or_else(|| vec![nid]);
        let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
            let mut t = tbl.borrow_mut();
            if is_xml_owner {
                t.has_non_html_doc = true;
            }
            t.insert_iframe_root(nid);
            t.insert_doc_root_nid(nid);
            if let Some(od) = od_opt {
                t.iframe_fast.set_doc_root_nid(scope, od, nid);
            }
            t.promote_nids(scope, &nids, Some((nid, node)));
            if !t.is_live_ref(nid) {
                t.insert_strong(scope, nid, node);
            }
        });
    } else {
        let demote = with_fast_dom_tree(scope, |dom| {
            dom.set_subdoc_root(nid, false);
            if dom.is_connected(nid) {
                Vec::new()
            } else {
                collect_subtree_nids(dom, nid)
            }
        })
        .unwrap_or_default();
        let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
            let mut t = tbl.borrow_mut();
            t.remove_iframe_root(nid);
            t.iframe_fast.invalidate_root_nid(nid);
            // Keep `nid` in `doc_root_nids` because `_isIframeDocRoot` remains
            // an own property (value `false`) on the detached document root so
            // `doc.firstChild.parentNode` still resolves to `doc` until freed.
            if !demote.is_empty() {
                t.demote_nids(scope, &demote);
            }
        });
        demote_disconnected_strong_wrappers(scope);
    }
}

/// Track or untrack a detached foreign document root `nid` (e.g. `DOMParser`
/// document element) that carries own `_isIframeDocRoot` without pinning it as
/// a live iframe root.
#[inline]
pub(crate) fn set_doc_root_nid_flag(scope: &v8::PinScope<'_, '_>, nid: i32, active: bool) {
    if nid < 0 {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        if active {
            t.insert_doc_root_nid(nid);
        } else {
            t.remove_doc_root_nid(nid);
        }
    });
}

#[inline]
pub(crate) fn is_doc_root_nid(scope: &v8::PinScope<'_, '_>, nid: i32) -> bool {
    if nid < 0 {
        return false;
    }
    with_wrappers_ref(scope, |tbl| tbl.borrow().is_doc_root_nid(nid)).unwrap_or(true)
}

#[inline]
pub(crate) fn wrapper_is_in_live_iframe(scope: &v8::PinScope<'_, '_>, nid: i32) -> bool {
    if nid < 0 || with_wrappers_ref(scope, |tbl| tbl.borrow().has_iframe_roots()) != Some(true) {
        return false;
    }
    let Some(root) = with_fast_dom_tree(scope, |dom| dom_subtree_root(dom, nid)) else {
        return false;
    };
    with_wrappers_ref(scope, |tbl| tbl.borrow().is_iframe_root(root)) == Some(true)
}

pub(crate) fn wrapper_promote_subtree(
    scope: &mut v8::PinScope<'_, '_>,
    root_nid: i32,
    hint: Option<(i32, Local<'_, v8::Object>)>,
) {
    if root_nid < 0 {
        return;
    }
    let nids = with_fast_dom_tree(scope, |dom| collect_subtree_nids(dom, root_nid))
        .unwrap_or_else(|| vec![root_nid]);
    wrapper_promote_nids(scope, &nids, hint);
}

/// Promote all owned subtrees rooted at `roots` in a single `DomTree` read +
/// single `DomWrapperTable` borrow (used by `replaceChildren` bulk path).
pub(crate) fn wrapper_promote_subtrees(scope: &mut v8::PinScope<'_, '_>, roots: &[i32]) {
    if roots.is_empty() {
        return;
    }
    let all = with_fast_dom_tree(scope, |dom| collect_subtrees_nids(dom, roots))
        .unwrap_or_else(|| roots.to_vec());
    wrapper_promote_nids(scope, &all, None);
}

pub(crate) fn wrapper_demote_subtree_if_iframes(scope: &mut v8::PinScope<'_, '_>, root_nid: i32) {
    if root_nid < 0 || with_wrappers_ref(scope, |tbl| tbl.borrow().has_iframe_roots()) != Some(true)
    {
        return;
    }
    let nids = with_fast_dom_tree(scope, |dom| {
        if dom.is_connected(root_nid) {
            Vec::new()
        } else {
            collect_subtree_nids(dom, root_nid)
        }
    })
    .unwrap_or_default();
    if !nids.is_empty() {
        wrapper_demote_nids(scope, &nids);
    }
}

fn finish_bulk_free_and_cleanup(
    state: &crate::realm_state::WebidlRealmState,
    dom_tree: &diting_dom::DomTree,
    roots_to_free: &[diting_dom::NodeId],
) -> bool {
    if roots_to_free.is_empty() {
        return false;
    }
    let (freed_any, freed_canvas) = dom_tree.free_detached_subtrees_bulk_stats(roots_to_free);
    if freed_canvas {
        let purged_c2d =
            crate::webidl::canvas::canvas2d_raster::purge_dead_c2d_native_in_dom(dom_tree);
        if !purged_c2d.is_empty() {
            let mut tbl = state.dom_wrappers.borrow_mut();
            for id in purged_c2d {
                tbl.c2d_weaks.remove(&id);
            }
        }
        if let Some(host) = state.layout_host.borrow().clone() {
            host.purge_dead_canvas_nodes(None);
        }
    }
    if freed_any
        && state
            .dom_wrappers
            .borrow()
            .creation_realms
            .has_disposed_realms()
    {
        let view = dom_tree.read_view();
        state
            .dom_wrappers
            .borrow_mut()
            .creation_realms
            .drop_dead_disposed_realms_with_view(&view);
    }
    freed_any
}

#[allow(clippy::too_many_arguments)]
fn check_subtree_and_queue_free(
    tbl: &mut DomWrapperTable,
    view: &diting_dom::DomReadView<'_>,
    root: i32,
    mo_pinned: Option<&HashSet<i32>>,
    has_shadow: bool,
    has_tmpl: bool,
    shadow_check: fast::ShadowHostCheck,
    arm: bool,
    has_cr: bool,
    cr_buf: &mut Vec<i32>,
    roots_to_free: &mut Vec<diting_dom::NodeId>,
    deferred_mo: &mut Vec<i32>,
) -> bool {
    let cr_mark = cr_buf.len();
    if !tbl.has_live_in_subtree_view(
        view,
        root,
        mo_pinned,
        has_shadow,
        has_tmpl,
        shadow_check,
        arm,
        has_cr.then_some(cr_buf),
    ) {
        tbl.remove_doc_root_nid(root);
        roots_to_free.push(diting_dom::NodeId::new(root as u32));
        true
    } else {
        cr_buf.truncate(cr_mark);
        if mo_pinned.is_some()
            && !tbl.has_live_in_subtree_view(
                view,
                root,
                None,
                has_shadow,
                has_tmpl,
                shadow_check,
                arm,
                None,
            )
        {
            deferred_mo.push(root);
            return true;
        }
        false
    }
}

pub(crate) fn drain_pending_gc_for_state(state: &crate::realm_state::WebidlRealmState) -> bool {
    let Some(dom_tree) = state.dom_tree.borrow().clone() else {
        let dead_c2d = crate::webidl::canvas::canvas2d_raster::take_dead_c2d_ids();
        if !dead_c2d.is_empty() {
            crate::webidl::canvas::canvas2d_raster::remove_c2d_native_batch(&dead_c2d);
            let mut tbl = state.dom_wrappers.borrow_mut();
            for id in dead_c2d {
                tbl.c2d_weaks.remove(&id);
            }
        }
        return false;
    };
    let mut roots_to_free_pool = PooledNodeIds::take(&state.demote_free_pool, 256);
    let roots_to_free = &mut roots_to_free_pool.vec;
    let mut first_non_leaf_idx: Option<usize> = None;
    let mut deferred_mo: Vec<i32> = Vec::new();
    let drained = drain_pending_gc_into_roots(
        state,
        &dom_tree,
        roots_to_free,
        &mut first_non_leaf_idx,
        &mut deferred_mo,
    );
    if !drained {
        return false;
    }
    finish_drained_roots(
        state,
        &dom_tree,
        roots_to_free,
        first_non_leaf_idx,
        deferred_mo,
    )
}

fn finish_drained_roots(
    state: &crate::realm_state::WebidlRealmState,
    dom_tree: &diting_dom::DomTree,
    roots_to_free: &mut [diting_dom::NodeId],
    first_non_leaf_idx: Option<usize>,
    deferred_mo: Vec<i32>,
) -> bool {
    if roots_to_free.len() >= 2
        && roots_to_free.len() < 4
        && let Some(idx) = first_non_leaf_idx
        && idx > 0
        && idx < roots_to_free.len()
    {
        roots_to_free.swap(0, idx);
    }
    let freed_any = finish_bulk_free_and_cleanup(state, dom_tree, roots_to_free);
    if !deferred_mo.is_empty() {
        let tbl = state.dom_wrappers.borrow();
        if let Ok(mut mo_q) = tbl.deferred_mo_gc.try_borrow_mut() {
            mo_q.extend(deferred_mo);
        };
    }
    freed_any
}

/// Drain pending GC queues & watches into `roots_to_free` without running
/// `finish_bulk_free_and_cleanup` yet so callers (such as
/// `wrapper_demote_subtrees_inner`) can pre-drain BEFORE demoting newly
/// detached roots (preventing false `scav_age`/`major_age` inflation and
/// wasted requeue copies) and fuse all freeing into a single bulk-free call.
fn drain_pending_gc_into_roots(
    state: &crate::realm_state::WebidlRealmState,
    dom_tree: &diting_dom::DomTree,
    roots_to_free: &mut Vec<diting_dom::NodeId>,
    first_non_leaf_idx: &mut Option<usize>,
    deferred_mo: &mut Vec<i32>,
) -> bool {
    let dead_c2d = crate::webidl::canvas::canvas2d_raster::take_dead_c2d_ids();
    if !dead_c2d.is_empty() {
        crate::webidl::canvas::canvas2d_raster::remove_c2d_native_batch(&dead_c2d);
        let mut tbl = state.dom_wrappers.borrow_mut();
        for id in dead_c2d {
            tbl.c2d_weaks.remove(&id);
        }
    }
    let plan = {
        let tbl = state.dom_wrappers.borrow();
        if tbl.gc_defer_depth.get() > 0 || !tbl.has_pending_gc() {
            return false;
        }
        tbl.pending_gc.sync_epochs_for_drain()
    };
    let (mut pending, watches, watch_nids) = state.dom_wrappers.borrow().take_pending_gc_all();
    if pending.is_empty() && watches.is_empty() {
        return false;
    }
    let mo_pinned = {
        let core = state.dom_core.borrow();
        if core.mo_has_pending_records() {
            let mut set = HashSet::new();
            if !core.mo_collect_pending_nids(&mut set) {
                state.dom_wrappers.borrow().pending_gc.restore_mo_aborted(
                    pending,
                    watches,
                    watch_nids,
                    plan.major_delta,
                    plan.arm_old_survivors,
                );
                return false;
            }
            (!set.is_empty()).then_some(set)
        } else {
            None
        }
    };
    if mo_pinned.is_none() {
        let tbl = state.dom_wrappers.borrow();
        if let Ok(mut mo_q) = tbl.deferred_mo_gc.try_borrow_mut()
            && !mo_q.is_empty()
        {
            pending.extend(mo_q.drain(..));
        };
    }
    let mut checked_roots_pool = fast::PooledCheckedRoots::take(
        &state.checked_roots_pool,
        (pending.len() + watches.len()).min(4096),
    );
    let checked_roots = &mut checked_roots_pool.set;
    let extra_cap = (pending.len() + watches.len()).min(2048);
    if roots_to_free.capacity() < roots_to_free.len() + extra_cap {
        roots_to_free.reserve(extra_cap);
    }
    let mut cr_buf: Vec<i32> = Vec::new();
    {
        let view = dom_tree.read_view();
        let doc_nid = view.document().raw() as i32;
        let has_shadow = view.has_shadow_roots();
        let has_tmpl = view.has_template_hosts();
        let shadow_check = fast::ShadowHostCheck::from_view(
            &view,
            has_shadow,
            pending.len().saturating_add(watches.len()) >= 2,
        );
        let mut tbl = state.dom_wrappers.borrow_mut();
        let has_cr = tbl.creation_realms.has_any_tracked_nodes_or_attrs();
        let cur_wrap_epoch = tbl.detached_child_wrap_gen;
        let cur_attach_epoch = view.detached_orphan_attach_gen();
        let watch_fast_ok = mo_pinned.is_none();
        let pg = Rc::clone(&tbl.pending_gc);
        let epochs_hooked = pg.is_epochs_hooked();
        let mut requeue_unarmed: Vec<i32> = Vec::new();
        let mut requeue_major1: Vec<i32> = Vec::new();
        if !watches.is_empty() {
            drain::drain_watches_batch(
                &mut tbl,
                &view,
                &pg,
                &watches,
                &watch_nids,
                doc_nid,
                has_shadow,
                has_tmpl,
                shadow_check,
                has_cr,
                watch_fast_ok,
                epochs_hooked,
                cur_wrap_epoch,
                cur_attach_epoch,
                plan,
                mo_pinned.as_ref(),
                checked_roots,
                roots_to_free,
                first_non_leaf_idx,
                &mut cr_buf,
                deferred_mo,
                &mut requeue_unarmed,
                &mut requeue_major1,
            );
        }
        let mut last_parent: i32 = -1;
        let mut last_root: i32 = -1;
        for (p_idx, &nid) in pending.iter().enumerate() {
            if nid < 0
                || tbl.is_strong_ref(nid)
                || (!checked_roots.is_empty() && checked_roots.contains(&nid))
            {
                continue;
            }
            let id = diting_dom::NodeId::new(nid as u32);
            let Some(node) = view.get(id) else {
                tbl.clear_dead_weak(nid);
                continue;
            };
            if let Some(p) = node.parent {
                let p_raw = p.raw() as i32;
                if p_raw == last_parent || p_raw == last_root {
                    continue;
                }
            }
            let arm_p = if !epochs_hooked || plan.major_delta >= 2 {
                true
            } else if plan.major_delta == 1 {
                p_idx < plan.queue_arm_end
            } else {
                plan.arm_old_survivors && p_idx < plan.queue_arm_end
            };
            if tbl.is_live_or_arm(nid, arm_p) {
                if !arm_p {
                    if plan.major_delta > 0 {
                        requeue_major1.push(nid);
                    } else {
                        requeue_unarmed.push(nid);
                    }
                }
                continue;
            }
            let is_elem = matches!(node.data, diting_dom::NodeData::Element { .. });
            let is_frag_or_doc = matches!(
                node.data,
                diting_dom::NodeData::DocumentFragment | diting_dom::NodeData::Document
            );
            let plain_leaf = node.parent.is_none()
                && node.first_child.is_none()
                && (!has_shadow
                    || ((!is_elem
                        || !shadow_check.may_contain(id)
                        || view.shadow_root(id).is_none())
                        && (!is_frag_or_doc || view.shadow_host(id).is_none())))
                && (!has_tmpl
                    || ((!is_frag_or_doc || view.template_host(id).is_none())
                        && !matches!(
                            node.data,
                            diting_dom::NodeData::Element {
                                template_contents: Some(_),
                                ..
                            }
                        )));
            if plain_leaf {
                if !checked_roots.insert(nid) || nid == doc_nid || tbl.is_iframe_root(nid) {
                    continue;
                }
                if mo_pinned.as_ref().is_some_and(|p| p.contains(&nid)) {
                    deferred_mo.push(nid);
                } else {
                    tbl.remove_doc_root_nid(nid);
                    if has_cr {
                        cr_buf.push(nid);
                    }
                    roots_to_free.push(id);
                }
                continue;
            }
            let root = match node.parent {
                None if !has_shadow && !has_tmpl => nid,
                None => dom_subtree_root_view(&view, nid, has_shadow, has_tmpl),
                Some(p) => {
                    let p_raw = p.raw() as i32;
                    last_parent = p_raw;
                    dom_subtree_root_view(&view, p_raw, has_shadow, has_tmpl)
                }
            };
            last_root = root;
            if !checked_roots.insert(root) || root == doc_nid || tbl.is_iframe_root(root) {
                continue;
            }
            let before = roots_to_free.len();
            let handled = check_subtree_and_queue_free(
                &mut tbl,
                &view,
                root,
                mo_pinned.as_ref(),
                has_shadow,
                has_tmpl,
                shadow_check,
                arm_p,
                has_cr,
                &mut cr_buf,
                roots_to_free,
                deferred_mo,
            );
            if first_non_leaf_idx.is_none()
                && roots_to_free.len() > before
                && view
                    .get(diting_dom::NodeId::new(root as u32))
                    .is_some_and(|n| n.first_child.is_some())
            {
                *first_non_leaf_idx = Some(before);
            }
            if !handled && !arm_p {
                if plan.major_delta > 0 {
                    requeue_major1.push(root);
                } else {
                    requeue_unarmed.push(root);
                }
            }
        }
        if !requeue_unarmed.is_empty() {
            pg.requeue_surviving_roots(&requeue_unarmed, plan.on_scavenge);
        }
        if !requeue_major1.is_empty() {
            pg.requeue_major1_roots(&requeue_major1);
        }
        pg.refresh_has_watches();
        if pg.has_watches.get() {
            pg.watch_bloom.sync_to_dom_view(&view);
        } else {
            view.clear_watched_roots();
        }
        pg.return_drained_bufs(pending, watches, watch_nids);
        if has_cr && !cr_buf.is_empty() {
            tbl.creation_realms.purge_nids_slice(&cr_buf);
        }
    }
    true
}

/// Sweep `DomWrapperTable` after an iframe document unloads and demote any
/// `Strong` wrapper whose owning tree root is neither the main `Document` nor
/// a live `iframe_roots` entry.
///
/// Preserves JS wrapper identity while any JS reference exists, and ensures
/// previously detached subtrees (e.g. elements, `ShadowRoot`s, `<template>`
/// contents, `<script>`s, inert template documents from the unloaded iframe)
/// cannot stay `Strong` forever or pin disposed iframe prototype chains.
pub(crate) fn demote_disconnected_strong_wrappers(scope: &mut v8::PinScope<'_, '_>) {
    let (strong_nids, iframe_roots) = match with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let mut nids = Vec::new();
        let dense = t.dense.as_slice();
        for (wi, &word_raw) in t.live_bits.iter().enumerate() {
            let mut word = word_raw;
            let base = wi << 6;
            while word != 0 {
                let tz = word.trailing_zeros() as usize;
                let idx = base + tz;
                if let Some(Some((nid, WrapperSlot::Strong(_)))) = dense.get(idx) {
                    nids.push(*nid);
                }
                word &= word - 1;
            }
        }
        for (&nid, slot) in &t.overflow {
            if matches!(slot, WrapperSlot::Strong(_)) {
                nids.push(nid);
            }
        }
        (nids, t.iframe_roots.clone())
    }) {
        Some((nids, roots)) if !nids.is_empty() => (nids, roots),
        _ => return,
    };

    let to_demote = with_fast_dom_tree(scope, |dom| {
        let doc_nid = dom.0.document().raw() as i32;
        let mut out = Vec::new();
        for nid in strong_nids {
            if nid < 0 || nid == doc_nid {
                continue;
            }
            let root = dom_subtree_root(dom, nid);
            if root == doc_nid || iframe_roots.contains(&root) {
                continue;
            }
            out.push(nid);
        }
        out
    })
    .unwrap_or_default();

    if !to_demote.is_empty() {
        wrapper_demote_nids(scope, &to_demote);
    }
}

/// Demote any `Strong` wrappers in `nids` to `Weak`, and enqueue any
/// unmaterialized (`!is_live_ref`) `nid`s into `pending_gc` so detached DOM
/// nodes that never had a JS wrapper are also reclaimed by `drain_pending_gc`.
pub(crate) fn wrapper_demote_and_queue_gc(scope: &mut v8::PinScope<'_, '_>, nids: &[i32]) {
    if nids.is_empty() {
        return;
    }
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        t.demote_nids(scope, nids);
        let pg = Rc::clone(&t.pending_gc);
        push_pending_roots(&pg, nids, Some(&t));
    });
}

fn wrapper_demote_subtrees_inner(
    scope: &mut v8::PinScope<'_, '_>,
    roots: &[i32],
    reclaim_now: bool,
) {
    if roots.is_empty() {
        return;
    }
    let handled = with_fast_realm_mut(scope, |scope, st| {
        let Some(dom) = st.dom_tree.borrow().clone() else {
            return false;
        };
        let mo_busy = !reclaim_now
            || st
                .dom_core
                .try_borrow()
                .map_or(true, |c| c.mo_has_pending_records());
        let mut roots_to_free_pool = PooledNodeIds::take(
            &st.demote_free_pool,
            if reclaim_now && !mo_busy {
                roots.len().min(2048)
            } else {
                0
            },
        );
        let roots_to_free = &mut roots_to_free_pool.vec;
        let mut first_non_leaf_idx: Option<usize> = None;
        let mut deferred_mo: Vec<i32> = Vec::new();
        // Pre-drain prior-GC watches BEFORE demoting `roots` so newly-detached
        // wrappers (which were Strong during that GC) are never scanned,
        // copied/requeued, or falsely aged (`scav_age`/`major_age`) on a GC
        // cycle they did not even witness while Weak.
        if reclaim_now && !mo_busy {
            let should_predrain = {
                let t = st.dom_wrappers.borrow();
                t.gc_defer_depth.get() == 0
                    && (t.pending_gc.has_auto_drain_work_with_incoming(roots.len())
                        || crate::webidl::canvas::canvas2d_raster::has_dead_c2d_ids())
            };
            if should_predrain {
                let _ = drain_pending_gc_into_roots(
                    st,
                    &dom,
                    roots_to_free,
                    &mut first_non_leaf_idx,
                    &mut deferred_mo,
                );
            }
        }
        let should_post_drain = {
            let mut t = st.dom_wrappers.borrow_mut();
            let pg = Rc::clone(&t.pending_gc);
            let can_reclaim = reclaim_now && !mo_busy && t.gc_defer_depth.get() == 0;
            if t.dense.is_empty() && t.overflow.is_empty() && !can_reclaim {
                push_pending_roots(&pg, roots, None);
                drop(t);
                if !roots_to_free.is_empty() || !deferred_mo.is_empty() {
                    let _ = finish_drained_roots(
                        st,
                        &dom,
                        roots_to_free,
                        first_non_leaf_idx,
                        deferred_mo,
                    );
                }
                return true;
            }
            let view = dom.read_view();
            let doc_nid = view.document().raw() as i32;
            let has_shadow = view.has_shadow_roots();
            let has_tmpl = view.has_template_hosts();
            let has_overflow = !t.overflow.is_empty();
            let has_wrappers = !t.dense.is_empty() || has_overflow;
            let has_cr = can_reclaim && t.creation_realms.has_any_tracked_nodes_or_attrs();
            let cap = view.node_slot_count().min(200_000);
            let wrap_epoch = t.detached_child_wrap_gen;
            let attach_epoch = view.detached_orphan_attach_gen();
            let mut cr_buf: Vec<i32> = Vec::new();
            let mut u_guard = pg.unarmed_roots.try_borrow_mut().ok();
            let mut uw_guard = pg.unarmed_watches.try_borrow_mut().ok();
            let mut uwn_guard = pg.unarmed_watch_nids.try_borrow_mut().ok();
            let mut q_guard = pg.queue.try_borrow_mut().ok();
            let q_before = q_guard.as_ref().map_or(0, |q| q.len());
            let need_sentinel =
                if !has_shadow && !has_tmpl && !has_overflow && !has_cr && has_wrappers {
                    fast::wrapper_demote_subtrees_plain_fast(
                        scope,
                        &mut t,
                        &view,
                        &pg,
                        roots,
                        doc_nid,
                        can_reclaim,
                        cap,
                        wrap_epoch,
                        attach_epoch,
                        roots_to_free,
                        &mut u_guard,
                        &mut uw_guard,
                        &mut uwn_guard,
                        &mut q_guard,
                    )
                } else {
                    let worth_bloom = roots.len() >= 2
                        || roots.first().is_some_and(|&r| {
                            r >= 0
                                && view
                                    .get(diting_dom::NodeId::new(r as u32))
                                    .is_some_and(|n| n.first_child.is_some())
                        });
                    let shadow_check =
                        fast::ShadowHostCheck::from_view(&view, has_shadow, worth_bloom);
                    fast::wrapper_demote_subtrees_general(
                        scope,
                        &mut t,
                        &view,
                        &pg,
                        roots,
                        doc_nid,
                        has_shadow,
                        has_tmpl,
                        shadow_check,
                        has_overflow,
                        has_wrappers,
                        has_cr,
                        can_reclaim,
                        cap,
                        wrap_epoch,
                        attach_epoch,
                        &mut cr_buf,
                        roots_to_free,
                        &mut u_guard,
                        &mut uw_guard,
                        &mut uwn_guard,
                        &mut q_guard,
                    )
                };
            if has_cr && !cr_buf.is_empty() {
                t.creation_realms.purge_nids_slice(&cr_buf);
            }
            let q_after = q_guard.as_ref().map_or(0, |q| q.len());
            drop((u_guard, uw_guard, uwn_guard, q_guard, view));
            if q_after > q_before {
                pg.flag.set(true);
                if q_after >= PENDING_GC_AUTO_BATCH {
                    pg.auto_drain_ready.set(true);
                }
            }
            if need_sentinel {
                t.ensure_gc_sentinel(scope);
            }
            reclaim_now && q_after > q_before && t.has_pending_gc_auto()
        };
        if should_post_drain {
            let _ = drain_pending_gc_into_roots(
                st,
                &dom,
                roots_to_free,
                &mut first_non_leaf_idx,
                &mut deferred_mo,
            );
        }
        if !roots_to_free.is_empty() || !deferred_mo.is_empty() {
            let _ = finish_drained_roots(st, &dom, roots_to_free, first_non_leaf_idx, deferred_mo);
        }
        true
    });
    if handled != Some(true) {
        wrapper_demote_nids(scope, roots);
        if reclaim_now {
            queue_detached_roots_and_drain(scope, roots);
        } else {
            queue_detached_roots_for_gc(scope, roots);
        }
    }
}

pub(crate) fn wrapper_demote_subtrees(scope: &mut v8::PinScope<'_, '_>, roots: &[i32]) {
    wrapper_demote_subtrees_inner(scope, roots, false);
}

pub(crate) fn wrapper_demote_and_reclaim_subtrees(scope: &mut v8::PinScope<'_, '_>, roots: &[i32]) {
    wrapper_demote_subtrees_inner(scope, roots, true);
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn alloc_and_store_hc_elem<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tbl: &RefCell<DomWrapperTable>,
    nid: i32,
    tag_id: u8,
    in_main_doc: bool,
    root_nid: i32,
    dom_rid: u32,
) -> Option<Local<'s, v8::Object>> {
    let (tmpl_ptr, is_strong) = tbl.borrow().resolve_wrap_template_ptr_inner(
        scope,
        nid,
        tag_id,
        None,
        in_main_doc,
        root_nid,
        dom_rid,
    )?;
    let brand = super::dom_brand_with_tag(super::DOM_BRAND_ELEMENT | super::DOM_BRAND_HTML, tag_id);
    // SAFETY: `tmpl_ptr` points to a live template slot in `tbl` built by `build_dom_obj_template`.
    let el = unsafe { alloc_dom_node_from_template_ptr(scope, tmpl_ptr, nid, brand)? };
    let mut t = tbl.borrow_mut();
    if is_strong {
        t.insert_strong(scope, nid, el);
    } else {
        t.insert_weak(scope, nid, el);
    }
    Some(el)
}

#[inline(always)]
pub(crate) fn realm_all_docs_html_fast(scope: &v8::PinScope<'_, '_>) -> Option<bool> {
    let res = with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        if t.foreign_doc_state == 0 && t.main_doc_is_html >= 0 {
            return Some((t.main_doc_is_html != 0, false));
        }
        if t.main_doc_is_html == 1 && !t.has_non_html_doc && t.all_registered_docs_html() {
            return Some((true, true));
        }
        None
    })
    .flatten()?;
    if res.1
        && super::any_detached_xml_on_thread()
        && with_fast_dom_tree(scope, |h| super::tree_has_detached_xml(h.0.tree_id()))
            .unwrap_or(true)
    {
        return None;
    }
    Some(res.0)
}

#[inline(always)]
pub(crate) fn inspect_hc_tag_id_qn(name: &diting_dom::diting_html5ever::QualName) -> Option<u8> {
    if name.ns != diting_dom::diting_html5ever::ns!(html) || name.prefix.is_some() {
        return None;
    }
    use diting_dom::diting_html5ever::local_name;
    let tid = match name.local {
        local_name!("div") => 1,
        local_name!("li") => 5,
        local_name!("input") => 9,
        local_name!("label") => 16,
        local_name!("button") => 10,
        local_name!("span") => 2,
        local_name!("a") => 4,
        local_name!("p") => 3,
        _ => super::known_html_tag_id(name.local.as_str()),
    };
    let reject = matches!(
        tid,
        0 | super::HTML_TAG_FORM | super::HTML_TAG_SELECT | super::HTML_TAG_SCRIPT
    );
    (!reject).then_some(tid)
}

#[inline]
pub(crate) fn inspect_hc_tag_id(node: &diting_dom::tree::Node) -> Option<u8> {
    node.as_element().and_then(inspect_hc_tag_id_qn)
}

#[inline]
pub(crate) fn try_wrap_hc_elem_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
    owner_nid: i32,
) -> Option<Local<'s, v8::Object>> {
    with_fast_realm_mut(scope, |scope, st| {
        let (tag_id, in_main, root_nid, dom_rid) = {
            let dom_g = st.dom_tree.borrow();
            let rv = dom_g.as_ref()?.read_view();
            let id = diting_dom::NodeId::new(nid as u32);
            let tag_id = inspect_hc_tag_id(rv.get(id)?)?;
            let doc_nid = rv.document().raw() as i32;
            let start =
                if owner_nid >= 0 && rv.get(diting_dom::NodeId::new(owner_nid as u32)).is_some() {
                    owner_nid
                } else {
                    nid
                };
            let root_nid =
                dom_subtree_root_view(&rv, start, rv.has_shadow_roots(), rv.has_template_hosts());
            let dom_rid =
                rv.effective_node_realm_with_root(id, diting_dom::NodeId::new(root_nid as u32));
            (tag_id, root_nid == doc_nid, root_nid, dom_rid)
        };
        alloc_and_store_hc_elem(
            scope,
            &st.dom_wrappers,
            nid,
            tag_id,
            in_main,
            root_nid,
            dom_rid,
        )
    })
    .flatten()
}

#[inline]
pub(crate) fn wrapper_insert_weak_with_realm(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
    rid: u32,
) {
    ensure_isolate_fast_ptrs_synced(scope);
    let insert_in_st = |scope: &mut v8::PinScope<'_, '_>,
                        st: &crate::realm_state::WebidlRealmState| {
        let dom_backed = {
            let has_dom = st.dom_tree.borrow().is_some();
            let mut t = st.dom_wrappers.borrow_mut();
            t.insert_weak_raw(scope, nid, obj, false);
            if rid == 0 {
                false
            } else if has_dom {
                t.creation_realms.mark_dom_backed(rid)
            } else {
                t.creation_realms.set_node_realm(nid, rid);
                false
            }
        };
        if dom_backed && let Some(dom) = st.dom_tree.borrow().as_ref() {
            dom.set_node_realm(diting_dom::NodeId::new(nid as u32), rid);
        }
    };
    let need_drain = with_fast_realm_mut(scope, |scope, st| {
        if st.dom_wrappers.borrow().has_pending_gc_auto() {
            true
        } else {
            insert_in_st(scope, st);
            false
        }
    });
    if need_drain == Some(true) {
        super::table::drain_pending_gc(scope);
        let _ = with_fast_realm_mut(scope, insert_in_st);
    }
}

pub(crate) fn queue_detached_roots_and_drain(scope: &v8::PinScope<'_, '_>, roots: &[i32]) {
    if roots.is_empty() {
        return;
    }
    queue_detached_roots_for_gc(scope, roots);
    let should_drain = crate::webidl::canvas::canvas2d_raster::has_dead_c2d_ids()
        || with_wrappers_ref(scope, |tbl| tbl.borrow().has_pending_gc_auto()) == Some(true);
    if should_drain {
        let _ = super::table::drain_pending_gc(scope);
    }
}

pub(crate) fn queue_detached_roots_for_gc(scope: &v8::PinScope<'_, '_>, roots: &[i32]) {
    if roots.is_empty() {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        push_pending_roots(&t.pending_gc, roots, Some(&t));
    });
}

pub(crate) fn queue_pending_gc_by_addr(addr: usize, nids: &[i32]) {
    if nids.is_empty() {
        return;
    }
    let _ = crate::realm_state::with_active_realm_addr(addr, |st| {
        let t = st.dom_wrappers.borrow();
        push_pending_roots(&t.pending_gc, nids, Some(&t));
    });
}

/// Synchronously prune dead `doc_root_nids` entries (whose nodes no longer
/// exist or have no live JS wrapper references) and drain pending GC for
/// unloaded iframe subtrees (D.4) without breaking live detached JS references.
pub(crate) fn prune_dead_doc_root_nids_and_drain(
    scope: &mut v8::PinScope<'_, '_>,
    unloaded_root_nid: i32,
) -> bool {
    with_fast_realm(scope, |state| {
        let dom_tree_opt = state.dom_tree.borrow().clone();
        {
            let mut t = state.dom_wrappers.borrow_mut();
            let mut remove_missing: Vec<i32> = Vec::new();
            let mut to_queue: Vec<i32> = Vec::new();
            if let Some(ref dom_tree) = dom_tree_opt {
                let view = dom_tree.read_view();
                for &rnid in &t.doc_root_nids {
                    if rnid < 0 || t.iframe_roots.contains(&rnid) {
                        continue;
                    }
                    if view.get(diting_dom::NodeId::new(rnid as u32)).is_none() {
                        remove_missing.push(rnid);
                    } else if !t.is_live_ref(rnid) {
                        to_queue.push(rnid);
                    }
                }
            }
            if unloaded_root_nid >= 0
                && !t.iframe_roots.contains(&unloaded_root_nid)
                && !t.is_live_ref(unloaded_root_nid)
            {
                to_queue.push(unloaded_root_nid);
            }
            for rnid in remove_missing {
                t.remove_doc_root_nid(rnid);
            }
            if !to_queue.is_empty()
                && let Ok(mut q) = t.pending_gc.queue.try_borrow_mut()
            {
                q.extend(to_queue);
                t.pending_gc.flag.set(true);
            }
        }
        drain_pending_gc_for_state(state)
    })
    .unwrap_or(false)
}

pub fn strong_wrapper_count(scope: &v8::PinScope<'_, '_>) -> usize {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let is_s = |s: &WrapperSlot| matches!(s, WrapperSlot::Strong(_));
        t.dense.iter().flatten().filter(|(_, s)| is_s(s)).count()
            + t.overflow.values().filter(|s| is_s(s)).count()
    })
    .unwrap_or(0)
}

#[cfg(test)]
pub(crate) use super::table::gc_epochs::ActiveHtmlPoolGuard;

#[cfg(test)]
mod wave7_gc_tests {
    use super::*;
    use diting_dom::DomTree;
    use diting_dom::diting_html5ever::LocalName;
    use diting_runtime::vm::Vm;

    fn mk_el(dom: &DomTree, tag: &str) -> diting_dom::NodeId {
        dom.new_plain_html_element(LocalName::from(tag), false)
    }

    #[test]
    fn unarmed_root_watch_fast_path_and_soundness() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let doc = dom.document();
        let body = mk_el(&dom, "body");
        dom.append_child(doc, body);

        // Case 1: fast O(wrapped) watch reclaim when all wrappers die.
        let li1 = mk_el(&dom, "li");
        let div1 = mk_el(&dom, "div");
        let span1 = mk_el(&dom, "span");
        dom.append_child(div1, span1);
        dom.append_child(li1, div1);
        dom.append_child(body, li1);

        // Case 2: detached child wrapped AFTER watch recorded -> must NOT prematurely free.
        let li2 = mk_el(&dom, "li");
        let div2 = mk_el(&dom, "div");
        let span2 = mk_el(&dom, "span");
        dom.append_child(div2, span2);
        dom.append_child(li2, div2);
        dom.append_child(body, li2);

        // Case 3: wrapped child moved back to main doc while detached root dies -> root freed, child kept!
        let li3 = mk_el(&dom, "li");
        let span3 = mk_el(&dom, "span");
        dom.append_child(li3, span3);
        dom.append_child(body, li3);

        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));
        let mut keep_div2: Option<v8::Global<v8::Object>> = None;

        vm.with_scope(|scope| {
            super::super::table::sync_isolate_fast_ptrs(scope);
            {
                v8::scope!(let inner, scope);
                let w_li1 = v8::Object::new(inner);
                let w_sp1 = v8::Object::new(inner);
                super::super::table::wrapper_insert_strong(inner, li1.raw() as i32, w_li1);
                super::super::table::wrapper_insert_strong(inner, span1.raw() as i32, w_sp1);

                let w_li2 = v8::Object::new(inner);
                super::super::table::wrapper_insert_strong(inner, li2.raw() as i32, w_li2);

                let w_li3 = v8::Object::new(inner);
                let w_sp3 = v8::Object::new(inner);
                super::super::table::wrapper_insert_strong(inner, li3.raw() as i32, w_li3);
                super::super::table::wrapper_insert_strong(inner, span3.raw() as i32, w_sp3);

                dom.detach(li1);
                dom.detach(li2);
                dom.detach(li3);
                wrapper_demote_and_reclaim_subtrees(
                    inner,
                    &[li1.raw() as i32, li2.raw() as i32, li3.raw() as i32],
                );
                assert_eq!(
                    with_wrappers_ref(inner, |t| t.borrow().pending_gc.has_watches.get()),
                    Some(true)
                );

                // Wrap `div2` AFTER watch was recorded, and root it in `keep_div2`.
                let w_div2 = v8::Object::new(inner);
                keep_div2 = Some(v8::Global::new(inner, w_div2));
                super::super::table::wrapper_insert_weak(inner, div2.raw() as i32, w_div2);

                // Re-attach `span3` into `body` and promote its wrapper back to Strong.
                dom.append_child(body, span3);
                super::super::table::wrapper_promote_nids(
                    inner,
                    &[span3.raw() as i32],
                    Some((span3.raw() as i32, w_sp3)),
                );
            }
            for _ in 0..3 {
                scope.low_memory_notification();
            }
            assert!(super::super::table::drain_pending_gc(scope));
        });

        // Case 1: all 3 nodes freed via O(wrapped) watch fast path!
        assert!(dom.get_node(li1).is_none());
        assert!(dom.get_node(div1).is_none());
        assert!(dom.get_node(span1).is_none());

        // Case 2: entire `li2` subtree preserved because `div2` is still live!
        assert!(dom.get_node(li2).is_some());
        assert!(dom.get_node(div2).is_some());
        assert!(dom.get_node(span2).is_some());

        // Case 3: `li3` freed (no leak!) while re-attached `span3` stays alive!
        assert!(dom.get_node(li3).is_none());
        assert!(dom.get_node(span3).is_some());

        // Now drop `keep_div2` -> `li2` subtree must be freed on next GC + drain!
        drop(keep_div2);
        vm.with_scope(|scope| {
            for _ in 0..3 {
                scope.low_memory_notification();
            }
            assert!(super::super::table::drain_pending_gc(scope));
        });
        assert!(dom.get_node(li2).is_none());
        assert!(dom.get_node(div2).is_none());
        assert!(dom.get_node(span2).is_none());
    }

    #[test]
    fn plain_fast_demote_sync_leaf_and_surviving_watch_arm_without_subtree_walk() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let doc = dom.document();
        let body = mk_el(&dom, "body");
        dom.append_child(doc, body);

        // Unwrapped leaf element + wrapped subtree with surviving child + reparented child.
        let bare_input = mk_el(&dom, "input");
        let li_survive = mk_el(&dom, "li");
        let div_survive = mk_el(&dom, "div");
        let span_survive = mk_el(&dom, "span");
        dom.append_child(div_survive, span_survive);
        dom.append_child(li_survive, div_survive);

        let li_reparent = mk_el(&dom, "li");
        let span_reparent = mk_el(&dom, "span");
        dom.append_child(li_reparent, span_reparent);

        dom.append_child(body, bare_input);
        dom.append_child(body, li_survive);
        dom.append_child(body, li_reparent);

        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));
        let mut keep_span: Option<v8::Global<v8::Object>> = None;

        vm.with_scope(|scope| {
            super::super::table::sync_isolate_fast_ptrs(scope);
            {
                v8::scope!(let inner, scope);
                let w_li_s = v8::Object::new(inner);
                let w_sp_s = v8::Object::new(inner);
                keep_span = Some(v8::Global::new(inner, w_sp_s));
                super::super::table::wrapper_insert_strong(inner, li_survive.raw() as i32, w_li_s);
                super::super::table::wrapper_insert_strong(
                    inner,
                    span_survive.raw() as i32,
                    w_sp_s,
                );

                let w_li_r = v8::Object::new(inner);
                let w_sp_r = v8::Object::new(inner);
                super::super::table::wrapper_insert_strong(inner, li_reparent.raw() as i32, w_li_r);
                super::super::table::wrapper_insert_strong(
                    inner,
                    span_reparent.raw() as i32,
                    w_sp_r,
                );

                dom.detach(bare_input);
                dom.detach(li_survive);
                dom.detach(li_reparent);
                wrapper_demote_and_reclaim_subtrees(
                    inner,
                    &[
                        bare_input.raw() as i32,
                        li_survive.raw() as i32,
                        li_reparent.raw() as i32,
                    ],
                );
                // Unwrapped leaf element freed synchronously by plain fast path!
                assert!(dom.get_node(bare_input).is_none());

                // Reparent `span_reparent` back into `body` (no wrap/attach epoch change on orphans!).
                dom.append_child(body, span_reparent);
                super::super::table::wrapper_promote_nids(
                    inner,
                    &[span_reparent.raw() as i32],
                    Some((span_reparent.raw() as i32, w_sp_r)),
                );
            }
            for _ in 0..3 {
                scope.low_memory_notification();
            }
            assert!(super::super::table::drain_pending_gc(scope));
        });

        // `li_survive` kept alive by `span_survive` (which was armed in place without subtree walk).
        assert!(dom.get_node(li_survive).is_some());
        assert!(dom.get_node(span_survive).is_some());
        // `li_reparent` freed immediately on watch fast path while `span_reparent` survives in `body`!
        assert!(dom.get_node(li_reparent).is_none());
        assert!(dom.get_node(span_reparent).is_some());

        // Drop `keep_span` -> lazily-armed `span_survive` fires and frees `li_survive` subtree.
        drop(keep_span);
        vm.with_scope(|scope| {
            for _ in 0..3 {
                scope.low_memory_notification();
            }
            assert!(super::super::table::drain_pending_gc(scope));
        });
        assert!(dom.get_node(li_survive).is_none());
        assert!(dom.get_node(div_survive).is_none());
        assert!(dom.get_node(span_survive).is_none());
    }

    #[test]
    fn drain_without_needs_arm_does_not_orphan_unarmed_shadow_host() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let doc = dom.document();
        let body = mk_el(&dom, "body");
        dom.append_child(doc, body);

        let host = mk_el(&dom, "div");
        dom.append_child(body, host);
        let sr = dom
            .attach_shadow_root(host, diting_dom::ShadowRootMode::Open)
            .unwrap();
        let inner = mk_el(&dom, "em");
        dom.append_child(sr, inner);

        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));
        let mut keep_inner: Option<v8::Global<v8::Object>> = None;

        vm.with_scope(|scope| {
            super::super::table::sync_isolate_fast_ptrs(scope);
            {
                v8::scope!(let inner_sc, scope);
                let w_inner = v8::Object::new(inner_sc);
                keep_inner = Some(v8::Global::new(inner_sc, w_inner));
                super::super::table::wrapper_insert_strong(inner_sc, inner.raw() as i32, w_inner);
                dom.detach(host);
                wrapper_demote_nids(
                    inner_sc,
                    &[host.raw() as i32, sr.raw() as i32, inner.raw() as i32],
                );
            }
            // Simulate a synchronous drain triggered by `prune_dead_doc_root_nids_and_drain`
            // (where `needs_arm` is false) while `inner` is still live as an unarmed `Weak`.
            let _ = prune_dead_doc_root_nids_and_drain(scope, host.raw() as i32);
            assert_eq!(dom.shadow_root_count(), 1);
        });

        drop(keep_inner);
        vm.with_scope(|scope| {
            for _ in 0..3 {
                scope.low_memory_notification();
                let _ = super::super::table::drain_pending_gc(scope);
            }
        });
        assert_eq!(
            dom.shadow_root_count(),
            0,
            "detached shadow root must not be orphaned after a !arm_survivors drain"
        );
        assert!(dom.get_node(host).is_none());
    }

    #[test]
    fn wave19c_two_major_gc_grace_avoids_floating_garbage_weak_armed_and_reclaims_cleanly() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let doc = dom.document();
        let body = mk_el(&dom, "body");
        dom.append_child(doc, body);

        let li_float = mk_el(&dom, "li");
        let div_float = mk_el(&dom, "div");
        dom.append_child(li_float, div_float);
        dom.append_child(body, li_float);

        let li_rooted = mk_el(&dom, "li");
        let div_rooted = mk_el(&dom, "div");
        dom.append_child(li_rooted, div_rooted);
        dom.append_child(body, li_rooted);

        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));
        let mut keep_float: Option<v8::Global<v8::Object>> = None;
        let mut keep_rooted: Option<v8::Global<v8::Object>> = None;

        vm.with_scope(|scope| {
            super::super::table::sync_isolate_fast_ptrs(scope);
            {
                v8::scope!(let inner, scope);
                let wf = v8::Object::new(inner);
                let wr = v8::Object::new(inner);
                keep_float = Some(v8::Global::new(inner, wf));
                keep_rooted = Some(v8::Global::new(inner, wr));
                super::super::table::wrapper_insert_strong(inner, li_float.raw() as i32, wf);
                super::super::table::wrapper_insert_strong(inner, li_rooted.raw() as i32, wr);
                dom.detach(li_float);
                dom.detach(li_rooted);
                wrapper_demote_and_reclaim_subtrees(
                    inner,
                    &[li_float.raw() as i32, li_rooted.raw() as i32],
                );
            }
            // Run a real V8 GC and simulate `major_delta == 1` (single incremental
            // Mark-Sweep-Compact cycle, unlike `low_memory_notification` which loops
            // multiple Major GCs internally) while both wrappers are still alive.
            let prev_major =
                with_wrappers_ref(scope, |t| t.borrow().pending_gc.last_major_gen.get()).unwrap();
            scope.low_memory_notification();
            let _ = with_wrappers_ref(scope, |t| {
                if let Some(ep) = t.borrow().pending_gc.epochs.get() {
                    ep.major_gen.set(prev_major.wrapping_add(1));
                }
            });
            let _ = super::super::table::drain_pending_gc(scope);
            let diag1 = with_wrappers_ref(scope, |t| t.borrow().diag_summary()).unwrap();
            assert_eq!(
                diag1.4, 0,
                "1 Major GC must NOT prematurely arm floating-garbage watches into WeakArmed"
            );
            assert!(dom.get_node(li_float).is_some());
            assert!(dom.get_node(li_rooted).is_some());
        });

        // Floating garbage drops before Major GC #2 -> must die cleanly with 0 WeakArmed!
        drop(keep_float);
        vm.with_scope(|scope| {
            let prev_major =
                with_wrappers_ref(scope, |t| t.borrow().pending_gc.last_major_gen.get()).unwrap();
            scope.low_memory_notification();
            let _ = with_wrappers_ref(scope, |t| {
                if let Some(ep) = t.borrow().pending_gc.epochs.get() {
                    ep.major_gen.set(prev_major.wrapping_add(1));
                }
            });
            assert!(super::super::table::drain_pending_gc(scope));
            assert!(
                dom.get_node(li_float).is_none(),
                "floating garbage freed on Major GC #2 without ever arming"
            );
            assert!(dom.get_node(div_float).is_none());
            // Truly rooted watch survived 2 Major GCs -> NOW armed!
            assert!(dom.get_node(li_rooted).is_some());
            let diag2 = with_wrappers_ref(scope, |t| t.borrow().diag_summary()).unwrap();
            assert_eq!(
                diag2.4, 1,
                "genuinely rooted watch surviving 2 Major GCs must upgrade to WeakArmed"
            );
        });

        // Dropping the truly rooted watch reclaims it cleanly via its armed finalizer.
        drop(keep_rooted);
        vm.with_scope(|scope| {
            for _ in 0..2 {
                scope.low_memory_notification();
                let _ = super::super::table::drain_pending_gc(scope);
            }
        });
        assert!(dom.get_node(li_rooted).is_none());
        assert!(dom.get_node(div_rooted).is_none());
    }

    #[test]
    fn wave23b_finalizer_push_does_not_poison_minor_scavenge_arm_and_has_cr_watch_fast_reclaims() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let doc = dom.document();
        let body = mk_el(&dom, "body");
        dom.append_child(doc, body);

        let li_young = mk_el(&dom, "li");
        let div_young = mk_el(&dom, "div");
        dom.append_child(li_young, div_young);
        dom.append_child(body, li_young);

        let li_cr = mk_el(&dom, "li");
        let span_cr = mk_el(&dom, "span");
        dom.append_child(li_cr, span_cr);
        dom.append_child(body, li_cr);

        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));
        let mut keep_young: Option<v8::Global<v8::Object>> = None;

        vm.with_scope(|scope| {
            super::super::table::sync_isolate_fast_ptrs(scope);
            {
                v8::scope!(let inner, scope);
                // Seed a cross-realm attr so `has_cr == true` (multi-suite / iframe style attr).
                let win = v8::Object::new(inner);
                let pmap = v8::Map::new(inner);
                let rid =
                    super::super::creation_realm::register_creation_realm(inner, win, pmap);
                super::super::creation_realm::record_attr_creation_realm(
                    inner,
                    span_cr.raw() as i32,
                    "",
                    "style",
                    rid,
                );

                let wy = v8::Object::new(inner);
                keep_young = Some(v8::Global::new(inner, wy));
                super::super::table::wrapper_insert_strong(inner, li_young.raw() as i32, wy);

                let wcr = v8::Object::new(inner);
                super::super::table::wrapper_insert_strong(inner, li_cr.raw() as i32, wcr);

                dom.detach(li_young);
                dom.detach(li_cr);
                wrapper_demote_and_reclaim_subtrees(
                    inner,
                    &[li_young.raw() as i32, li_cr.raw() as i32],
                );
            }

            // Simulate an unrelated finalizer firing (or dead weak slot noticed in `table.get()`)
            // followed by a Minor Scavenge (`scavenge_gen += 1`, `major_delta == 0`).
            let _ = with_wrappers_ref(scope, |t| {
                let tbl = t.borrow();
                tbl.pending_gc.push_from_finalizer(999_999);
                if let Some(ep) = tbl.pending_gc.epochs.get() {
                    ep.scavenge_gen.set(ep.scavenge_gen.get().wrapping_add(1));
                }
            });
            let _ = super::super::table::drain_pending_gc(scope);
            let diag = with_wrappers_ref(scope, |t| t.borrow().diag_summary()).unwrap();
            assert_eq!(
                diag.4, 0,
                "push_from_finalizer + Minor Scavenge must NEVER prematurely arm major_age==0 watches"
            );
            assert!(dom.get_node(li_young).is_some());
        });

        // Drop `keep_young` and run full GC -> BOTH `li_young` and `li_cr` (with `has_cr == true`)
        // must be reclaimed cleanly along with `span_cr`'s attr creation realm!
        drop(keep_young);
        vm.with_scope(|scope| {
            for _ in 0..3 {
                scope.low_memory_notification();
                let _ = super::super::table::drain_pending_gc(scope);
            }
            let still_has_cr = with_wrappers_ref(scope, |t| {
                t.borrow().creation_realms.has_any_tracked_nodes_or_attrs()
            });
            assert_eq!(still_has_cr, Some(false));
        });
        assert!(dom.get_node(li_young).is_none());
        assert!(dom.get_node(div_young).is_none());
        assert!(dom.get_node(li_cr).is_none());
        assert!(dom.get_node(span_cr).is_none());
    }

    #[test]
    fn wave24d_pre_drain_reclaims_prior_gc_dead_without_aging_newly_detached_roots() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let doc = dom.document();
        let body = mk_el(&dom, "body");
        dom.append_child(doc, body);

        // Batch 1 (prior render): detached and left for GC to collect.
        let old_li = mk_el(&dom, "li");
        let old_div = mk_el(&dom, "div");
        dom.append_child(old_li, old_div);
        dom.append_child(body, old_li);

        // Batch 2 (current render): will be detached right AFTER GC fires.
        let new_li = mk_el(&dom, "li");
        let new_div = mk_el(&dom, "div");
        dom.append_child(new_li, new_div);
        dom.append_child(body, new_li);

        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));
        let mut keep_new: Option<v8::Global<v8::Object>> = None;

        vm.with_scope(|scope| {
            super::super::table::sync_isolate_fast_ptrs(scope);
            {
                v8::scope!(let inner, scope);
                let w_old = v8::Object::new(inner);
                super::super::table::wrapper_insert_strong(inner, old_li.raw() as i32, w_old);

                let w_new = v8::Object::new(inner);
                keep_new = Some(v8::Global::new(inner, w_new));
                super::super::table::wrapper_insert_strong(inner, new_li.raw() as i32, w_new);

                dom.detach(old_li);
                wrapper_demote_and_reclaim_subtrees(inner, &[old_li.raw() as i32]);
            }

            // Full GC kills `w_old` and advances both scavenge_gen and major_gc_gen.
            for _ in 0..3 {
                scope.low_memory_notification();
            }

            // Now detach `new_li` and call `wrapper_demote_and_reclaim_subtrees`:
            // pre-drain must reclaim `old_li` (via fused bulk_free) BEFORE demoting `new_li`,
            // so `new_li` enters unarmed_watches at scav_age==0, major_age==0 (NOT prematurely
            // scanned, aged, or promoted to WeakArmed by the GC that happened before its detach!).
            dom.detach(new_li);
            wrapper_demote_and_reclaim_subtrees(scope, &[new_li.raw() as i32]);

            // Verify `old_li` + `old_div` were reclaimed immediately in the fused bulk_free!
            assert!(dom.get_node(old_li).is_none());
            assert!(dom.get_node(old_div).is_none());
            // Verify `new_li` + `new_div` remain alive and at zero age (unarmed).
            assert!(dom.get_node(new_li).is_some());
            assert!(dom.get_node(new_div).is_some());
            let (new_watch_ages, armed_count) = with_wrappers_ref(scope, |t| {
                let tbl = t.borrow();
                let ages: Vec<(u8, u8)> = tbl
                    .pending_gc
                    .unarmed_watches
                    .borrow()
                    .iter()
                    .filter(|w| w.root == new_li.raw() as i32)
                    .map(|w| (w.scav_age, w.major_age))
                    .collect();
                (ages, tbl.diag_summary().4)
            })
            .unwrap();
            assert_eq!(new_watch_ages, vec![(0, 0)]);
            assert_eq!(armed_count, 0);
        });

        // Dropping `keep_new` + GC + drain must still reclaim `new_li` + `new_div` with zero leak.
        drop(keep_new);
        vm.with_scope(|scope| {
            for _ in 0..3 {
                scope.low_memory_notification();
                let _ = super::super::table::drain_pending_gc(scope);
            }
        });
        assert!(dom.get_node(new_li).is_none());
        assert!(dom.get_node(new_div).is_none());
    }
}
