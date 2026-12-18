// Scan-op family split out of dom_cmds.rs (god-file ratchet): the insertion/
// removal bookkeeping scans plus the MutationObserver emission helpers they
// share. Phase 6 刀2: the family peeled out of the op_dom string multiplexer
// into typed ops — nid args cross as i32/bool, the payload crosses as one
// binary buffer (layout below) instead of a serde_json string the JS side
// re-parsed per crossing. Everything here is tree facts captured in the
// mutation crossing — the JS pipeline consumes the payload, never re-walks.

use diting_dom::{DomTree, NodeData, NodeId};

use super::dom_scan::{
    diff_shadow_slots, scan_families, scan_insertion, scan_removal, shadow_conn,
    snapshot_affected_shadow_slots, ScanPayload,
};
use super::{JsState, SharedState};

/// True when any observer is registered — the mutation ops gate their
/// pre-mutation capture on it so the unwatched fast path pays nothing.
pub(crate) fn mo_watching(gs: &JsState) -> bool {
    !gs.mo_registry.borrow().observers.is_empty()
}

/// Pre-mutation capture of a moved node's removal context: (old parent,
/// prev sibling, next sibling). None when parentless (fresh insert).
fn move_removal_context(
    dom: &DomTree,
    nid: NodeId,
) -> Option<(NodeId, Option<NodeId>, Option<NodeId>)> {
    dom.get_node(nid).and_then(|n| {
        n.parent
            .map(|old_parent| (old_parent, n.prev_sibling, n.next_sibling))
    })
}

/// Emit the move removal + insertion childList records of one scan-driven
/// insertion, in the spec order (removal at the old parent first).
fn mo_emit_insertion(
    gs: &JsState,
    dom: &DomTree,
    parent: NodeId,
    child: NodeId,
    mv: Option<(NodeId, Option<NodeId>, Option<NodeId>)>,
) -> bool {
    if !mo_watching(gs) {
        return false;
    }
    let mut matched = false;
    if let Some((old_parent, mv_prev, mv_next)) = mv {
        matched |= super::mo::mo_emit(
            gs,
            dom,
            "childList",
            old_parent,
            &[],
            &[child],
            None,
            None,
            mv_prev,
            mv_next,
        );
    }
    let (prev, next) = dom
        .get_node(child)
        .map(|n| (n.prev_sibling, n.next_sibling))
        .unwrap_or((None, None));
    matched |= super::mo::mo_emit(
        gs,
        dom,
        "childList",
        parent,
        &[child],
        &[],
        None,
        None,
        prev,
        next,
    );
    matched
}

// ---- shared mutation logic -----------------------------------------------

fn custom_elements_active(gs: &JsState) -> bool {
    gs.ce_observed
        .borrow()
        .values()
        .any(|names| !names.is_empty())
}

fn detached_scan_payload(moved_conn: bool, nd: &super::named_reg::NamedDelta) -> ScanPayload {
    ScanPayload {
        conn: false,
        moved_conn,
        nd: nd.touched.clone(),
        ..ScanPayload::default()
    }
}

