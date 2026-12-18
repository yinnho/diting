//! Hot-path helpers for `Node` core accessors and foreign-document tracking.
//!
//! Keeps `domcore_node_d2.rs` under the god-file ratchet while eliminating
//! repeated JS `parentNode` / `WeakMap.get` walks and secondary `Function::call`
//! trampolines on common DOM reads.

use v8::{Local, ReturnValue};

use super::super::blob_form_d1e::{call_method, get_prop, v8_str};
use super::{
    dom_checked, is_foreign_doc_connected_v2, istr, nid_i32, nid_val, ops_obj, sr_slot_arr,
    wrap_elem, wrap_node,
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

#[inline]
pub(super) fn host_or_op_is_connected(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
) -> Option<bool> {
    if let Some(nid_i) = nid.int32_value(scope) {
        if let Some(c) = crate::dom_host::with_dom_host(scope, |h| h.is_connected(nid_i)) {
            return Some(c);
        }
    }
    let ops = ops_obj(scope, global)?;
    call_op_is_connected(scope, ops, nid)
}

/// Allocate a normal (non-internalized) V8 string for arbitrary DOM text or
/// attribute values, fast-pathing the empty string without allocation.
#[inline]
pub(crate) fn v8_text_str<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
    if s.is_empty() {
        return v8::String::empty(scope);
    }
    v8::String::new(scope, s).unwrap_or_else(|| v8_str(scope, s))
}

#[inline]
fn main_doc_is_html_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:main_doc_is_html");
    v8::Private::for_api(scope, Some(k))
}

/// Fast-path HTML-vs-XML classification for the realm's main `document`.
/// Lazily caches the immutable result in a private slot on `global` once a
/// live `DomHost` is active (never persisted during snapshot bake).
#[inline]
pub(crate) fn main_doc_is_html_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    let pk = main_doc_is_html_priv_key(scope);
    if let Some(v) = global.get_private(scope, pk) {
        if v.is_boolean() {
            return v.is_true();
        }
    }
    let dk = istr(scope, b"document");
    let Some(doc) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return true;
    };
    let is_html = super::super::live_collections::is_html_document(scope, doc);
    if crate::dom_host::with_dom_host(scope, |_| ()).is_some() {
        let bv = v8::Boolean::new(scope, is_html);
        let _ = global.set_private(scope, pk, bv.into());
    }
    is_html
}

/// Fast-path `Element.prototype.tagName` using `DomHost::tag_name_for_doc`,
/// avoiding `namespaceURI`, `ownerDocument`, `contentType`, and `_OPS` calls.
/// Returns `None` when `DomHost` is absent or `this` has no numeric `_nid`.
#[inline]
pub(crate) fn elem_tag_name_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<String> {
    let nid = nid_i32(scope, this)?;
    let fstate = foreign_doc_state(scope, global);
    if fstate == Some(FOREIGN_DOC_NONE) {
        let pk = main_doc_is_html_priv_key(scope);
        let cached_html = global
            .get_private(scope, pk)
            .filter(|v| v.is_boolean())
            .map(|v| v.is_true());
        if let Some(doc_is_html) = cached_html {
            return crate::dom_host::with_dom_host(scope, |h| h.tag_name_for_doc(nid, doc_is_html));
        }
        // Check DomHost is active before touching `global.document`.
        crate::dom_host::with_dom_host(scope, |_| ())?;
        let doc_is_html = main_doc_is_html_fast(scope, global);
        return crate::dom_host::with_dom_host(scope, |h| h.tag_name_for_doc(nid, doc_is_html));
    }
    if fstate == Some(FOREIGN_DOC_DETACHED) {
        let pk = main_doc_is_html_priv_key(scope);
        if let Some(v) = global.get_private(scope, pk).filter(|v| v.is_boolean()) {
            let main_html = v.is_true();
            let direct = crate::dom_host::with_dom_host(scope, |h| {
                h.is_connected(nid)
                    .then(|| h.tag_name_for_doc(nid, main_html))
            })?;
            if let Some(tag) = direct {
                return Some(tag);
            }
        } else if crate::dom_host::with_dom_host(scope, |h| h.is_connected(nid))? {
            let doc_is_html = main_doc_is_html_fast(scope, global);
            return crate::dom_host::with_dom_host(scope, |h| h.tag_name_for_doc(nid, doc_is_html));
        }
    } else {
        crate::dom_host::with_dom_host(scope, |_| ())?;
    }
    let doc_is_html = match resolve_foreign_owner_doc(scope, global, this) {
        Some(od) => super::super::live_collections::is_html_document(scope, od),
        None => main_doc_is_html_fast(scope, global),
    };
    crate::dom_host::with_dom_host(scope, |h| h.tag_name_for_doc(nid, doc_is_html))
}

