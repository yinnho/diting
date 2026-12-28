//! GC sweep & detached-wrapper demotion helpers for [`super::table::DomWrapperTable`].
//!
//! Split out of `dom_wrapper/table.rs` to keep `table.rs` well below the
//! 1,500-line cap while keeping all `RefCell` borrows strictly non-overlapping.

use std::cell::RefCell;
use std::collections::HashSet;
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;
use v8::Local;

/// Minimal non-cryptographic Fx-style hasher for internal `i32` node-ID sets
/// (avoids SipHash-1-3 overhead during `drain_pending_gc_for_state` sweeps).
#[derive(Default)]
struct FxIntHasher(u64);

impl Hasher for FxIntHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }
    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.0 = (self.0.rotate_left(5) ^ (i as u32 as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type FxIntSet = HashSet<i32, BuildHasherDefault<FxIntHasher>>;

use super::table::{
    DomWrapperTable, PENDING_GC_AUTO_BATCH, WrapperSlot, ensure_isolate_fast_ptrs_synced,
    fast_ptrs_from_iso, with_fast_dom_tree, with_fast_realm, with_wrappers_ref,
    with_wrappers_ref_mut, wrapper_demote_nids, wrapper_promote_nids,
};
use super::{KNOWN_HTML_TAGS, html_tag_pair, istr};
use crate::dom_direct::DirectDom;

impl DomWrapperTable {
    #[inline]
    pub(super) fn insert_iframe_root(&mut self, nid: i32) {
        self.iframe_roots.insert(nid);
        self.iframe_root_realms.remove(&nid);
        let len = self.iframe_roots.len();
        self.single_iframe_root = if len == 1 { nid } else { -2 };
    }

    #[inline]
    pub(super) fn remove_iframe_root(&mut self, nid: i32) {
        if self.iframe_roots.remove(&nid) {
            self.iframe_root_realms.remove(&nid);
            self.single_iframe_root = match self.iframe_roots.len() {
                0 => -1,
                1 => self.iframe_roots.iter().next().copied().unwrap_or(-1),
                _ => -2,
            };
        }
    }

    #[inline]
    pub(super) fn insert_doc_root_nid(&mut self, nid: i32) {
        self.doc_root_nids.insert(nid);
        let len = self.doc_root_nids.len();
        self.single_doc_root = if len == 1 { nid } else { -2 };
    }

    #[inline]
    pub(super) fn remove_doc_root_nid(&mut self, nid: i32) {
        if self.single_doc_root == -1 {
            return;
        }
        if self.single_doc_root >= 0 && self.single_doc_root != nid {
            return;
        }
        if self.doc_root_nids.remove(&nid) {
            self.single_doc_root = match self.doc_root_nids.len() {
                0 => -1,
                1 => self.doc_root_nids.iter().next().copied().unwrap_or(-1),
                _ => -2,
            };
        }
    }

    /// Remove a dead weak slot for an already-freed DOM node without ever arming.
    #[inline]
    pub(super) fn clear_dead_weak(&mut self, nid: i32) {
        if let Some(idx) = Self::dense_index(nid) {
            if let Some(slot_opt) = self.dense.get_mut(idx)
                && let Some((stored_nid, WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w))) =
                    slot_opt.as_ref()
                && *stored_nid == nid
                && w.is_empty()
            {
                *slot_opt = None;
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
            Some(WrapperSlot::WeakArmed(w)) => {
                if !w.is_empty() {
                    return true;
                }
                self.overflow.remove(&nid);
                return false;
            }
            Some(WrapperSlot::Weak(w)) => {
                if w.is_empty() {
                    self.overflow.remove(&nid);
                    return false;
                }
                if !arm_survivors {
                    return true;
                }
                let pg = Rc::clone(&self.pending_gc);
                Some(w.clone_with_guaranteed_finalizer(Box::new(move || {
                    diting_runtime::op_reg::guard_v8_boundary((), || {
                        pg.push_from_finalizer(nid);
                    });
                })))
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
            WrapperSlot::WeakArmed(w) => {
                if !w.is_empty() {
                    return true;
                }
                self.dense[idx] = None;
                false
            }
            WrapperSlot::Weak(w) => {
                if w.is_empty() {
                    self.dense[idx] = None;
                    return false;
                }
                if arm_survivors {
                    let pg = Rc::clone(&self.pending_gc);
                    let armed = w.clone_with_guaranteed_finalizer(Box::new(move || {
                        diting_runtime::op_reg::guard_v8_boundary((), || {
                            pg.push_from_finalizer(nid);
                        });
                    }));
                    self.dense[idx] = Some((nid, WrapperSlot::WeakArmed(armed)));
                }
                true
            }
        }
    }

    /// True if `nid` currently maps to a live wrapper. Cleans up dead weak
    /// slots in place; upgrades surviving unarmed `Weak` to `WeakArmed` ONLY
    /// when `arm_survivors` is true (a GC cycle actually fired since last drain).
    #[inline]
    pub(super) fn is_live_or_arm(&mut self, nid: i32, arm_survivors: bool) -> bool {
        if let Some(idx) = Self::dense_index(nid) {
            return idx < self.dense.len() && self.check_dense_slot(idx, nid, arm_survivors);
        }
        self.is_live_or_arm_overflow(nid, arm_survivors)
    }

    /// Stackless preorder live-wrapper scan over an already-borrowed `DomReadView`
    /// (zero heap allocation on plain subtrees even when unrelated shadow roots
    /// or `<template>` hosts exist elsewhere in `DomTree`), indexing `dense`
    /// directly so unmaterialized nodes (`None`) skip in one branch.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn has_live_in_subtree_view(
        &mut self,
        view: &diting_dom::DomReadView<'_>,
        root: i32,
        pinned: Option<&HashSet<i32>>,
        has_shadow: bool,
        has_tmpl: bool,
        arm_survivors: bool,
        mut visited_out: Option<&mut Vec<i32>>,
    ) -> bool {
        if root < 0 {
            return false;
        }
        let root_id = diting_dom::NodeId::new(root as u32);
        let dense_len = self.dense.len();
        let has_overflow = !self.overflow.is_empty();
        let cap = view.node_slot_count().min(200_000);
        let mut steps = 0usize;
        let mut extra_roots: Vec<diting_dom::NodeId> = Vec::new();
        let mut next_sub_root = Some(root_id);
        while let Some(sub_root) = next_sub_root {
            let mut cur = sub_root;
            loop {
                steps += 1;
                if steps > cap {
                    break;
                }
                let raw_u = cur.raw();
                let n = raw_u as i32;
                let idx = (raw_u as usize) & 0x00FF_FFFF;
                if idx < dense_len {
                    if self.dense[idx].is_some() && self.check_dense_slot(idx, n, arm_survivors) {
                        return true;
                    }
                } else if has_overflow && self.is_live_or_arm_overflow(n, arm_survivors) {
                    return true;
                }
                if let Some(p) = pinned
                    && p.contains(&n)
                {
                    return true;
                }
                if let Some(ref mut out) = visited_out {
                    out.push(n);
                }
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
                if let Some(child) = cur_node.first_child
                    && child != cur
                {
                    cur = child;
                    continue;
                }
                if cur == sub_root {
                    break;
                }
                if let Some(next) = cur_node.next_sibling
                    && next != cur
                {
                    cur = next;
                    continue;
                }
                let mut parent = cur_node.parent;
                loop {
                    let Some(p) = parent else {
                        cur = sub_root;
                        break;
                    };
                    if p == sub_root {
                        cur = sub_root;
                        break;
                    }
                    let Some(pnode) = view.get(p) else {
                        cur = sub_root;
                        break;
                    };
                    if let Some(next) = pnode.next_sibling
                        && next != p
                    {
                        cur = next;
                        break;
                    }
                    parent = pnode.parent.filter(|&gp| gp != p);
                }
                if cur == sub_root {
                    break;
                }
            }
            if steps > cap {
                break;
            }
            next_sub_root = extra_roots.pop();
        }
        false
    }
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
                if let Some(child) = cur_node.first_child
                    && child != cur
                {
                    cur = child;
                    continue;
                }
                if cur == sub_root {
                    break;
                }
                if let Some(next) = cur_node.next_sibling
                    && next != cur
                {
                    cur = next;
                    continue;
                }
                let mut parent = cur_node.parent;
                loop {
                    let Some(p) = parent else {
                        cur = sub_root;
                        break;
                    };
                    if p == sub_root {
                        cur = sub_root;
                        break;
                    }
                    let Some(pnode) = view.get(p) else {
                        cur = sub_root;
                        break;
                    };
                    if let Some(next) = pnode.next_sibling
                        && next != p
                    {
                        cur = next;
                        break;
                    }
                    parent = pnode.parent.filter(|&gp| gp != p);
                }
                if cur == sub_root {
                    break;
                }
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
        let is_xml_owner = crate::webidl::fetch::blob_form::get_prop(scope, node, "_ownerDoc")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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

pub(crate) fn drain_pending_gc_for_state(state: &crate::realm_state::WebidlRealmState) -> bool {
    let dead_c2d = crate::webidl::canvas::canvas2d_raster::take_dead_c2d_ids();
    if !dead_c2d.is_empty() {
        crate::webidl::canvas::canvas2d_raster::remove_c2d_native_batch(&dead_c2d);
        let mut tbl = state.dom_wrappers.borrow_mut();
        for id in dead_c2d {
            tbl.c2d_weaks.remove(&id);
        }
    }
    let arm_survivors = {
        let tbl = state.dom_wrappers.borrow();
        if tbl.gc_defer_depth.get() > 0 || !tbl.has_pending_gc() {
            return false;
        }
        tbl.pending_gc.needs_arm.replace(false)
    };
    let mut pending = state.dom_wrappers.borrow().take_pending_gc();
    if pending.is_empty() {
        return false;
    }
    let Some(dom_tree) = state.dom_tree.borrow().clone() else {
        return false;
    };
    let mo_pinned = {
        let core = state.dom_core.borrow();
        if core.mo_has_pending_records() {
            let mut set = HashSet::new();
            if !core.mo_collect_pending_nids(&mut set) {
                // `mo_registry` is mutably borrowed up the stack; re-queue
                // `pending` and abort this drain so we never free an MO-pinned node.
                let tbl = state.dom_wrappers.borrow();
                if let Ok(mut q) = tbl.pending_gc.queue.try_borrow_mut() {
                    q.extend(pending);
                    tbl.pending_gc.flag.set(true);
                    if arm_survivors {
                        tbl.pending_gc.needs_arm.set(true);
                        tbl.pending_gc.auto_drain_ready.set(true);
                    }
                }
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
    let mut deferred_mo: Vec<i32> = Vec::new();
    let mut checked_roots: FxIntSet =
        HashSet::with_capacity_and_hasher(pending.len().min(512), BuildHasherDefault::default());
    let mut roots_to_free: Vec<diting_dom::NodeId> = Vec::new();
    let mut cr_buf: Vec<i32> = Vec::new();
    {
        let view = dom_tree.read_view();
        let doc_nid = view.document().raw() as i32;
        let has_shadow = view.has_shadow_roots();
        let has_tmpl = view.has_template_hosts();
        let mut tbl = state.dom_wrappers.borrow_mut();
        let has_cr = tbl.creation_realms.has_any_tracked_nodes_or_attrs();
        let mut last_parent: i32 = -1;
        let mut last_root: i32 = -1;
        for nid in pending {
            if nid < 0 {
                continue;
            }
            let id = diting_dom::NodeId::new(nid as u32);
            let Some(node) = view.get(id) else {
                // Node already freed: clear any stale dead weak slot without arming.
                tbl.clear_dead_weak(nid);
                continue;
            };
            // Fast short-circuit for siblings/children of a root already checked
            // in this pass (skipping `is_live_or_arm`, ancestor walk, and hashing).
            if let Some(p) = node.parent {
                let p_raw = p.raw() as i32;
                if p_raw == last_parent || p_raw == last_root {
                    continue;
                }
            }
            if tbl.is_live_or_arm(nid, arm_survivors) {
                continue;
            }
            // Fast path for unnested detached leaves (works even when unrelated
            // shadow roots or `<template>` hosts exist elsewhere in `DomTree`).
            let plain_leaf = node.parent.is_none()
                && node.first_child.is_none()
                && (!has_shadow
                    || (view.shadow_root(id).is_none() && view.shadow_host(id).is_none()))
                && (!has_tmpl
                    || (view.template_host(id).is_none()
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
                    continue;
                }
                tbl.remove_doc_root_nid(nid);
                if has_cr {
                    tbl.creation_realms.purge_single_nid(nid);
                }
                roots_to_free.push(id);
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
            cr_buf.clear();
            let visited_arg = has_cr.then_some(&mut cr_buf);
            if !tbl.has_live_in_subtree_view(
                &view,
                root,
                mo_pinned.as_ref(),
                has_shadow,
                has_tmpl,
                arm_survivors,
                visited_arg,
            ) {
                tbl.remove_doc_root_nid(root);
                if has_cr {
                    tbl.creation_realms.purge_nids_slice(&cr_buf);
                }
                roots_to_free.push(diting_dom::NodeId::new(root as u32));
            } else if mo_pinned.is_some()
                && !tbl.has_live_in_subtree_view(
                    &view,
                    root,
                    None,
                    has_shadow,
                    has_tmpl,
                    arm_survivors,
                    None,
                )
            {
                deferred_mo.push(root);
            }
        }
    }
    let freed_any = if roots_to_free.is_empty() {
        false
    } else {
        dom_tree.free_detached_subtrees_bulk(&roots_to_free)
    };
    if freed_any {
        let purged_c2d =
            crate::webidl::canvas::canvas2d_raster::purge_dead_c2d_native_in_dom(&dom_tree);
        if !purged_c2d.is_empty() {
            let mut tbl = state.dom_wrappers.borrow_mut();
            for id in purged_c2d {
                tbl.c2d_weaks.remove(&id);
            }
        }
        let host = state.layout_host.borrow().clone();
        if let Some(host) = host {
            host.purge_dead_canvas_nodes(None);
        }
    }
    if !deferred_mo.is_empty() {
        let tbl = state.dom_wrappers.borrow();
        if let Ok(mut mo_q) = tbl.deferred_mo_gc.try_borrow_mut() {
            mo_q.extend(deferred_mo);
        };
    }
    freed_any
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
        for slot in t.dense.iter().flatten() {
            if matches!(slot.1, WrapperSlot::Strong(_)) {
                nids.push(slot.0);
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
        if let Ok(mut q) = t.pending_gc.queue.try_borrow_mut() {
            let before = q.len();
            for &nid in nids {
                if nid >= 0 && !t.is_live_ref(nid) {
                    q.push(nid);
                }
            }
            if q.len() > before {
                t.pending_gc.flag.set(true);
                if q.len() >= PENDING_GC_AUTO_BATCH {
                    t.pending_gc.auto_drain_ready.set(true);
                }
            }
        }
    });
}

/// Collect full owned subtrees (descendants + `ShadowRoot` + `<template>`
/// contents) for every detached root in `roots`, demote any `Strong` wrappers,
/// and queue unmaterialized roots for `drain_pending_gc`.
pub(crate) fn wrapper_demote_subtrees(scope: &mut v8::PinScope<'_, '_>, roots: &[i32]) {
    if roots.is_empty() {
        return;
    }
    let (all, watch_roots) = with_fast_dom_tree(scope, |dom| {
        let all = collect_subtrees_nids(dom, roots);
        let watch = if roots.len() > 1 {
            let rv = dom.0.read_view();
            let has_sh = rv.has_shadow_roots();
            let has_tm = rv.has_template_hosts();
            roots
                .iter()
                .copied()
                .filter(|&r| {
                    r >= 0
                        && rv.get(diting_dom::NodeId::new(r as u32)).is_some_and(|n| {
                            n.first_child.is_some()
                                || (has_sh
                                    && rv.shadow_root(diting_dom::NodeId::new(r as u32)).is_some())
                                || (has_tm
                                    && matches!(
                                        n.data,
                                        diting_dom::NodeData::Element {
                                            template_contents: Some(_),
                                            ..
                                        }
                                    ))
                        })
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        (all, watch)
    })
    .unwrap_or_else(|| (roots.to_vec(), Vec::new()));
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if roots.len() > 1 {
            let mut wr = watch_roots;
            for &r in roots {
                if r >= 0 && t.is_live_ref(r) && !wr.contains(&r) {
                    wr.push(r);
                }
            }
            t.demote_nids_with_roots(scope, &all, Some(&wr));
        } else {
            t.demote_nids_with_roots(scope, &all, Some(roots));
        }
    });
    queue_detached_roots_for_gc(scope, roots);
}

/// Cached per-realm `DOMParser` document `ObjectTemplate` (`0` = HTML, `1` = XML).
#[inline]
pub(crate) fn cached_dp_doc_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: usize,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    if slot == 1 {
        mark_non_html_doc_present(scope);
    }
    with_wrappers_ref(scope, |tbl| {
        tbl.borrow()
            .dp_doc_templates
            .get(slot)
            .and_then(|o| o.as_ref())
            .map(|(g, _)| Local::new(scope, g))
    })
    .flatten()
}

#[inline]
pub(crate) fn store_dp_doc_template(
    scope: &mut v8::PinScope<'_, '_>,
    slot: usize,
    tmpl: Local<'_, v8::ObjectTemplate>,
    alloc_fn: Local<'_, v8::Function>,
) {
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        if slot == 1 {
            t.has_non_html_doc = true;
        }
        if let Some(entry) = t.dp_doc_templates.get_mut(slot) {
            *entry = Some((
                v8::Global::new(scope, tmpl),
                v8::Global::new(scope, alloc_fn),
            ));
        }
    });
}

/// Cached internalized `"__parserScriptCeiling"` V8 string key for live
/// `HTMLCollection` / `NodeList` cache-stamp checks (eliminates hashing 21
/// bytes in V8's string table on every indexed read).
#[inline]
pub(crate) fn cached_parser_ceil_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Local<'s, v8::String> {
    if let Some(hit) = with_wrappers_ref(scope, |tbl| {
        tbl.borrow()
            .parser_ceil_key
            .as_ref()
            .map(|g| Local::new(scope, g))
    })
    .flatten()
    {
        return hit;
    }
    let key = super::istr(scope, b"__parserScriptCeiling");
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().parser_ceil_key = Some(v8::Global::new(scope, key));
    });
    key
}

#[inline]
fn alloc_and_store_hc_elem<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tbl: &RefCell<DomWrapperTable>,
    nid: i32,
    tag_id: u8,
    in_main_doc: bool,
    root_nid: i32,
) -> Option<Local<'s, v8::Object>> {
    let (tmpl, is_strong) = tbl.borrow().resolve_wrap_template_inner(
        scope,
        nid,
        tag_id,
        None,
        in_main_doc,
        root_nid,
    )?;
    let brand = super::dom_brand_with_tag(super::DOM_BRAND_ELEMENT | super::DOM_BRAND_HTML, tag_id);
    let el = super::alloc_dom_node_from_template(scope, tmpl, nid, brand)?;
    let mut t = tbl.borrow_mut();
    if is_strong {
        t.insert_strong(scope, nid, el);
    } else {
        t.insert_weak(scope, nid, el);
    }
    Some(el)
}

