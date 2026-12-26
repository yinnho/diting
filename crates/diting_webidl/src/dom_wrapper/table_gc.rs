//! GC sweep & detached-wrapper demotion helpers for [`super::table::DomWrapperTable`].
//!
//! Split out of `dom_wrapper/table.rs` to keep `table.rs` well below the
//! 1,500-line cap while keeping all `RefCell` borrows strictly non-overlapping.

use std::collections::HashSet;

use super::table::{
    WrapperSlot, collect_subtree_nids, dom_subtree_root, with_wrappers_ref, with_wrappers_ref_mut,
    wrapper_demote_nids,
};
use crate::dom_direct::with_dom_tree_ref;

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
