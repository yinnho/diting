//! GC sweep & detached-wrapper demotion helpers for [`super::table::DomWrapperTable`].
//!
//! Split out of `dom_wrapper/table.rs` to keep `table.rs` well below the
//! 1,500-line cap while keeping all `RefCell` borrows strictly non-overlapping.

use std::collections::HashSet;
use v8::Local;

use super::table::{
    WrapperSlot, with_wrappers_ref, with_wrappers_ref_mut, wrapper_demote_nids,
    wrapper_promote_nids,
};
use crate::dom_direct::{DirectDom, with_dom_tree_ref};

pub(super) fn dom_subtree_root(dom: DirectDom<'_>, nid: i32) -> i32 {
    if nid < 0 {
        return nid;
    }
    let view = dom.0.read_view();
    let has_shadow = view.has_shadow_roots();
    let has_tmpl = view.has_template_hosts();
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

pub(super) fn collect_subtree_nids(dom: DirectDom<'_>, root: i32) -> Vec<i32> {
    if root < 0 {
        return Vec::new();
    }
    if dom.first_child(root) < 0 {
        let sr = dom.shadow_root_nid(root);
        let tc = dom.template_contents_existing(root);
        if sr < 0 && tc < 0 {
            return vec![root];
        }
    }
    let view = dom.0.read_view();
    let has_shadow = view.has_shadow_roots();
    let mut out = Vec::new();
    let mut stack = vec![diting_dom::NodeId::new(root as u32)];
    let mut seen = HashSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) || seen.len() > 200_000 {
            continue;
        }
        out.push(id.raw() as i32);
        let Some(node) = view.get(id) else {
            continue;
        };
        let mut child = node.first_child;
        while let Some(cid) = child {
            if cid == id {
                break;
            }
            stack.push(cid);
            child = view.get(cid).and_then(|n| n.next_sibling);
        }
        if has_shadow && let Some(sr) = view.shadow_root(id) {
            stack.push(sr);
        }
        if let diting_dom::NodeData::Element {
            template_contents: Some(tc),
            ..
        } = &node.data
        {
            stack.push(*tc);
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
        let nids = with_dom_tree_ref(scope, |dom| {
            dom.set_subdoc_root(nid, true);
            collect_subtree_nids(dom, nid)
        })
        .unwrap_or_else(|| vec![nid]);
        let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
            let mut t = tbl.borrow_mut();
            t.iframe_roots.insert(nid);
            t.doc_root_nids.insert(nid);
            t.promote_nids(scope, &nids, Some((nid, node)));
            if !t.is_live_ref(nid) {
                t.insert_strong(scope, nid, node);
            }
        });
    } else {
        let demote = with_dom_tree_ref(scope, |dom| {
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
            t.iframe_roots.remove(&nid);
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
            t.doc_root_nids.insert(nid);
        } else {
            t.doc_root_nids.remove(&nid);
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
    let Some(root) = with_dom_tree_ref(scope, |dom| dom_subtree_root(dom, nid)) else {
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
    let nids = with_dom_tree_ref(scope, |dom| collect_subtree_nids(dom, root_nid))
        .unwrap_or_else(|| vec![root_nid]);
    wrapper_promote_nids(scope, &nids, hint);
}

/// Promote all owned subtrees rooted at `roots` in a single `DomTree` read +
/// single `DomWrapperTable` borrow (used by `replaceChildren` bulk path).
pub(crate) fn wrapper_promote_subtrees(scope: &mut v8::PinScope<'_, '_>, roots: &[i32]) {
    if roots.is_empty() {
        return;
    }
    let all = with_dom_tree_ref(scope, |dom| {
        let mut out = Vec::with_capacity(roots.len());
        let mut seen = HashSet::new();
        for &r in roots {
            if r < 0 || !seen.insert(r) {
                continue;
            }
            for nid in collect_subtree_nids(dom, r) {
                out.push(nid);
            }
        }
        out
    })
    .unwrap_or_else(|| roots.to_vec());
    wrapper_promote_nids(scope, &all, None);
}

pub(crate) fn wrapper_demote_subtree_if_iframes(scope: &mut v8::PinScope<'_, '_>, root_nid: i32) {
    if root_nid < 0 || with_wrappers_ref(scope, |tbl| tbl.borrow().has_iframe_roots()) != Some(true)
    {
        return;
    }
    let nids = with_dom_tree_ref(scope, |dom| {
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
    {
        let tbl = state.dom_wrappers.borrow();
        if tbl.gc_defer_depth.get() > 0 || !tbl.has_pending_gc() {
            return false;
        }
    }
    let mut pending = state.dom_wrappers.borrow().take_pending_gc();
    if pending.is_empty() {
        return false;
    }
    let Some(dom_tree) = state.dom_tree.borrow().clone() else {
        return false;
    };
    let dom = DirectDom(&dom_tree);
    let mo_pinned = {
        let core = state.dom_core.borrow();
        if core.mo_has_pending_records() {
            let mut set = HashSet::new();
            if !core.mo_collect_pending_nids(&mut set) {
                // `mo_registry` is mutably borrowed up the stack; re-queue
                // `pending` and abort this drain so we never free an MO-pinned node.
                let tbl = state.dom_wrappers.borrow();
                if let Ok(mut q) = tbl.pending_gc.try_borrow_mut() {
                    q.extend(pending);
                    tbl.pending_gc_flag.set(true);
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
    let mut checked_roots: HashSet<i32> = HashSet::new();
    let mut freed_any = false;
    for nid in pending {
        if nid < 0 {
            continue;
        }
        if state.dom_wrappers.borrow_mut().is_live(nid) {
            continue;
        }
        let root = dom_subtree_root(dom, nid);
        if !checked_roots.insert(root) {
            continue;
        }
        if dom.is_connected(root) || state.dom_wrappers.borrow().is_iframe_root(root) {
            continue;
        }
        let any_live =
            state
                .dom_wrappers
                .borrow_mut()
                .has_live_in_subtree(dom, root, mo_pinned.as_ref());
        if !any_live {
            {
                let mut tbl = state.dom_wrappers.borrow_mut();
                if !tbl.doc_root_nids.is_empty() {
                    tbl.doc_root_nids.remove(&root);
                }
            }
            super::creation_realm::purge_subtree_creation_realms_for_state(state, dom, root);
            if dom.free_subtree(root) {
                freed_any = true;
            }
        } else if mo_pinned.is_some()
            && !state
                .dom_wrappers
                .borrow_mut()
                .has_live_in_subtree(dom, root, None)
        {
            deferred_mo.push(root);
        }
    }
    if freed_any {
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

    let to_demote = with_dom_tree_ref(scope, |dom| {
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
        let mut unmaterialized = Vec::new();
        for &nid in nids {
            if nid >= 0 && !t.is_live_ref(nid) {
                unmaterialized.push(nid);
            }
        }
        if !unmaterialized.is_empty()
            && let Ok(mut q) = t.pending_gc.try_borrow_mut()
        {
            q.extend(unmaterialized);
            t.pending_gc_flag.set(true);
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
    let all = with_dom_tree_ref(scope, |dom| {
        let mut out = Vec::with_capacity(roots.len());
        let mut seen = HashSet::new();
        for &r in roots {
            if r < 0 || !seen.insert(r) {
                continue;
            }
            for nid in collect_subtree_nids(dom, r) {
                out.push(nid);
            }
        }
        out
    })
    .unwrap_or_else(|| roots.to_vec());
    wrapper_demote_nids(scope, &all);
    queue_detached_roots_for_gc(scope, roots);
}

/// Enqueue unmaterialized detached subtree roots into `pending_gc` so
/// `drain_pending_gc` frees them once no wrappers or MO records pin them.
pub(crate) fn queue_detached_roots_for_gc(scope: &v8::PinScope<'_, '_>, roots: &[i32]) {
    if roots.is_empty() {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let mut to_queue = Vec::new();
        for &nid in roots {
            if nid >= 0 && !t.is_live_ref(nid) {
                to_queue.push(nid);
            }
        }
        if !to_queue.is_empty()
            && let Ok(mut q) = t.pending_gc.try_borrow_mut()
        {
            q.extend(to_queue);
            t.pending_gc_flag.set(true);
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
        let mut to_queue = Vec::new();
        for &nid in nids {
            if nid >= 0 && !t.is_live_ref(nid) {
                to_queue.push(nid);
            }
        }
        if !to_queue.is_empty()
            && let Ok(mut q) = t.pending_gc.try_borrow_mut()
        {
            q.extend(to_queue);
            t.pending_gc_flag.set(true);
        }
    });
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