#[inline]
fn inspect_hc_tag_id(node: &diting_dom::tree::Node) -> Option<u8> {
    match &node.data {
        diting_dom::NodeData::Element { name, .. }
            if name.ns == diting_dom::diting_html5ever::ns!(html) && name.prefix.is_none() =>
        {
            let tid = super::known_html_tag_id(name.local.as_str());
            (!matches!(
                tid,
                0 | super::HTML_TAG_FORM | super::HTML_TAG_SELECT | super::HTML_TAG_SCRIPT
            ))
            .then_some(tid)
        }
        _ => None,
    }
}

/// Single-hop zero-TLS fast path for `HTMLCollection` indexed reads (`elems[i]`):
/// validates `(dom_ep, js_ep)` and `!is_connected(owner_nid)` in a SINGLE
/// `DomTree::read_view()` borrow, returning existing wrapper or lazy-minting in one pass.
#[inline]
pub(crate) fn hc_idx_lookup_or_wrap_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner_nid: i32,
    nid_opt: Option<i32>,
    s_dom: usize,
    s_js: usize,
    pack_ep: impl Fn(u64) -> usize,
) -> Option<Option<Local<'s, v8::Value>>> {
    let (st_ptr, w_ptr) = {
        let fp = fast_ptrs_from_iso(scope)?;
        if fp.has_membrane() {
            return None;
        }
        (fp.realm_state.get(), fp.wrappers.get())
    };
    if st_ptr.is_null() || w_ptr.is_null() {
        return None;
    }
    let st = unsafe { &*st_ptr };
    let tbl = unsafe { &*w_ptr };
    let dom_g = st.dom_tree.borrow();
    let dom = dom_g.as_ref()?;
    if pack_ep(DirectDom(dom).dom_mutation_epoch()) != s_dom
        || pack_ep(st.dom_core.borrow().mutation_epoch()) != s_js
    {
        return None;
    }
    let rv = dom.read_view();
    let doc_nid = rv.document().raw() as i32;
    let root_nid = dom_subtree_root_view(
        &rv,
        owner_nid,
        rv.has_shadow_roots(),
        rv.has_template_hosts(),
    );
    if root_nid == doc_nid {
        return None;
    }
    let Some(nid) = nid_opt else {
        return Some(None);
    };
    let fast_hit = tbl.borrow().get_ref(scope, nid);
    match fast_hit {
        Ok(Some(hit)) => return Some(Some(hit.into())),
        Err(()) => {
            if let Some(hit) = tbl.borrow_mut().get(scope, nid) {
                return Some(Some(hit.into()));
            }
        }
        Ok(None) => {}
    }
    let tag_id = inspect_hc_tag_id(rv.get(diting_dom::NodeId::new(nid as u32))?)?;
    drop(rv);
    drop(dom_g);
    alloc_and_store_hc_elem(scope, tbl, nid, tag_id, false, root_nid).map(|el| Some(el.into()))
}