fn register_connected_meta_csp(gs: &JsState, dom: &DomTree, parent: NodeId, inserted: NodeId) {
    let parent_is_head = dom
        .with_node(parent, |n| {
            n.as_element()
                .is_some_and(|name| name.local.as_str().eq_ignore_ascii_case("head"))
        })
        .unwrap_or(false);
    let inserted_is_head_or_frag = dom
        .with_node(inserted, |n| match &n.data {
            NodeData::DocumentFragment => true,
            NodeData::Element { name, .. } => name.local.as_str().eq_ignore_ascii_case("head"),
            _ => false,
        })
        .unwrap_or(false);
    if !parent_is_head && !inserted_is_head_or_frag {
        return;
    }
    for nid in dom.descendants(inserted) {
        let content_opt = dom
            .with_node(nid, |n| {
                let name = n.as_element()?;
                if !name.local.as_str().eq_ignore_ascii_case("meta") {
                    return None;
                }
                let he = n.get_attribute("http-equiv")?;
                if !he.trim().eq_ignore_ascii_case("content-security-policy") {
                    return None;
                }
                n.get_attribute("content")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .flatten();
        if let Some(content) = content_opt {
            // HTML §4.2.5.3: only `<meta http-equiv="Content-Security-Policy">` inside `<head>` applies.
            let mut in_head = parent_is_head;
            if !in_head {
                let mut cur = dom.with_node(nid, |n| n.parent).flatten();
                while let Some(anc) = cur {
                    if dom
                        .with_node(anc, |n| {
                            n.as_element()
                                .is_some_and(|el| el.local.as_str().eq_ignore_ascii_case("head"))
                        })
                        .unwrap_or(false)
                    {
                        in_head = true;
                        break;
                    }
                    cur = dom.with_node(anc, |n| n.parent).flatten();
                }
            }
            if in_head {
                gs.csp.borrow_mut().add_meta_content(&content);
            }
        }
    }
}

fn is_select_or_optgroup(dom: &DomTree, nid: NodeId) -> bool {
    dom.with_node(nid, |n| {
        n.as_element()
            .is_some_and(|el| matches!(el.local.as_str(), "select" | "optgroup"))
    })
    .unwrap_or(false)
}

fn is_base_el(dom: &DomTree, nid: NodeId) -> bool {
    dom.with_node(nid, |n| {
        n.as_element().is_some_and(|el| el.local.as_str() == "base")
    })
    .unwrap_or(false)
}

fn subtree_has_details(dom: &DomTree, root: NodeId) -> bool {
    for nid in std::iter::once(root).chain(dom.descendants_iter(root)) {
        if dom
            .with_node(nid, |n| {
                n.as_element()
                    .is_some_and(|el| el.local.as_str() == "details")
            })
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

fn append_scan_impl(
    gs: &JsState,
    dom: &DomTree,
    parent: NodeId,
    child: NodeId,
    batch: bool,
) -> ScanPayload {
    let moved_conn = shadow_conn(dom, child);
    let parent_conn = shadow_conn(dom, parent);
    let deep_scan = parent_conn || mo_watching(gs) || custom_elements_active(gs);
    let mv = move_removal_context(dom, child);
    // Named registry (Phase 1): strip the moving subtree's membership
    // pre-mutation, re-evaluate post-mutation — moves, reparenting
    // into shadow trees and plain inserts all fall out of the pair.
    let mut nd = {
        let mut reg = gs.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        if mv.is_some() && moved_conn {
            reg.unregister_subtree(dom, child)
        } else {
            super::named_reg::NamedDelta::default()
        }
    };
    let mut slot_roots = vec![parent, child];
    if let Some((old_p, _, _)) = mv {
        slot_roots.push(old_p);
    }
    let slot_before = snapshot_affected_shadow_slots(dom, &slot_roots);
    dom.append_child(parent, child);
    let sc = diff_shadow_slots(dom, slot_before, &[parent, child]);
    super::dom_cmds::invalidate_style_elem_cssom(gs, dom, parent);
    if parent_conn {
        nd.merge(gs.named_reg.borrow_mut().register_subtree(dom, child));
        if !moved_conn {
            register_connected_meta_csp(gs, dom, parent, child);
        }
    }
    let mo = !batch && mo_emit_insertion(gs, dom, parent, child, mv);
    let mut payload = if deep_scan {
        scan_insertion(dom, parent, child, moved_conn, &nd, &gs.ce_state.borrow())
    } else {
        let mut p = detached_scan_payload(moved_conn, &nd);
        p.has_details = subtree_has_details(dom, child);
        p
    };
    payload.mo = mo;
    payload.sc = sc;
    payload.select_parent = is_select_or_optgroup(dom, parent);
    if !payload.has_base {
        payload.has_base = is_base_el(dom, child);
    }
    if parent_conn {
        payload.has_csp = !gs.csp.borrow().is_empty();
    }
    payload
}

fn insert_before_scan_impl(
    gs: &JsState,
    dom: &DomTree,
    new_node: NodeId,
    ref_node: NodeId,
    batch: bool,
) -> ScanPayload {
    let moved_conn = shadow_conn(dom, new_node);
    let parent = dom
        .with_node(ref_node, |n| n.parent)
        .flatten()
        .unwrap_or(ref_node);
    let parent_conn = shadow_conn(dom, parent);
    let deep_scan = parent_conn || mo_watching(gs) || custom_elements_active(gs);
    let mv = move_removal_context(dom, new_node);
    let mut nd = {
        let mut reg = gs.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        if mv.is_some() && moved_conn {
            reg.unregister_subtree(dom, new_node)
        } else {
            super::named_reg::NamedDelta::default()
        }
    };
    let mut slot_roots = vec![parent, new_node];
    if let Some((old_p, _, _)) = mv {
        slot_roots.push(old_p);
    }
    let slot_before = snapshot_affected_shadow_slots(dom, &slot_roots);
    dom.insert_before(ref_node, new_node);
    let sc = diff_shadow_slots(dom, slot_before, &[parent, new_node]);
    super::dom_cmds::invalidate_style_elem_cssom(gs, dom, parent);
    if parent_conn {
        nd.merge(gs.named_reg.borrow_mut().register_subtree(dom, new_node));
        if !moved_conn {
            register_connected_meta_csp(gs, dom, parent, new_node);
        }
    }
    let mo = !batch && mo_emit_insertion(gs, dom, parent, new_node, mv);
    let mut payload = if deep_scan {
        scan_insertion(
            dom,
            parent,
            new_node,
            moved_conn,
            &nd,
            &gs.ce_state.borrow(),
        )
    } else {
        let mut p = detached_scan_payload(moved_conn, &nd);
        p.has_details = subtree_has_details(dom, new_node);
        p
    };
    payload.mo = mo;
    payload.sc = sc;
    payload.select_parent = is_select_or_optgroup(dom, parent);
    if !payload.has_base {
        payload.has_base = is_base_el(dom, new_node);
    }
    if parent_conn {
        payload.has_csp = !gs.csp.borrow().is_empty();
    }
    payload
}

fn remove_scan_impl(gs: &JsState, dom: &DomTree, child: NodeId, batch: bool) -> ScanPayload {
    // Removal record context is pre-removal: parent, neighbours.
    let watching = mo_watching(gs);
    let (rm_parent, rm_prev, rm_next) = if watching {
        dom.get_node(child)
            .map(|n| (n.parent, n.prev_sibling, n.next_sibling))
            .unwrap_or((None, None, None))
    } else {
        (None, None, None)
    };
    {
        let mut reg = gs.named_reg.borrow_mut();
        reg.ensure_primed(dom);
    }
    let parent_before = dom.with_node(child, |n| n.parent).flatten();
    let mut slot_roots = vec![child];
    if let Some(p) = parent_before {
        slot_roots.push(p);
    }
    let slot_before = snapshot_affected_shadow_slots(dom, &slot_roots);
    dom.remove_child(child);
    let sc = diff_shadow_slots(dom, slot_before, &slot_roots);
    if let Some(p) = parent_before {
        super::dom_cmds::invalidate_style_elem_cssom(gs, dom, p);
    }
    let mo = watching
        && !batch
        && rm_parent
            .map(|p| {
                super::mo::mo_emit(
                    gs,
                    dom,
                    "childList",
                    p,
                    &[],
                    &[child],
                    None,
                    None,
                    rm_prev,
                    rm_next,
                )
            })
            .unwrap_or(false);
    // The subtree's internal edges survive detachment, so the strip
    // walks the same nodes the pre-removal tree had.
    let nd = gs.named_reg.borrow_mut().unregister_subtree(dom, child);
    let mut payload = scan_removal(dom, child, &nd, &gs.ce_state.borrow());
    payload.mo = mo;
    payload.sc = sc;
    payload.select_parent = parent_before.is_some_and(|p| is_select_or_optgroup(dom, p));
    payload
}

// ---- typed ops -------------------------------------------------------------

/// Anti-panic boundary shared with op_dom: a panic unwinding into v8's FFI
/// frame is a process abort — degrade to the empty scan (all-empty arrays
/// read as a no-op payload, never a throw) for that call.
fn scan_guard(f: impl FnOnce() -> ScanPayload + std::panic::UnwindSafe) -> ScanPayload {
    std::panic::catch_unwind(f).unwrap_or_default()
}

pub(super) fn scan_append_shared(
    shared: &SharedState,
    parent: i32,
    child: i32,
    batch: bool,
) -> ScanPayload {
    scan_guard(std::panic::AssertUnwindSafe(|| {
        let gs = shared.borrow();
        let Some(dom) = &gs.dom else {
            return ScanPayload::default();
        };
        let parent_id = NodeId::new(parent.max(0) as u32);
        let child_id = NodeId::new(child.max(0) as u32);
        #[cfg(feature = "screenshot")]
        if dom.is_connected(parent_id) || dom.is_connected(child_id) {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
        append_scan_impl(&gs, dom, parent_id, child_id, batch)
    }))
}

pub(super) fn scan_insert_before_shared(
    shared: &SharedState,
    new_node: i32,
    ref_node: i32,
    batch: bool,
) -> ScanPayload {
    scan_guard(std::panic::AssertUnwindSafe(|| {
        let gs = shared.borrow();
        let Some(dom) = &gs.dom else {
            return ScanPayload::default();
        };
        let new_id = NodeId::new(new_node.max(0) as u32);
        let ref_id = NodeId::new(ref_node.max(0) as u32);
        #[cfg(feature = "screenshot")]
        if dom.is_connected(ref_id) || dom.is_connected(new_id) {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
        insert_before_scan_impl(&gs, dom, new_id, ref_id, batch)
    }))
}

pub(super) fn scan_remove_shared(
    shared: &SharedState,
    child: i32,
    expected_parent: i32,
    batch: bool,
) -> Option<ScanPayload> {
    let mut not_child = false;
    let payload = scan_guard(std::panic::AssertUnwindSafe(|| {
        let gs = shared.borrow();
        let Some(dom) = &gs.dom else {
            return ScanPayload::default();
        };
        let child_id = NodeId::new(child.max(0) as u32);
        if expected_parent >= 0 {
            let actual_p = dom.with_node(child_id, |n| n.parent).flatten();
            if actual_p != Some(NodeId::new(expected_parent as u32)) {
                not_child = true;
                return ScanPayload::default();
            }
        }
        #[cfg(feature = "screenshot")]
        if dom.is_connected(child_id) {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
        remove_scan_impl(&gs, dom, child_id, batch)
    }));
    if not_child {
        None
    } else {
        Some(payload)
    }
}

pub(super) fn scan_subtree_shared(shared: &SharedState, nid: i32) -> ScanPayload {
    scan_guard(std::panic::AssertUnwindSafe(|| {
        let gs = shared.borrow();
        let Some(dom) = &gs.dom else {
            return ScanPayload::default();
        };
        let nid = NodeId::new(nid.max(0) as u32);
        let conn = dom
            .shadow_including_root(nid)
            .is_some_and(|r| r == dom.document());
        let ce_states = gs.ce_state.borrow();
        scan_families(
            dom,
            nid,
            conn,
            false,
            &super::named_reg::NamedDelta::default(),
            &ce_states,
        )
    }))
}
