// Scan-op family split out of dom_cmds.rs (god-file ratchet): the insertion/
// removal bookkeeping scans plus the MutationObserver emission helpers they
// share. Everything here is tree facts captured in the mutation crossing —
// the JS pipeline consumes the payloads, never re-walks the tree.

use diting_dom::{DomTree, NodeData, NodeId};

use super::dom::parse_nid;
use super::dom_scan::{scan_families, scan_insertion, scan_removal, shadow_conn};
use super::JsState;

/// Batch-flag suffix on a scan op's last argument (`nid\0b`): composite
/// mutations (fragment inserts, replaceChild, multi-node append/prepend)
/// suppress the per-step records — the JS orchestrator emits the single
/// combined record itself. The suppression rides the same crossing.
pub(crate) fn split_batch_arg(arg: &str) -> (&str, bool) {
    match arg.split_once('\0') {
        Some((nid, "b")) => (nid, true),
        _ => (arg, false),
    }
}

/// True when any observer is registered — the mutation ops gate their
/// pre-mutation capture on it so the unwatched fast path pays nothing.
pub(crate) fn mo_watching(gs: &JsState) -> bool {
    !gs.mo_registry.borrow().observers.is_empty()
}

/// Emit the move removal + insertion childList records of one scan-driven
/// insertion, in the spec order (removal at the old parent first). The mv
/// json is the pre-mutation capture move_removal_context made; insertion
/// siblings read post-mutation — the record's neighbours are the new ones.
pub(crate) fn mo_emit_insertion(
    gs: &JsState,
    dom: &DomTree,
    parent: NodeId,
    child: NodeId,
    mv: &Option<serde_json::Value>,
) -> bool {
    if !mo_watching(gs) {
        return false;
    }
    let mut matched = false;
    if let Some(arr) = mv.as_ref().and_then(|v| v.as_array()) {
        if arr.len() == 3 {
            let old_parent = NodeId::new(arr[0].as_u64().unwrap_or(0) as u32);
            let mv_prev = arr[1].as_u64().map(|x| NodeId::new(x as u32));
            let mv_next = arr[2].as_u64().map(|x| NodeId::new(x as u32));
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

/// Inject the arming flag into a scan payload (`{"s":…}` shape): `mo` tells
/// JS records were queued this crossing, so it arms the microtask flush.
pub(crate) fn payload_with_mo(payload: String, matched: bool) -> String {
    if matched && payload.starts_with('{') {
        let mut out = payload;
        out.insert_str(1, "\"mo\":true,");
        out
    } else {
        payload
    }
}

pub(crate) fn move_removal_context(dom: &DomTree, nid: NodeId) -> Option<serde_json::Value> {
    dom.get_node(nid).and_then(|n| {
        n.parent.map(|old_parent| {
            serde_json::json!([
                old_parent.index() as i32,
                n.prev_sibling.map(|s| s.index() as i32),
                n.next_sibling.map(|s| s.index() as i32),
            ])
        })
    })
}

pub(crate) fn append_child_scan(gs: &JsState, dom: &DomTree, arg1: &str, arg2: &str) -> String {
    let (child_arg, batch) = split_batch_arg(arg2);
    let (parent, child) = match (parse_nid(arg1), parse_nid(&child_arg.to_string())) {
        (Some(p), Some(c)) => (p, c),
        _ => return "false".into(),
    };
    let moved_conn = shadow_conn(dom, child);
    let mv = move_removal_context(dom, child);
    // Named registry (Phase 1): strip the moving subtree's membership
    // pre-mutation, re-evaluate post-mutation — moves, reparenting
    // into shadow trees and plain inserts all fall out of the pair.
    let mut nd = {
        let mut reg = gs.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        reg.unregister_subtree(dom, child)
    };
    dom.append_child(parent, child);
    nd.merge(gs.named_reg.borrow_mut().register_subtree(dom, child));
    let mo = !batch && mo_emit_insertion(gs, dom, parent, child, &mv);
    let payload = scan_insertion(dom, parent, child, moved_conn, &nd, &gs.ce_state.borrow());
    payload_with_mo(payload, mo)
}

pub(crate) fn insert_before_scan(gs: &JsState, dom: &DomTree, arg1: &str, arg2: &str) -> String {
    let (ref_arg, batch) = split_batch_arg(arg2);
    let (new_node, ref_node) = match (parse_nid(arg1), parse_nid(&ref_arg.to_string())) {
        (Some(n), Some(r)) => (n, r),
        _ => return "false".into(),
    };
    let moved_conn = shadow_conn(dom, new_node);
    let mv = move_removal_context(dom, new_node);
    let mut nd = {
        let mut reg = gs.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        reg.unregister_subtree(dom, new_node)
    };
    dom.insert_before(ref_node, new_node);
    nd.merge(gs.named_reg.borrow_mut().register_subtree(dom, new_node));
    let parent = dom
        .get_node(ref_node)
        .and_then(|n| n.parent)
        .unwrap_or(ref_node);
    let mo = !batch && mo_emit_insertion(gs, dom, parent, new_node, &mv);
    let payload = scan_insertion(
        dom,
        parent,
        new_node,
        moved_conn,
        &nd,
        &gs.ce_state.borrow(),
    );
    payload_with_mo(payload, mo)
}

pub(crate) fn remove_child_scan(gs: &JsState, dom: &DomTree, arg1: &str, arg2: &str) -> String {
    let child = match parse_nid(arg1) {
        Some(id) => id,
        None => return "false".into(),
    };
    let batch = arg2 == "b";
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
    dom.remove_child(child);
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
    let payload = scan_removal(dom, child, &nd, &gs.ce_state.borrow());
    payload_with_mo(payload, mo)
}

/// Standalone subtree scan for insertion paths whose mutation is not
/// a single append/insert (innerHTML import, parser-driven
/// construction): same payload shape as the insertion scan. Lets
/// every insertion pipeline caller retire its querySelectorAll
/// fallback.
pub(crate) fn scan_subtree(gs: &JsState, dom: &DomTree, arg1: &str) -> String {
    let nid = match parse_nid(arg1) {
        Some(id) => id,
        None => return "{}".into(),
    };
    let conn = dom
        .shadow_including_root(nid)
        .map(|r| {
            dom.with_node(r, |n| matches!(n.data, NodeData::Document))
                .unwrap_or(false)
        })
        .unwrap_or(false);
    scan_families(
        dom,
        nid,
        conn,
        false,
        &super::named_reg::NamedDelta::default(),
        &gs.ce_state.borrow(),
    )
}