/// Zero-`ContextScope`, zero-`drain_pending_gc` element wrapper for live `HTMLCollection`.
#[inline]
pub(crate) fn try_wrap_hc_elem_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
    owner_nid: i32,
) -> Option<Local<'s, v8::Object>> {
    let inspect = |dom: &diting_dom::DomTree| -> Option<(u8, bool, i32)> {
        let rv = dom.read_view();
        let tag_id = inspect_hc_tag_id(rv.get(diting_dom::NodeId::new(nid as u32))?)?;
        let doc_nid = rv.document().raw() as i32;
        let start = if owner_nid >= 0 && rv.get(diting_dom::NodeId::new(owner_nid as u32)).is_some()
        {
            owner_nid
        } else {
            nid
        };
        let root_nid =
            dom_subtree_root_view(&rv, start, rv.has_shadow_roots(), rv.has_template_hosts());
        Some((tag_id, root_nid == doc_nid, root_nid))
    };
    if let Some(fp) = fast_ptrs_from_iso(scope) {
        let (st_ptr, w_ptr) = (fp.realm_state.get(), fp.wrappers.get());
        if !st_ptr.is_null() && !w_ptr.is_null() {
            let (tag_id, in_main, root_nid) = {
                let dom_g = unsafe { &*st_ptr }.dom_tree.borrow();
                inspect(dom_g.as_ref()?)?
            };
            return alloc_and_store_hc_elem(
                scope,
                unsafe { &*w_ptr },
                nid,
                tag_id,
                in_main,
                root_nid,
            );
        }
    }
    let (tag_id, in_main, root_nid) = with_fast_dom_tree(scope, |h| inspect(h.0))??;
    with_wrappers_ref_mut(scope, |scope, tbl| {
        alloc_and_store_hc_elem(scope, tbl, nid, tag_id, in_main, root_nid)
    })
    .flatten()
}

