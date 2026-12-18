// Scan-op family split out of dom_cmds.rs (god-file ratchet): the insertion/
// removal bookkeeping scans plus the MutationObserver emission helpers they
// share. Phase 6 刀2: the family peeled out of the op_dom string multiplexer
// into typed ops — nid args cross as i32/bool, the payload crosses as one
// binary buffer (layout below) instead of a serde_json string the JS side
// re-parsed per crossing. Everything here is tree facts captured in the
// mutation crossing — the JS pipeline consumes the payload, never re-walks.

use diting_dom::{DomTree, NodeData, NodeId};
use diting_ops::diting_op;
use diting_runtime::state::OpState;

use super::dom_scan::{
    diff_shadow_slots, scan_families, scan_insertion, scan_removal, shadow_conn,
    snapshot_affected_shadow_slots, ScanPayload,
};
use super::{JsState, SharedState};
use diting_runtime::op_glue::{EncodeError, ToV8Object};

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

// ---- direct v8 object construction -----------------------------------------
//
// Phase 6 刀2, second encoding after the benchmark spoke: the payload is
// built as a ready JS object in the v8 heap (zero JS-side decode — the
// binary-buffer + DataView experiment lost to native JSON.parse at scale
// because any interpreted per-field JS decode pays what C++ parse doesn't).
// Shape matches the legacy JSON contract exactly — consumers untouched:
//   { c, mc, mo, s, l, y, f, e, ce: [[nid, tag]], dce: [[nid, 'd']], nd }

fn ikey<'a, 'i>(
    scope: &mut v8::PinScope<'a, 'i>,
    name: &[u8],
) -> Result<v8::Local<'a, v8::Name>, EncodeError> {
    v8::String::new_from_one_byte(scope, name, v8::NewStringType::Internalized)
        .map(Into::into)
        .ok_or(EncodeError("key alloc"))
}

fn nid_array<'a, 'i>(
    scope: &mut v8::PinScope<'a, 'i>,
    list: &[i32],
    empty: v8::Local<'a, v8::Value>,
) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
    if list.is_empty() {
        return Ok(empty);
    }
    let arr = v8::Array::new(scope, list.len() as i32);
    for (i, nid) in list.iter().enumerate() {
        let v: v8::Local<v8::Value> = v8::Integer::new(scope, *nid).into();
        arr.set_index(scope, i as u32, v)
            .ok_or(EncodeError("array set"))?;
    }
    Ok(arr.into())
}

/// Compact V8 encoding for tree-mutation scan ops (`op_scan_append`,
/// `op_scan_insert_before`, `op_scan_remove`), keeping `op_scan_subtree` on
/// the full 14-field object expected by `innerHTML`/`outerHTML` consumers.
pub(crate) struct CompactScanPayload(pub(crate) ScanPayload);

/// Result of `op_scan_remove`: `None` signals the child is not currently a
/// direct child of `expected_parent` (encoded as `-1` so `removeChild` throws
/// `NotFoundError` without an extra `op_parent_node` bridge crossing).
pub(crate) struct RemoveScanPayload(pub(crate) Option<ScanPayload>);

impl ToV8Object for RemoveScanPayload {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        match self.0 {
            Some(p) => CompactScanPayload(p).to_v8_object(scope),
            None => Ok(v8::Integer::new(scope, -1).into()),
        }
    }
}

impl ToV8Object for CompactScanPayload {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let p = self.0;
        let bits: i32 = (p.conn as i32)
            | ((p.moved_conn as i32) << 1)
            | ((p.mo as i32) << 2)
            | ((!p.s.is_empty() as i32) << 3)
            | ((!p.l.is_empty() as i32) << 4)
            | ((!p.y.is_empty() as i32) << 5)
            | ((!p.f.is_empty() as i32) << 6)
            | ((!p.ce.is_empty() as i32) << 7)
            | ((!p.dce.is_empty() as i32) << 8)
            | ((!p.nd.is_empty() as i32) << 9)
            | (((p.e.len() > 1) as i32) << 10)
            | ((p.select_parent as i32) << 11)
            | ((p.has_base as i32) << 12)
            | ((p.has_dialog as i32) << 13)
            | ((p.has_link as i32) << 14)
            | ((p.has_details as i32) << 15)
            | ((p.has_csp as i32) << 16);
        if bits == 0 && p.e.is_empty() && p.a.is_empty() && p.sc.is_empty() {
            return Ok(v8::Integer::new(scope, 0).into());
        }
        if bits == 1 && p.sc.is_empty() {
            let empty: v8::Local<v8::Value> = if p.a.is_empty() {
                v8::Array::new(scope, 0).into()
            } else {
                v8::undefined(scope).into()
            };
            let av = nid_array(scope, &p.a, empty)?;
            let kv: v8::Local<v8::Value> = v8::Integer::new(scope, 1).into();
            let names = [ikey(scope, b"k")?, ikey(scope, b"a")?];
            let vals = [kv, av];
            let null_p: v8::Local<v8::Value> = v8::null(scope).into();
            return Ok(
                v8::Object::with_prototype_and_properties(scope, null_p, &names, &vals).into(),
            );
        }
        p.to_v8_object(scope)
    }
}

