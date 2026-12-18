//! Hot-path helpers for `Node` core accessors and foreign-document tracking.
//!
//! Keeps `domcore_node_d2.rs` under the god-file ratchet while eliminating
//! repeated JS `parentNode` / `WeakMap.get` walks and secondary `Function::call`
//! trampolines on common DOM reads.

use v8::{Local, ReturnValue};

use super::super::blob_form_d1e::{get_prop, v8_str};
use super::{
    istr, nid_val, node_child_nodes_get_impl, node_is_connected_get_impl, node_name_get_impl,
    node_owner_doc_get_impl, node_parent_elem_get_impl, node_parent_node_get_impl,
    node_rel_get_impl, node_text_content_get_impl, node_type_get_impl, node_value_get_impl,
    ops_obj, sr_slot_arr, wrap_node,
};

/// No foreign document has ever been created or assigned in this realm.
pub(crate) const FOREIGN_DOC_NONE: i32 = 0;
/// Only detached foreign documents exist (iframes, `<template>` inert docs,
/// `DOMParser` docs) — none attach nodes to a second `DomTree` `Document`.
pub(crate) const FOREIGN_DOC_DETACHED: i32 = 1;
/// A native second `DomTree` `Document` (`new Document()`, `createHTMLDocument()`,
/// `createDocument()`) or a foreign-owned `ShadowRoot` exists.
pub(crate) const FOREIGN_DOC_NATIVE: i32 = 2;

#[inline]
fn foreign_doc_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:foreign_doc_state");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
pub(crate) fn nl_tag_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:nl_tag");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
pub(crate) fn foreign_doc_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Option<i32> {
    let pk = foreign_doc_priv_key(scope);
    global
        .get_private(scope, pk)
        .and_then(|v| v.int32_value(scope))
}

pub(crate) fn init_foreign_doc_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let pk = foreign_doc_priv_key(scope);
    if global.get_private(scope, pk).is_some_and(|v| v.is_int32()) {
        return;
    }
    let z = v8::Integer::new(scope, FOREIGN_DOC_NONE);
    let _ = global.set_private(scope, pk, z.into());
}

pub(crate) fn raise_foreign_doc_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    level: i32,
) {
    let pk = foreign_doc_priv_key(scope);
    let cur = global
        .get_private(scope, pk)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(FOREIGN_DOC_NONE);
    if level > cur {
        let v = v8::Integer::new(scope, level);
        let _ = global.set_private(scope, pk, v.into());
    }
}

#[inline]
pub(super) fn call_op_is_connected(
    scope: &mut v8::PinScope<'_, '_>,
    ops: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
) -> Option<bool> {
    let k = istr(scope, b"op_is_connected");
    let f = Local::<v8::Function>::try_from(ops.get(scope, k.into())?).ok()?;
    Some(f.call(scope, ops.into(), &[nid])?.is_true())
}

/// Fast-path main-document connectivity check for nodes carrying a numeric `_nid`.
///
/// - `Some(true)`: guaranteed connected to the main `document` (never a foreign doc).
/// - `Some(false)`: guaranteed disconnected (returned only when no foreign docs exist).
/// - `None`: caller must run the full foreign-document check.
#[inline]
pub(crate) fn main_doc_connected_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
) -> Option<bool> {
    let fstate = foreign_doc_state(scope, global)?;
    if fstate > FOREIGN_DOC_DETACHED || !nid.is_number() {
        return None;
    }
    let ops = ops_obj(scope, global)?;
    let conn = call_op_is_connected(scope, ops, nid)?;
    if conn {
        Some(true)
    } else if fstate == FOREIGN_DOC_NONE {
        Some(false)
    } else {
        None
    }
}

#[inline]
pub(super) fn has_own_prop_bytes(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> bool {
    let k = istr(scope, name);
    obj.has_own_property(scope, k.into()) == Some(true)
}

#[inline]
fn own_owner_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    k_od: Local<'_, v8::Name>,
) -> Option<Local<'s, v8::Object>> {
    if obj.has_own_property(scope, k_od) != Some(true) {
        return None;
    }
    obj.get(scope, k_od.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

#[inline]
fn od_map_lookup<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    od_map: Option<(Local<'_, v8::Object>, Local<'_, v8::Function>)>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let (m, get_fn) = od_map?;
    get_fn
        .call(scope, m.into(), &[node.into()])
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

#[inline]
pub(super) fn wrap_node_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if nid.int32_value(scope).unwrap_or(-1) < 0 {
        return v8::null(scope).into();
    }
    let ck = istr(scope, b"_cacheRef");
    if let Some(cache) = global
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        if let Some(entry) = cache.get(scope, nid) {
            if let Ok(eo) = Local::<v8::Object>::try_from(entry) {
                if has_own_prop_bytes(scope, eo, b"_nid") {
                    return entry;
                }
            }
        }
    }
    wrap_node(scope, global, nid)
}