/// Insert a weak wrapper for a brand-new iframe node AND record its creation
/// realm `rid` in a single `DomWrapperTable` borrow.
#[inline]
pub(crate) fn wrapper_insert_weak_with_realm(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
    rid: u32,
) {
    ensure_isolate_fast_ptrs_synced(scope);
    let need_drain = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if t.has_pending_gc_auto() {
            true
        } else {
            t.insert_weak(scope, nid, obj);
            if rid != 0 {
                t.creation_realms.set_node_realm(nid, rid);
            }
            false
        }
    });
    if need_drain == Some(true) {
        super::table::drain_pending_gc(scope);
        let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
            let mut t = tbl.borrow_mut();
            t.insert_weak(scope, nid, obj);
            if rid != 0 {
                t.creation_realms.set_node_realm(nid, rid);
            }
        });
    }
}

/// Enqueue unmaterialized detached subtree roots into `pending_gc` and drain
/// them at an existing mutation boundary (e.g. `innerHTML`) once enough roots
/// have accumulated or a V8 GC cycle has fired, avoiding per-call drain churn
/// on tiny `innerHTML` writes.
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

/// Enqueue unmaterialized detached subtree roots into `pending_gc` so
/// `drain_pending_gc` frees them once no wrappers or MO records pin them.
pub(crate) fn queue_detached_roots_for_gc(scope: &v8::PinScope<'_, '_>, roots: &[i32]) {
    if roots.is_empty() {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        if let Ok(mut q) = t.pending_gc.queue.try_borrow_mut() {
            let before = q.len();
            for &nid in roots {
                if nid >= 0 && !t.is_live_ref(nid) {
                    q.push(nid);
                }
            }
            if q.len() > before {
                t.pending_gc.flag.set(true);
                if q.len() >= PENDING_GC_AUTO_BATCH {
                    t.pending_gc.auto_drain_ready.set(true);
                }
            }
        }
    });
}