impl ToV8Object for ScanPayload {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let empty: v8::Local<v8::Value> = v8::Array::new(scope, 0).into();
        let bits: i32 = (self.conn as i32)
            | ((self.moved_conn as i32) << 1)
            | ((self.mo as i32) << 2)
            | ((!self.s.is_empty() as i32) << 3)
            | ((!self.l.is_empty() as i32) << 4)
            | ((!self.y.is_empty() as i32) << 5)
            | ((!self.f.is_empty() as i32) << 6)
            | ((!self.ce.is_empty() as i32) << 7)
            | ((!self.dce.is_empty() as i32) << 8)
            | ((!self.nd.is_empty() as i32) << 9)
            | (((self.e.len() > 1) as i32) << 10)
            | ((self.select_parent as i32) << 11)
            | ((self.has_base as i32) << 12)
            | ((self.has_dialog as i32) << 13)
            | ((self.has_link as i32) << 14)
            | ((self.has_details as i32) << 15)
            | ((self.has_csp as i32) << 16);
        let kv: v8::Local<v8::Value> = v8::Integer::new(scope, bits).into();
        let cv: v8::Local<v8::Value> = v8::Boolean::new(scope, self.conn).into();
        let mcv: v8::Local<v8::Value> = v8::Boolean::new(scope, self.moved_conn).into();
        let mov: v8::Local<v8::Value> = v8::Boolean::new(scope, self.mo).into();
        let (sv, lv, yv, fv, ev, av, ce_v, dce_v, nd_v) =
            if bits == 0 && self.e.is_empty() && self.a.is_empty() {
                (
                    empty, empty, empty, empty, empty, empty, empty, empty, empty,
                )
            } else {
                let sv = nid_array(scope, &self.s, empty)?;
                let lv = nid_array(scope, &self.l, empty)?;
                let yv = nid_array(scope, &self.y, empty)?;
                let fv = nid_array(scope, &self.f, empty)?;
                let ev = nid_array(scope, &self.e, empty)?;
                let av = nid_array(scope, &self.a, empty)?;
                let (ce_v, dce_v) = if self.ce.is_empty() && self.dce.is_empty() {
                    (empty, empty)
                } else {
                    let tag_u =
                        v8::String::new_from_one_byte(scope, b"u", v8::NewStringType::Internalized)
                            .ok_or(EncodeError("tag alloc"))?;
                    let tag_c =
                        v8::String::new_from_one_byte(scope, b"c", v8::NewStringType::Internalized)
                            .ok_or(EncodeError("tag alloc"))?;
                    let tag_d =
                        v8::String::new_from_one_byte(scope, b"d", v8::NewStringType::Internalized)
                            .ok_or(EncodeError("tag alloc"))?;
                    let ce_v = if self.ce.is_empty() {
                        empty
                    } else {
                        let ce_arr = v8::Array::new(scope, self.ce.len() as i32);
                        for (i, (nid, tag)) in self.ce.iter().enumerate() {
                            let pair = v8::Array::new(scope, 2);
                            let nv: v8::Local<v8::Value> = v8::Integer::new(scope, *nid).into();
                            pair.set_index(scope, 0, nv)
                                .ok_or(EncodeError("pair set"))?;
                            let ts = match tag {
                                2 => tag_c,
                                3 => tag_d,
                                _ => tag_u,
                            };
                            pair.set_index(scope, 1, ts.into())
                                .ok_or(EncodeError("pair set"))?;
                            ce_arr
                                .set_index(scope, i as u32, pair.into())
                                .ok_or(EncodeError("array set"))?;
                        }
                        ce_arr.into()
                    };
                    let dce_v = if self.dce.is_empty() {
                        empty
                    } else {
                        let dce_arr = v8::Array::new(scope, self.dce.len() as i32);
                        for (i, nid) in self.dce.iter().enumerate() {
                            let pair = v8::Array::new(scope, 2);
                            let nv: v8::Local<v8::Value> = v8::Integer::new(scope, *nid).into();
                            pair.set_index(scope, 0, nv)
                                .ok_or(EncodeError("pair set"))?;
                            pair.set_index(scope, 1, tag_d.into())
                                .ok_or(EncodeError("pair set"))?;
                            dce_arr
                                .set_index(scope, i as u32, pair.into())
                                .ok_or(EncodeError("array set"))?;
                        }
                        dce_arr.into()
                    };
                    (ce_v, dce_v)
                };
                let nd_v = if self.nd.is_empty() {
                    empty
                } else {
                    let nd_arr = v8::Array::new(scope, self.nd.len() as i32);
                    for (i, name) in self.nd.iter().enumerate() {
                        let s = v8::String::new(scope, name).ok_or(EncodeError("str alloc"))?;
                        nd_arr
                            .set_index(scope, i as u32, s.into())
                            .ok_or(EncodeError("array set"))?;
                    }
                    nd_arr.into()
                };
                (sv, lv, yv, fv, ev, av, ce_v, dce_v, nd_v)
            };
        let sc_v = if self.sc.is_empty() {
            empty
        } else {
            nid_array(scope, &self.sc, empty)?
        };
        let names = [
            ikey(scope, b"k")?,
            ikey(scope, b"c")?,
            ikey(scope, b"mc")?,
            ikey(scope, b"mo")?,
            ikey(scope, b"s")?,
            ikey(scope, b"l")?,
            ikey(scope, b"y")?,
            ikey(scope, b"f")?,
            ikey(scope, b"e")?,
            ikey(scope, b"a")?,
            ikey(scope, b"ce")?,
            ikey(scope, b"dce")?,
            ikey(scope, b"nd")?,
            ikey(scope, b"sc")?,
        ];
        let vals = [
            kv, cv, mcv, mov, sv, lv, yv, fv, ev, av, ce_v, dce_v, nd_v, sc_v,
        ];
        let null_p: v8::Local<v8::Value> = v8::null(scope).into();
        Ok(v8::Object::with_prototype_and_properties(scope, null_p, &names, &vals).into())
    }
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