#[inline]
pub(super) fn host_or_prop_node_type(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> i32 {
    if let Some(nid) = nid_i32(scope, this).filter(|&n| n >= 0) {
        if let Some(nt) =
            crate::dom_host::with_dom_host(scope, |h| h.node_type(nid)).filter(|&nt| nt != 0)
        {
            return nt;
        }
    }
    get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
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
    let conn = host_or_op_is_connected(scope, global, nid)?;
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
fn cache_ref_lookup_strong<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let ck = istr(scope, b"_cacheRef");
    let cache = global
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())?;
    let entry = cache.get(scope, nid)?;
    let eo = Local::<v8::Object>::try_from(entry).ok()?;
    has_own_prop_bytes(scope, eo, b"_nid").then_some(entry)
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
    if let Some(hit) = cache_ref_lookup_strong(scope, global, nid) {
        return hit;
    }
    wrap_node(scope, global, nid)
}

#[inline]
pub(crate) fn wrap_node_fast_i32<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid_i: i32,
) -> Local<'s, v8::Value> {
    if nid_i < 0 {
        return v8::null(scope).into();
    }
    let nid: Local<'s, v8::Value> = v8::Integer::new(scope, nid_i).into();
    if let Some(hit) = cache_ref_lookup_strong(scope, global, nid) {
        return hit;
    }
    wrap_node(scope, global, nid)
}

#[inline]
pub(crate) fn wrap_elem_fast_i32<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid_i: i32,
) -> Local<'s, v8::Value> {
    if nid_i < 0 {
        return v8::null(scope).into();
    }
    let nid: Local<'s, v8::Value> = v8::Integer::new(scope, nid_i).into();
    if let Some(hit) = cache_ref_lookup_strong(scope, global, nid) {
        return hit;
    }
    wrap_elem(scope, global, nid)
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
    if fstate == Some(FOREIGN_DOC_DETACHED)
        && start_nid.is_number()
        && host_or_op_is_connected(scope, global, start_nid) == Some(true)
    {
        return None;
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
        if let Some(start_i) = start_nid.int32_value(scope) {
            if let Some(mut pn) = crate::dom_host::with_dom_host(scope, |h| h.parent_node(start_i))
            {
                if pn < 0 {
                    return None;
                }
                let ck = istr(scope, b"_cacheRef");
                let cache = global
                    .get(scope, ck.into())
                    .and_then(|v| Local::<v8::Map>::try_from(v).ok())?;
                let k_nid: Local<v8::Name> = istr(scope, b"_nid").into();
                let mut deref_fn_slot: Option<Option<Local<v8::Function>>> = None;
                for _ in 0..255 {
                    if pn < 0 {
                        break;
                    }
                    let pn_val: Local<v8::Value> = v8::Integer::new(scope, pn).into();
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
                    let Some(next_pn) =
                        crate::dom_host::with_dom_host(scope, |h| h.parent_node(pn))
                    else {
                        break;
                    };
                    pn = next_pn;
                }
                return None;
            }
        }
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

/// Tag an installed getter or method on `np` with `diting:nl_tag` so
/// `cb_nodelevel_get` / `cb_nodelevel_method` can dispatch straight into Rust
/// without a second `v8::Function::call`.
fn tag_node_member(
    scope: &mut v8::PinScope<'_, '_>,
    np: Local<'_, v8::Object>,
    name: &str,
    field: &[u8],
    tag: i32,
) {
    let k: Local<v8::Name> = v8_str(scope, name).into();
    let Some(desc) = np
        .get_own_property_descriptor(scope, k)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let fk = istr(scope, field);
    if let Some(fn_obj) = desc
        .get(scope, fk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let pk = nl_tag_priv_key(scope);
        let tv = v8::Integer::new(scope, tag);
        let _ = fn_obj.set_private(scope, pk, tv.into());
    }
}

pub(super) fn tag_node_getter(
    scope: &mut v8::PinScope<'_, '_>,
    np: Local<'_, v8::Object>,
    name: &str,
    tag: i32,
) {
    tag_node_member(scope, np, name, b"get", tag);
}

pub(super) fn tag_node_method(
    scope: &mut v8::PinScope<'_, '_>,
    np: Local<'_, v8::Object>,
    name: &str,
    tag: i32,
) {
    tag_node_member(scope, np, name, b"value", tag);
}

#[inline]
pub(super) fn node_type_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let nid = nid_val(scope, this);
    if nid.is_number() {
        if let Some(nid_i) = nid.int32_value(scope) {
            if let Some(nt) = crate::dom_host::with_dom_host(scope, |h| h.node_type(nid_i)) {
                rv.set_int32(nt);
                return;
            }
        }
    }
    if let Some(ops) = ops_obj(scope, global) {
        if let Some(v) = call_method(scope, ops, "op_node_type", &[nid]) {
            rv.set(v);
        }
    }
}

