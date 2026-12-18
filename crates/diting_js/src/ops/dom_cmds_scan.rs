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
    let has_shadow_roots = dom.read_view().has_shadow_roots();
    let (moved_conn, parent_conn) = if has_shadow_roots {
        (shadow_conn(dom, child), shadow_conn(dom, parent))
    } else {
        (dom.is_connected(child), dom.is_connected(parent))
    };
    let watching = mo_watching(gs);
    let deep_scan = parent_conn || watching || custom_elements_active(gs);
    let mv = move_removal_context(dom, child);
    // Named registry (Phase 1): strip the moving subtree's membership
    // pre-mutation, re-evaluate post-mutation — moves, reparenting
    // into shadow trees and plain inserts all fall out of the pair.
    let mut nd = if (mv.is_some() && moved_conn) || parent_conn {
        let mut reg = gs.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        if mv.is_some() && moved_conn {
            reg.unregister_subtree(dom, child)
        } else {
            super::named_reg::NamedDelta::default()
        }
    } else {
        super::named_reg::NamedDelta::default()
    };
    let slot_before = if has_shadow_roots {
        let mut slot_roots = vec![parent, child];
        if let Some((old_p, _, _)) = mv {
            slot_roots.push(old_p);
        }
        snapshot_affected_shadow_slots(dom, &slot_roots)
    } else {
        Vec::new()
    };
    dom.append_child(parent, child);
    let sc = if has_shadow_roots {
        diff_shadow_slots(dom, slot_before, &[parent, child])
    } else {
        Vec::new()
    };
    let (parent_is_style, select_parent) = dom
        .with_node(parent, |n| {
            n.as_element().map_or((false, false), |el| {
                let l = el.local.as_str();
                (l == "style", matches!(l, "select" | "optgroup"))
            })
        })
        .unwrap_or((false, false));
    if parent_is_style {
        super::dom_cmds::invalidate_style_elem_cssom(gs, dom, parent);
    }
    if parent_conn {
        nd.merge(gs.named_reg.borrow_mut().register_subtree(dom, child));
        if !moved_conn {
            register_connected_meta_csp(gs, dom, parent, child);
        }
    }
    let mo = !batch && watching && mo_emit_insertion(gs, dom, parent, child, mv);
    let mut payload = if deep_scan {
        scan_insertion(dom, parent, child, moved_conn, &nd, &gs.ce_state.borrow())
    } else {
        let mut p = detached_scan_payload(moved_conn, &nd);
        let (child_has_kids, child_is_details, child_is_base) = dom
            .with_node(child, |n| {
                let has_kids = n.first_child.is_some();
                let (det, base) = n.as_element().map_or((false, false), |el| {
                    let l = el.local.as_str();
                    (l == "details", l == "base")
                });
                (has_kids, det, base)
            })
            .unwrap_or((false, false, false));
        p.has_details = child_is_details || (child_has_kids && subtree_has_details(dom, child));
        p.has_base = child_is_base;
        p
    };
    payload.mo = mo;
    payload.sc = sc;
    payload.select_parent = select_parent;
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