/// Zero-V8-FFI helper safe for V8 Fast API callbacks: enqueue unmaterialized
/// detached nodes into `pending_gc` using the active realm address.
pub(crate) fn queue_pending_gc_by_addr(addr: usize, nids: &[i32]) {
    if nids.is_empty() {
        return;
    }
    let _ = crate::realm_state::with_active_realm_addr(addr, |st| {
        let t = st.dom_wrappers.borrow();
        if let Ok(mut q) = t.pending_gc.queue.try_borrow_mut() {
            let before = q.len();
            for &nid in nids {
                if nid >= 0 && !t.is_live_ref(nid) {
                    q.push(nid);
                }
            }
            if q.len() > before {
                t.pending_gc.flag.set(true);
                if q.len() >= PENDING_GC_AUTO_BATCH {
                    t.pending_gc.auto_drain_ready.set(true);
                }
            }
        }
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

/// Return the count of `Strong` wrapper entries currently rooted in
/// `DomWrapperTable` for the active realm.
pub fn strong_wrapper_count(scope: &v8::PinScope<'_, '_>) -> usize {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let dense_n = t
            .dense
            .iter()
            .flatten()
            .filter(|(_, s)| matches!(s, WrapperSlot::Strong(_)))
            .count();
        let over_n = t
            .overflow
            .values()
            .filter(|s| matches!(s, WrapperSlot::Strong(_)))
            .count();
        dense_n + over_n
    })
    .unwrap_or(0)
}

#[inline]
pub(crate) fn mark_non_html_doc_present(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().has_non_html_doc = true;
    });
}