#[inline]
pub(super) fn node_name_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(nid) = nid_i32(scope, this) {
        let fstate = foreign_doc_state(scope, global);
        if fstate == Some(FOREIGN_DOC_NONE) {
            let pk = main_doc_is_html_priv_key(scope);
            let cached_html = global
                .get_private(scope, pk)
                .filter(|v| v.is_boolean())
                .map(|v| v.is_true());
            if let Some(doc_is_html) = cached_html {
                if let Some(name) = crate::dom_host::with_dom_host(scope, |h| {
                    if h.node_type(nid) == 1 {
                        h.tag_name_for_doc(nid, doc_is_html)
                    } else {
                        h.node_name(nid)
                    }
                }) {
                    rv.set(if name.is_empty() {
                        v8::String::empty(scope).into()
                    } else {
                        v8_str(scope, &name).into()
                    });
                    return;
                }
            }
        }
        if let Some(res) = crate::dom_host::with_dom_host(scope, |h| {
            if h.node_type(nid) == 1 {
                None
            } else {
                Some(h.node_name(nid))
            }
        }) {
            match res {
                Some(name) => {
                    rv.set(if name.is_empty() {
                        v8::String::empty(scope).into()
                    } else {
                        v8_str(scope, &name).into()
                    });
                }
                None => {
                    if let Some(tag) = elem_tag_name_fast(scope, global, this) {
                        rv.set(if tag.is_empty() {
                            v8::String::empty(scope).into()
                        } else {
                            v8_str(scope, &tag).into()
                        });
                    }
                }
            }
            return;
        }
    }
    let nid = nid_val(scope, this);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    if call_method(scope, ops, "op_node_type", &[nid]).and_then(|v| v.int32_value(scope)) == Some(1)
    {
        if let Some(tn) = get_prop(scope, this, "tagName").filter(|v| v.is_string()) {
            rv.set(tn);
            return;
        }
    }
    let Some(raw) = call_method(scope, ops, "op_node_name", &[nid]) else {
        return;
    };
    let v = if raw.boolean_value(scope) {
        raw
    } else {
        v8::String::empty(scope).into()
    };
    rv.set(v);
}

#[inline]
pub(super) fn node_owner_doc_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let hit = resolve_foreign_owner_doc(scope, global, this).map(Local::<v8::Value>::from);
    if let Some(d) = hit
        .or_else(|| super::super::dom_wrap_sel_d1h::cached_main_document(scope, global))
        .or_else(|| {
            let dk = istr(scope, b"document");
            global.get(scope, dk.into())
        })
    {
        rv.set(d);
    }
}