#[diting_op]
#[object]
pub(super) fn op_scan_append(
    state: &OpState,
    parent: i32,
    child: i32,
    batch: bool,
) -> Result<CompactScanPayload, deno_error::JsErrorBox> {
    let shared = state.borrow::<SharedState>().clone();
    Ok(CompactScanPayload(scan_append_shared(
        &shared, parent, child, batch,
    )))
}

#[diting_op]
#[object]
pub(super) fn op_scan_insert_before(
    state: &OpState,
    new_node: i32,
    ref_node: i32,
    batch: bool,
) -> Result<CompactScanPayload, deno_error::JsErrorBox> {
    let shared = state.borrow::<SharedState>().clone();
    Ok(CompactScanPayload(scan_insert_before_shared(
        &shared, new_node, ref_node, batch,
    )))
}

#[diting_op]
#[object]
pub(super) fn op_scan_remove(
    state: &OpState,
    child: i32,
    expected_parent: i32,
    batch: bool,
) -> Result<RemoveScanPayload, deno_error::JsErrorBox> {
    let shared = state.borrow::<SharedState>().clone();
    Ok(RemoveScanPayload(scan_remove_shared(
        &shared,
        child,
        expected_parent,
        batch,
    )))
}

/// Standalone subtree scan for insertion paths whose mutation is not a
/// single append/insert (innerHTML import, parser-driven construction).
#[diting_op]
#[object]
pub(super) fn op_scan_subtree(
    state: &OpState,
    nid: i32,
) -> Result<ScanPayload, deno_error::JsErrorBox> {
    let shared = state.borrow::<SharedState>().clone();
    Ok(scan_subtree_shared(&shared, nid))
}

/// Returns `true` if the active document's `DomTree` was parsed in quirks mode
/// (used by `document.compatMode` and CSSOM View `document.scrollingElement`).
#[diting_op]
pub(super) fn op_document_is_quirks(state: &OpState) -> bool {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    gs.dom.as_ref().is_some_and(|d| d.is_quirks())
}