/// Bulk-append all children of a plain `DocumentFragment` into a native
/// `DomTree` Element or DocumentFragment in one tight Rust pass.
///
/// Returns `None` (BEFORE mutating anything!) whenever any complex subsystem
/// (MutationObserver, Shadow DOM, CSP, `<select>`/`<script>`/`<style>` parent,
/// or any `<script>`/`<link>`/`<style>`/`<iframe>`/`<frame>`/`<base>`/`<details>`/
/// `<input>`/custom-element/invalid descendant) is involved so the caller falls
/// back to the full general fragment loop with 100% identical semantics.
pub(super) fn append_fragment_bulk_shared(
    shared: &SharedState,
    parent: i32,
    frag: i32,
) -> Option<diting_runtime::dom_host::DomBulkInsertResult> {
    if parent < 0 || frag < 0 || parent == frag {
        return None;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let gs = shared.borrow();
        let dom = gs.dom.as_ref()?;
        if mo_watching(&gs) {
            return None;
        }
        let parent_id = NodeId::new(parent as u32);
        let frag_id = NodeId::new(frag as u32);

        let (parent_conn, kids, promote_nids, has_named) = {
            let view = dom.read_view();
            if view.has_shadow_roots() {
                return None;
            }
            let pnode = view.get(parent_id)?;
            match &pnode.data {
                NodeData::Element { name, .. } => {
                    if matches!(
                        name.local.as_str(),
                        "select" | "optgroup" | "script" | "style"
                    ) {
                        return None;
                    }
                }
                NodeData::DocumentFragment => {}
                _ => return None,
            }
            let fnode = view.get(frag_id)?;
            if !matches!(fnode.data, NodeData::DocumentFragment) {
                return None;
            }
            let parent_conn = view.is_connected(parent_id);
            if parent_conn && !gs.csp.borrow().is_empty() {
                return None;
            }
            let ce_active = custom_elements_active(&gs);
            let cap = view.node_slot_count();
            // Collect parent's ancestor chain once (usually depth <= 16) for O(1)
            // hierarchy cycle checks against frag and every moved child.
            let mut parent_ancestors = Vec::with_capacity(16);
            let mut anc = Some(parent_id);
            let mut anc_steps = 0usize;
            while let Some(a) = anc {
                if a == frag_id {
                    return None;
                }
                parent_ancestors.push(a);
                anc_steps += 1;
                if anc_steps > cap {
                    return None;
                }
                anc = view.get(a).and_then(|n| n.parent);
            }
            let Some(first_kid) = fnode.first_child else {
                return Some(diting_runtime::dom_host::DomBulkInsertResult {
                    conn: parent_conn,
                    promote_nids: Vec::new(),
                    nd: Vec::new(),
                    moved_any: false,
                });
            };
            let mut kids = Vec::new();
            let mut promote_nids = Vec::new();
            let mut stack = Vec::new();
            let mut has_named = false;
            let mut cur_kid = Some(first_kid);
            let mut total_visited = 0usize;
            while let Some(kid) = cur_kid {
                let knode = view.get(kid)?;
                match &knode.data {
                    NodeData::Element { .. }
                    | NodeData::Text { .. }
                    | NodeData::Comment { .. }
                    | NodeData::ProcessingInstruction { .. } => {}
                    _ => return None,
                }
                if parent_ancestors.contains(&kid) {
                    return None;
                }
                kids.push(kid);
                // Preorder walk of `kid`'s subtree to validate & gather promote list.
                stack.push(kid);
                while let Some(nid) = stack.pop() {
                    total_visited += 1;
                    if total_visited > cap {
                        return None;
                    }
                    let node = view.get(nid)?;
                    if parent_conn {
                        promote_nids.push(nid.raw() as i32);
                    }
                    if let NodeData::Element { name, attrs, .. } = &node.data {
                        let local = name.local.as_str();
                        if matches!(
                            local,
                            "script"
                                | "link"
                                | "style"
                                | "iframe"
                                | "frame"
                                | "base"
                                | "details"
                                | "input"
                        ) || local.contains('-')
                        {
                            return None;
                        }
                        if ce_active && attrs.iter().any(|a| a.name.local.as_str() == "is") {
                            return None;
                        }
                        if parent_conn && !has_named {
                            for a in attrs {
                                let an = a.name.local.as_str();
                                if (an == "id" || an == "name") && !a.value.is_empty() {
                                    has_named = true;
                                    break;
                                }
                            }
                        }
                    }
                    // Push children in reverse so stack pops in preorder.
                    if let Some(last) = node.last_child {
                        let mut c = Some(last);
                        let mut c_steps = 0usize;
                        while let Some(cid) = c {
                            stack.push(cid);
                            c_steps += 1;
                            if c_steps > cap {
                                return None;
                            }
                            c = view.get(cid).and_then(|n| n.prev_sibling);
                        }
                    }
                }
                cur_kid = knode.next_sibling;
            }
            (parent_conn, kids, promote_nids, has_named)
        };

        #[cfg(feature = "screenshot")]
        if parent_conn {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
        for &k in &kids {
            dom.append_child(parent_id, k);
        }
        let nd_touched = if parent_conn && has_named {
            let mut reg = gs.named_reg.borrow_mut();
            reg.ensure_primed(dom);
            let mut nd = super::named_reg::NamedDelta::default();
            for &k in &kids {
                nd.merge(reg.register_subtree(dom, k));
            }
            nd.touched
        } else {
            Vec::new()
        };
        Some(diting_runtime::dom_host::DomBulkInsertResult {
            conn: parent_conn,
            promote_nids,
            nd: nd_touched,
            moved_any: true,
        })
    }))
    .unwrap_or(None)
}

/// Ultra-fast single-borrow path for appending a plain detached child node
/// (element with 0 element descendants, text, or comment) into a detached
/// `DocumentFragment` or plain `Element`. Returns `false` BEFORE mutating on
/// any edge case (MO active, shadow roots, connected tree, special parent tag,
/// element descendants, or non-detached old parent).
pub(super) fn append_child_detached_fast_shared(
    shared: &SharedState,
    parent: i32,
    child: i32,
    allow_reparent: bool,
) -> bool {
    if parent < 0 || child < 0 || parent == child {
        return false;
    }
    let gs = shared.borrow();
    let Some(dom) = gs.dom.as_ref() else {
        return false;
    };
    if mo_watching(&gs) {
        return false;
    }
    let parent_id = NodeId::new(parent as u32);
    let child_id = NodeId::new(child as u32);
    {
        let view = dom.read_view();
        if view.has_shadow_roots() {
            return false;
        }
        let Some(pnode) = view.get(parent_id) else {
            return false;
        };
        match &pnode.data {
            NodeData::DocumentFragment => {}
            NodeData::Element { name, .. } => {
                if matches!(
                    name.local.as_str(),
                    "select" | "optgroup" | "script" | "style"
                ) {
                    return false;
                }
            }
            _ => return false,
        }
        if view.is_connected(parent_id) {
            return false;
        }
        let Some(cnode) = view.get(child_id) else {
            return false;
        };
        match &cnode.data {
            NodeData::Element { .. } | NodeData::Text { .. } | NodeData::Comment { .. } => {}
            _ => return false,
        }
        if let Some(old_p) = cnode.parent {
            if !allow_reparent || view.is_connected(old_p) {
                return false;
            }
            let Some(op_node) = view.get(old_p) else {
                return false;
            };
            match &op_node.data {
                NodeData::DocumentFragment => {}
                NodeData::Element { name, .. } => {
                    if matches!(
                        name.local.as_str(),
                        "select" | "optgroup" | "script" | "style"
                    ) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        // Ensure child has NO Element/Fragment descendants (0 children or only
        // Text/Comment leaves): guarantees O(1) acyclicity against `parent`
        // and zero special-element reactions.
        if let Some(first_c) = cnode.first_child {
            let mut cur = Some(first_c);
            let mut hops = 0usize;
            while let Some(cid) = cur {
                hops += 1;
                if hops > 64 {
                    return false;
                }
                let Some(cn) = view.get(cid) else {
                    return false;
                };
                if !matches!(cn.data, NodeData::Text { .. } | NodeData::Comment { .. }) {
                    return false;
                }
                cur = cn.next_sibling;
            }
        }
    }
    dom.append_child(parent_id, child_id);
    #[cfg(feature = "screenshot")]
    gs.drop_iframe_layout();
    true
}