#[inline]
pub(super) fn node_is_connected_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let nid = nid_val(scope, this);
    if !nid.is_number() {
        rv.set_bool(false);
        return;
    }
    if let Some(nid_i) = nid.int32_value(scope) {
        if let Some((connected, top_is_frag)) = crate::dom_host::with_dom_host(scope, |h| {
            if h.is_connected(nid_i) {
                return (true, false);
            }
            // WHATWG DOM §4.4: a detached `Document` (e.g. `new Document()`) and
            // its descendants are connected even when not in the main tree.
            let mut cur = nid_i;
            let mut top_type = h.node_type(cur);
            for _ in 0..256 {
                if top_type == 9 {
                    return (true, false);
                }
                let next = h.parent_node(cur);
                if next < 0 {
                    break;
                }
                cur = next;
                top_type = h.node_type(cur);
            }
            (false, top_type == 11)
        }) {
            let ok = connected
                || ((top_is_frag || foreign_doc_state(scope, global) != Some(FOREIGN_DOC_NONE))
                    && is_foreign_doc_connected_v2(scope, global, this));
            rv.set_bool(ok);
            return;
        }
    }
    let ok = ops_obj(scope, global)
        .and_then(|ops| call_op_is_connected(scope, ops, nid))
        .unwrap_or(false)
        || (foreign_doc_state(scope, global) != Some(FOREIGN_DOC_NONE)
            && is_foreign_doc_connected_v2(scope, global, this));
    rv.set_bool(ok);
}

#[inline]
pub(super) fn node_text_content_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(nid) = nid_i32(scope, this).filter(|&n| n >= 0) {
        if let Some(res) = crate::dom_host::with_dom_host(scope, |h| {
            let nt = h.node_type(nid);
            if nt == 0 {
                None
            } else if nt == 9 || nt == 10 {
                Some(None)
            } else {
                Some(Some(h.text_content(nid)))
            }
        })
        .flatten()
        {
            match res {
                Some(s) => rv.set(v8_text_str(scope, &s).into()),
                None => rv.set_null(),
            }
            return;
        }
    }
    let nt = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 9 || nt == 10 {
        rv.set_null();
        return;
    }
    let nid = nid_val(scope, this);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let Some(raw) = call_method(scope, ops, "op_text_content", &[nid]) else {
        return;
    };
    let v = if raw.is_null_or_undefined() {
        v8::String::empty(scope).into()
    } else {
        raw
    };
    rv.set(v);
}

#[inline]
pub(super) fn node_value_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(nid) = nid_i32(scope, this).filter(|&n| n >= 0) {
        if let Some(res) = crate::dom_host::with_dom_host(scope, |h| {
            let nt = h.node_type(nid);
            if nt == 0 {
                None
            } else if matches!(nt, 3 | 4 | 7 | 8) {
                Some(Some(h.text_content(nid)))
            } else {
                Some(None)
            }
        })
        .flatten()
        {
            match res {
                Some(s) => rv.set(v8_text_str(scope, &s).into()),
                None => rv.set_null(),
            }
            return;
        }
    }
    let t = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if matches!(t, 3 | 4 | 7 | 8) {
        let nid = nid_val(scope, this);
        let v = ops_obj(scope, global)
            .and_then(|ops| call_method(scope, ops, "op_text_content", &[nid]))
            .filter(|x| !x.is_null_or_undefined())
            .unwrap_or_else(|| v8::String::empty(scope).into());
        rv.set(v);
    } else {
        rv.set_null();
    }
}

#[inline]
pub(super) fn node_parent_node_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if foreign_doc_state(scope, global) != Some(FOREIGN_DOC_NONE)
        && has_own_prop_bytes(scope, this, b"_isIframeDocRoot")
    {
        let k_ifr = istr(scope, b"_isIframeDocRoot");
        if this
            .get(scope, k_ifr.into())
            .is_some_and(|v| v.boolean_value(scope))
        {
            let k_od = istr(scope, b"_ownerDoc");
            if let Some(od) = this
                .get(scope, k_od.into())
                .filter(|v| v.is_object() && !v.is_null())
            {
                rv.set(od);
                return;
            }
        }
    }
    let nid = nid_val(scope, this);
    if !nid.is_number() {
        rv.set_null();
        return;
    }
    if let Some(nid_i) = nid.int32_value(scope) {
        if let Some(p) = crate::dom_host::with_dom_host(scope, |h| h.parent_node(nid_i)) {
            if p >= 0 {
                rv.set(wrap_node_fast_i32(scope, global, p));
            } else {
                rv.set_null();
            }
            return;
        }
    }
    let p = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_parent_node", &[nid]))
        .filter(|v| v.int32_value(scope).unwrap_or(-1) >= 0);
    if let Some(pn) = p {
        rv.set(wrap_node_fast(scope, global, pn));
    } else {
        rv.set_null();
    }
}