#[inline]
fn get_or_init_tag_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tbl: &RefCell<DomWrapperTable>,
    idx: usize,
    raw: &str,
    upper: bool,
) -> Local<'s, v8::String> {
    let hit = {
        let t = tbl.borrow();
        let vec = if upper {
            &t.upper_tag_strings
        } else {
            &t.lower_tag_strings
        };
        vec.get(idx)
            .and_then(|o| o.as_ref())
            .map(|g| Local::new(scope, g))
    };
    if let Some(s) = hit {
        return s;
    }
    let s = istr(scope, raw.as_bytes());
    let mut t = tbl.borrow_mut();
    let vec = if upper {
        &mut t.upper_tag_strings
    } else {
        &mut t.lower_tag_strings
    };
    if vec.len() <= idx {
        vec.resize_with(KNOWN_HTML_TAGS.len(), || None);
    }
    vec[idx] = Some(v8::Global::new(scope, s));
    s
}

#[inline]
pub(crate) fn cached_html_tag_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tag_id: u8,
    upper: bool,
) -> Option<Local<'s, v8::String>> {
    let (lower_s, upper_s) = html_tag_pair(tag_id)?;
    let raw = if upper { upper_s } else { lower_s };
    let idx = (tag_id - 1) as usize;
    let cached = with_wrappers_ref_mut(scope, |scope, tbl| {
        get_or_init_tag_str(scope, tbl, idx, raw, upper)
    });
    Some(cached.unwrap_or_else(|| istr(scope, raw.as_bytes())))
}