fn unwrap_cache_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    entry: Local<'s, v8::Value>,
    k_nid: Local<'_, v8::Name>,
    deref_fn_slot: &mut Option<Option<Local<'s, v8::Function>>>,
) -> Option<Local<'s, v8::Object>> {
    let eo = Local::<v8::Object>::try_from(entry).ok()?;
    if eo.has_own_property(scope, k_nid) == Some(true) {
        return Some(eo);
    }
    let deref_fn = match deref_fn_slot {
        Some(cached) => *cached,
        None => {
            let f = sr_slot_arr(scope, global)
                .and_then(|arr| arr.get_index(scope, 8))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
            *deref_fn_slot = Some(f);
            f
        }
    };
    if let Some(df) = deref_fn {
        v8::tc_scope!(let tc, scope);
        let res = df.call(tc, eo.into(), &[]);
        if tc.has_caught() {
            tc.reset();
            return Some(eo);
        }
        return res
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    Some(eo)
}

pub(super) fn resolve_foreign_owner_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    start: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let fstate = foreign_doc_state(scope, global);
    if fstate == Some(FOREIGN_DOC_NONE) {
        return None;
    }
    let start_nid = nid_val(scope, start);
    if fstate == Some(FOREIGN_DOC_DETACHED) && start_nid.is_number() {
        if let Some(ops) = ops_obj(scope, global) {
            if call_op_is_connected(scope, ops, start_nid) == Some(true) {
                return None;
            }
        }
    }

    let k_od: Local<v8::Name> = istr(scope, b"_ownerDoc").into();
    if let Some(d) = own_owner_doc(scope, start, k_od) {
        return Some(d);
    }
    let od_map = {
        let k_m = istr(scope, b"__diting_ownerDocs");
        let k_g = istr(scope, b"get");
        global
            .get(scope, k_m.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|m| {
                let gf = Local::<v8::Function>::try_from(m.get(scope, k_g.into())?).ok()?;
                Some((m, gf))
            })
    };
    if let Some(d) = od_map_lookup(scope, od_map, start) {
        return Some(d);
    }

    if start_nid.is_number() && !has_own_prop_bytes(scope, start, b"_isIframeDocRoot") {
        let ops = ops_obj(scope, global)?;
        let k_par = istr(scope, b"op_parent_node");
        let op_parent = Local::<v8::Function>::try_from(ops.get(scope, k_par.into())?).ok()?;
        let ck = istr(scope, b"_cacheRef");
        let cache = global
            .get(scope, ck.into())
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())?;
        let k_nid: Local<v8::Name> = istr(scope, b"_nid").into();
        let mut deref_fn_slot: Option<Option<Local<v8::Function>>> = None;
        let mut cur_nid = start_nid;
        for _ in 0..255 {
            let Some(pn_val) = op_parent.call(scope, ops.into(), &[cur_nid]) else {
                break;
            };
            if pn_val.int32_value(scope).unwrap_or(-1) < 0 {
                break;
            }
            if let Some(entry) = cache.get(scope, pn_val) {
                if !entry.is_undefined() {
                    if let Some(node_obj) =
                        unwrap_cache_node(scope, global, entry, k_nid, &mut deref_fn_slot)
                    {
                        if let Some(d) = own_owner_doc(scope, node_obj, k_od) {
                            return Some(d);
                        }
                        if let Some(d) = od_map_lookup(scope, od_map, node_obj) {
                            return Some(d);
                        }
                    }
                }
            }
            cur_nid = pn_val;
        }
        return None;
    }

    let mut cur = get_prop(scope, start, "parentNode")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    for _ in 0..255 {
        let node = cur?;
        if let Some(d) = own_owner_doc(scope, node, k_od) {
            return Some(d);
        }
        if let Some(d) = od_map_lookup(scope, od_map, node) {
            return Some(d);
        }
        cur = get_prop(scope, node, "parentNode")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    None
}

/// Tag an installed getter on `np` with `diting:nl_tag` so `cb_nodelevel_get`
/// can dispatch straight into Rust without a second `v8::Function::call`.
pub(super) fn tag_node_getter(
    scope: &mut v8::PinScope<'_, '_>,
    np: Local<'_, v8::Object>,
    name: &str,
    tag: i32,
) {
    let k: Local<v8::Name> = v8_str(scope, name).into();
    let Some(desc) = np
        .get_own_property_descriptor(scope, k)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let gk = istr(scope, b"get");
    if let Some(gf) = desc
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let pk = nl_tag_priv_key(scope);
        let tv = v8::Integer::new(scope, tag);
        let _ = gf.set_private(scope, pk, tv.into());
    }
}

/// Direct Rust dispatch target for `cb_nodelevel_get` when the receiver uses
/// the base `Node.prototype` getter (eliminates the `Function::call` trampoline).
#[inline]
pub(crate) fn exec_node_getter_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    tag: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    match tag {
        1 => node_type_get_impl(scope, this, rv),
        2 => node_name_get_impl(scope, this, rv),
        3 => node_owner_doc_get_impl(scope, this, rv),
        4 => node_is_connected_get_impl(scope, this, rv),
        5 => node_parent_node_get_impl(scope, this, rv),
        6 => node_parent_elem_get_impl(scope, this, rv),
        7 => node_child_nodes_get_impl(scope, this, rv),
        8..=11 => node_rel_get_impl(scope, this, tag - 8, rv),
        12 => node_text_content_get_impl(scope, this, rv),
        13 => node_value_get_impl(scope, this, rv),
        _ => {}
    }
}