#[inline]
pub(super) fn node_parent_elem_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let maybe_iframe_root = foreign_doc_state(scope, global) != Some(FOREIGN_DOC_NONE)
        && has_own_prop_bytes(scope, this, b"_isIframeDocRoot");
    if !maybe_iframe_root {
        if let Some(nid) = nid_i32(scope, this) {
            if let Some(p) = crate::dom_host::with_dom_host(scope, |h| {
                let p = h.parent_node(nid);
                if p >= 0 && h.node_type(p) == 1 {
                    p
                } else {
                    -1
                }
            }) {
                if p >= 0 {
                    rv.set(wrap_node_fast_i32(scope, global, p));
                } else {
                    rv.set_null();
                }
                return;
            }
        }
    }
    if let Some(po) =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if get_prop(scope, po, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1) {
            rv.set(po.into());
            return;
        }
    }
    rv.set_null();
}

#[inline]
pub(super) fn node_child_nodes_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(nl) = super::super::live_collections::get_or_create_child_nodes(scope, global, this)
    {
        rv.set(nl);
    }
}

// mode: 0 = firstChild, 1 = lastChild, 2 = nextSibling, 3 = previousSibling
#[inline]
pub(super) fn node_rel_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    mode: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    let nid = nid_val(scope, this);
    if !nid.is_number() {
        rv.set_null();
        return;
    }
    if let Some(nid_i) = nid.int32_value(scope) {
        if let Some(rn) = crate::dom_host::with_dom_host(scope, |h| match mode {
            0 => h.first_child(nid_i),
            1 => h.last_child(nid_i),
            2 => h.next_sibling(nid_i),
            _ => h.prev_sibling(nid_i),
        }) {
            if rn >= 0 {
                rv.set(wrap_node_fast_i32(scope, global, rn));
            } else {
                rv.set_null();
            }
            return;
        }
    }
    let op_name = match mode {
        0 => "op_first_child",
        1 => "op_last_child",
        2 => "op_next_sibling",
        _ => "op_prev_sibling",
    };
    if let Some(ops) = ops_obj(scope, global) {
        if let Some(rn) = call_method(scope, ops, op_name, &[nid]) {
            rv.set(wrap_node_fast(scope, global, rn));
            return;
        }
    }
    rv.set_null();
}

#[inline]
pub(super) fn node_has_child_nodes_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(nid) = nid_i32(scope, this).filter(|&n| n >= 0) {
        if let Some(ok) = crate::dom_host::with_dom_host(scope, |h| h.first_child(nid) >= 0) {
            rv.set_bool(ok);
            return;
        }
    }
    let a1 = nid_val(scope, this);
    let Some(res) = dom_checked(scope, global, "has_child_nodes", a1, None) else {
        return;
    };
    let ok = res
        .to_string(scope)
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "true");
    rv.set_bool(ok);
}

/// Direct Rust dispatch target for `cb_nodelevel_get` when the receiver uses
/// the base `Node.prototype` getter (eliminates the `Function::call` trampoline).
#[inline]
pub(crate) fn exec_node_getter_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    tag: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    match tag {
        1 => node_type_get_impl(scope, global, this, rv),
        2 => node_name_get_impl(scope, global, this, rv),
        3 => node_owner_doc_get_impl(scope, global, this, rv),
        4 => node_is_connected_get_impl(scope, global, this, rv),
        5 => node_parent_node_get_impl(scope, global, this, rv),
        6 => node_parent_elem_get_impl(scope, global, this, rv),
        7 => node_child_nodes_get_impl(scope, global, this, rv),
        8..=11 => node_rel_get_impl(scope, global, this, tag - 8, rv),
        12 => node_text_content_get_impl(scope, global, this, rv),
        13 => node_value_get_impl(scope, global, this, rv),
        _ => {}
    }
}

/// Direct Rust dispatch target for `cb_nodelevel_method` when the receiver uses
/// a tagged base `Node.prototype` method (e.g. `hasChildNodes`).
#[inline]
pub(crate) fn exec_node_method_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    tag: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    if tag == 14 {
        node_has_child_nodes_impl(scope, global, this, rv);
    }
}