/// Merged single-hop fast path for `Element.prototype.tagName` / `nodeName` on
/// known HTML tags: hits in ONE `DomWrapperTable` borrow on both main documents
/// (`foreign_doc_state == 0`) AND HTML-only iframe realms (`foreign_doc_state == 1`
/// with no XML documents present).
#[inline]
pub(crate) fn cached_html_tag_str_if_main<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tag_id: u8,
) -> Option<Local<'s, v8::String>> {
    let (lower_s, upper_s) = html_tag_pair(tag_id)?;
    let idx = (tag_id - 1) as usize;
    let res = with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let (upper, check_xml) = if t.foreign_doc_state == 0 && t.main_doc_is_html >= 0 {
            (t.main_doc_is_html != 0, false)
        } else if !t.has_non_html_doc {
            if t.main_doc_is_html == 1 {
                (true, true)
            } else if t.main_doc_is_html < 0 {
                return Err(1u8);
            } else {
                return Err(0u8);
            }
        } else {
            return Err(0u8);
        };
        if check_xml && super::any_detached_xml_on_thread() {
            return Err(2u8);
        }
        let vec = if upper {
            &t.upper_tag_strings
        } else {
            &t.lower_tag_strings
        };
        if let Some(Some(g)) = vec.get(idx) {
            return Ok(Local::new(scope, g));
        }
        drop(t);
        let raw = if upper { upper_s } else { lower_s };
        Ok(get_or_init_tag_str(scope, tbl, idx, raw, upper))
    })?;
    match res {
        Ok(s) => Some(s),
        Err(0) => None,
        Err(code) => cached_html_tag_str_if_main_slow(scope, idx, upper_s, code),
    }
}

#[inline(never)]
fn cached_html_tag_str_if_main_slow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    idx: usize,
    upper_s: &str,
    code: u8,
) -> Option<Local<'s, v8::String>> {
    if super::any_detached_xml_on_thread()
        && with_fast_dom_tree(scope, |h| super::tree_has_detached_xml(h.0.tree_id()))
            .unwrap_or(true)
    {
        return None;
    }
    if code == 1 {
        if with_fast_realm(scope, |st| st.layout_host.borrow().is_some()) != Some(true) {
            return None;
        }
        let g = scope.get_current_context().global(scope);
        let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, g)
            .unwrap_or(g);
        if !crate::webidl::dom::domcore_node::main_doc_is_html_fast(scope, top_g) {
            return None;
        }
    }
    with_wrappers_ref_mut(scope, |scope, tbl| {
        get_or_init_tag_str(scope, tbl, idx, upper_s, true)
    })
}

const NODE_NAME_SLOT_BYTES: [&[u8]; 5] = [
    b"#text",
    b"#comment",
    b"#document",
    b"#document-fragment",
    b"#cdata-section",
];

#[inline]
pub(crate) fn cached_node_name_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: usize,
) -> Local<'s, v8::String> {
    let bytes = NODE_NAME_SLOT_BYTES[slot];
    if let Some(s) = with_wrappers_ref_mut(scope, |scope, tbl| {
        if let Some(g) = tbl.borrow().node_name_strings[slot].as_ref() {
            return Local::new(scope, g);
        }
        let s = super::istr(scope, bytes);
        tbl.borrow_mut().node_name_strings[slot] = Some(v8::Global::new(scope, s));
        s
    }) {
        return s;
    }
    super::istr(scope, bytes)
}
