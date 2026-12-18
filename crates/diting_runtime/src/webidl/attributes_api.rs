//! Native WebIDL `NamedNodeMap` and live `Attr` / `Element` attribute faces (Phase C3c-2).
//! Replaces `platform/attributes.impl.js`.

use super::convert::{dom_string, fail, illegal_invocation, new_dom_exception, unsigned_long};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::value_families::{
    build_iface, call_method, define_method_on, is_instance_of_global, object_create, require_args,
    seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

const XHTML: &str = "http://www.w3.org/1999/xhtml";

pub(crate) fn attributes_external_refs() -> [RawCb; 15] {
    [
        cb_nnm_illegal_ctor,
        cb_nnm_proxy_get,
        cb_nnm_proxy_has,
        cb_nnm_proxy_ownkeys,
        cb_nnm_proxy_gopd,
        cb_nnm_length_get,
        cb_nnm_item,
        cb_attr_by_name,
        cb_attr_by_ns,
        cb_attr_set_node,
        cb_el_attributes_get,
        cb_el_remove_attr_node,
        cb_el_remove_attr,
        cb_el_remove_attr_ns,
        cb_el_toggle_get_has_attr,
    ]
}

use super::v8_util::parse_array_index as parse_index;

use super::v8_util::ctx_obj;

fn ctx_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Function>> {
    Local::<v8::Function>::try_from(ctx.get_index(scope, idx)?).ok()
}

fn read_tag_ctx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'_, v8::Value>,
) -> Option<(i32, Local<'s, v8::Array>)> {
    let pair = Local::<v8::Array>::try_from(read_patch_slot(scope, data)?).ok()?;
    let tag = pair.get_index(scope, 0)?.int32_value(scope)?;
    let ctx = Local::<v8::Array>::try_from(pair.get_index(scope, 1)?).ok()?;
    Some((tag, ctx))
}

fn call_global_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
    argv: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let k = v8::String::new(scope, name).unwrap();
    let f = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    f.call(scope, global.into(), argv)
}

fn js_string_coerce(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>) -> Option<String> {
    Some(v.to_string(scope)?.to_rust_string_lossy(scope))
}

fn is_html_el(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> bool {
    let nk = v8::String::new(scope, "namespaceURI").unwrap();
    let Some(ns) = el.get(scope, nk.into()) else {
        return false;
    };
    if !ns.is_string() || ns.to_rust_string_lossy(scope) != XHTML {
        return false;
    }
    let dk = v8::String::new(scope, "ownerDocument").unwrap();
    let Some(doc) = el
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let ck = v8::String::new(scope, "contentType").unwrap();
    doc.get(scope, ck.into())
        .map(|ct| ct.is_string() && ct.to_rust_string_lossy(scope) == "text/html")
        .unwrap_or(false)
}

fn canon_name(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, name: &str) -> String {
    if is_html_el(scope, el) {
        name.to_lowercase()
    } else {
        name.to_string()
    }
}

type AttrRow = crate::dom_host::DomAttrRow;

fn attr_rows(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> Vec<AttrRow> {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) {
        if let Some(rows) = crate::dom_host::with_dom_host(scope, |h| h.attributes_info(nid)) {
            return rows;
        }
    }
    let nid = crate::dom_wrapper::dom_node_nid_val(scope, el);
    let op_k: Local<v8::Value> = v8::String::new(scope, "attributes_info").unwrap().into();
    let Some(arr) = call_global_fn(scope, "_domParse", &[op_k, nid])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.length() as usize);
    for i in 0..arr.length() {
        let Some(row) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let ns = row
            .get_index(scope, 0)
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty());
        let prefix = row
            .get_index(scope, 1)
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty());
        let local = row
            .get_index(scope, 2)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let qname = row
            .get_index(scope, 3)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let value = row
            .get_index(scope, 4)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        out.push(AttrRow {
            ns,
            prefix,
            local,
            qname,
            value,
        });
    }
    out
}

fn attr_count_fast(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> usize {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) {
        if let Some(n) = crate::dom_host::with_dom_host(scope, |h| h.attribute_count(nid)) {
            return n;
        }
    }
    attr_rows(scope, el).len()
}

fn attr_at_fast(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<v8::Object>,
    idx: usize,
) -> Option<AttrRow> {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) {
        if let Some(res) = crate::dom_host::with_dom_host(scope, |h| h.attribute_at(nid, idx)) {
            return res;
        }
    }
    attr_rows(scope, el).into_iter().nth(idx)
}

fn attr_by_qname_fast(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<v8::Object>,
    qname: &str,
) -> Option<AttrRow> {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) {
        if let Some(res) =
            crate::dom_host::with_dom_host(scope, |h| h.attribute_by_qname(nid, qname))
        {
            return res;
        }
    }
    attr_rows(scope, el).into_iter().find(|r| r.qname == qname)
}

fn row_key(ns: Option<&str>, local: &str) -> String {
    format!("{}\0{local}", ns.unwrap_or(""))
}

fn is_named_prop(html: bool, qname: &str) -> bool {
    !html || !qname.bytes().any(|b| b.is_ascii_uppercase())
}

fn attr_cache<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Map>> {
    let nodes_wm = ctx_obj(scope, ctx, 0)?;
    if let Some(m) =
        wm_get(scope, nodes_wm, el.into()).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        return Some(m);
    }
    let m = v8::Map::new(scope);
    wm_set(scope, nodes_wm, el.into(), m.into());
    Some(m)
}

fn attr_of_row<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    row: &AttrRow,
) -> Option<Local<'s, v8::Value>> {
    let m = attr_cache(scope, ctx, el)?;
    let key = row_key(row.ns.as_deref(), &row.local);
    let key_js: Local<v8::Value> = v8::String::new(scope, &key).unwrap().into();
    if let Some(a_v) = m.get(scope, key_js) {
        if let Ok(a_obj) = Local::<v8::Object>::try_from(a_v) {
            let ok = v8::String::new(scope, "ownerElement").unwrap();
            if a_obj
                .get(scope, ok.into())
                .map(|oe| oe.strict_equals(el.into()))
                .unwrap_or(false)
            {
                return Some(a_v);
            }
        }
    }
    let q_js: Local<v8::Value> = v8::String::new(scope, &row.qname).unwrap().into();
    let val_js: Local<v8::Value> = v8::String::new(scope, &row.value).unwrap().into();
    let ns_val: Local<v8::Value> = match row.ns.as_deref() {
        Some(n) => v8::String::new(scope, n).unwrap().into(),
        None => v8::null(scope).into(),
    };
    let prefix_js: Local<v8::Value> = match row.prefix.as_deref() {
        Some(p) => v8::String::new(scope, p).unwrap().into(),
        None => v8::null(scope).into(),
    };
    let a = call_global_fn(scope, "__diting_mkAttr", &[q_js, val_js, ns_val, prefix_js])?;
    if let Some(slot_o) = call_global_fn(scope, "__diting_liftSlot", &[a])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let lk = v8::String::new(scope, "localName").unwrap();
        let lv = v8::String::new(scope, &row.local).unwrap();
        slot_o.set(scope, lk.into(), lv.into());
        let ok = v8::String::new(scope, "ownerElement").unwrap();
        slot_o.set(scope, ok.into(), el.into());
    }
    let _ = m.set(scope, key_js, a);
    Some(a)
}

fn detach_row(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<v8::Array>,
    el: Local<v8::Object>,
    row: &AttrRow,
) {
    let Some(m) = ctx_obj(scope, ctx, 0)
        .and_then(|wm| wm_get(scope, wm, el.into()))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let key = row_key(row.ns.as_deref(), &row.local);
    let key_js: Local<v8::Value> = v8::String::new(scope, &key).unwrap().into();
    let Some(a) = m.get(scope, key_js) else {
        return;
    };
    if a.is_undefined() {
        return;
    }
    if let Ok(a_obj) = Local::<v8::Object>::try_from(a) {
        let vk = v8::String::new(scope, "_v").unwrap();
        let vv: Local<v8::Value> = v8::String::new(scope, &row.value).unwrap().into();
        a_obj.set(scope, vk.into(), vv);
    }
    let _ = m.delete(scope, key_js);
    if let Some(slot_o) = call_global_fn(scope, "__diting_liftSlot", &[a])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let ok = v8::String::new(scope, "ownerElement").unwrap();
        let null_v: Local<v8::Value> = v8::null(scope).into();
        slot_o.set(scope, ok.into(), null_v);
    }
}

fn el_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if this.is_object() {
        if let Some(el) = ctx_obj(scope, ctx, 2)
            .and_then(|ow| wm_get(scope, ow, this))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(el);
        }
    }
    illegal_invocation(scope);
    None
}

fn el_ok<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    if this.is_object() && is_instance_of_global(scope, global, this, "Element") {
        if let Ok(o) = Local::<v8::Object>::try_from(this) {
            return Some(o);
        }
    }
    illegal_invocation(scope);
    None
}

fn map_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let maps = ctx_obj(scope, ctx, 1)?;
    if let Some(existing) = wm_get(scope, maps, el.into()) {
        if !existing.is_undefined() {
            return Some(existing);
        }
    }
    let np = ctx_obj(scope, ctx, 3)?;
    let handler = ctx_obj(scope, ctx, 4)?;
    let target = object_create(scope, np)?;
    let proxy = super::dispatch::new_platform_proxy(scope, target, handler)?;
    let owners = ctx_obj(scope, ctx, 2)?;
    wm_set(scope, owners, target.into(), el.into());
    wm_set(scope, owners, proxy.into(), el.into());
    wm_set(scope, maps, el.into(), proxy.into());
    Some(proxy.into())
}

fn find_row_by_name(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<v8::Object>,
    name: &str,
) -> Option<AttrRow> {
    let want = canon_name(scope, el, name);
    attr_by_qname_fast(scope, el, &want)
}

fn find_row_by_ns(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<v8::Object>,
    ns: Option<&str>,
    local: &str,
) -> Option<AttrRow> {
    let ns = ns.filter(|s| !s.is_empty());
    attr_rows(scope, el)
        .into_iter()
        .find(|r| r.ns.as_deref() == ns && r.local == local)
}

fn remove_row<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    row: Option<AttrRow>,
    cls: &str,
    method: &str,
    label: &str,
) -> Option<Local<'s, v8::Value>> {
    let Some(row) = row else {
        let msg = format!(
            "Failed to execute '{method}' on '{cls}': No item with name '{label}' was found."
        );
        let exc = new_dom_exception(scope, &msg, "NotFoundError");
        scope.throw_exception(exc);
        return None;
    };
    let a = attr_of_row(scope, ctx, el, &row)?;
    detach_row(scope, ctx, el, &row);
    if let Some(orig_rem_ns) = ctx_fn(scope, ctx, 6) {
        let ns_js: Local<v8::Value> = match row.ns.as_deref() {
            Some(n) => v8::String::new(scope, n).unwrap().into(),
            None => v8::null(scope).into(),
        };
        let local_js: Local<v8::Value> = v8::String::new(scope, &row.local).unwrap().into();
        orig_rem_ns.call(scope, el.into(), &[ns_js, local_js]);
    }
    Some(a)
}

fn put_attr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    attr_v: Local<'s, v8::Value>,
    cls: &str,
    method: &str,
) -> Option<Local<'s, v8::Value>> {
    let pre = format!("Failed to execute '{method}' on '{cls}'");
    let global = scope.get_current_context().global(scope);
    if !attr_v.is_object() || !is_instance_of_global(scope, global, attr_v, "Attr") {
        fail(scope, "parameter 1 is not of type 'Attr'.", Some(&pre));
        return None;
    }
    let attr = Local::<v8::Object>::try_from(attr_v).ok()?;
    let oek = v8::String::new(scope, "ownerElement").unwrap();
    let owner = attr.get(scope, oek.into())?;
    if owner.strict_equals(el.into()) {
        return Some(attr_v);
    }
    if owner.boolean_value(scope) {
        let msg = format!(
            "{pre}: The node provided is an attribute node that is already an attribute of another Element; attribute nodes must be explicitly cloned."
        );
        let exc = new_dom_exception(scope, &msg, "InUseAttributeError");
        scope.throw_exception(exc);
        return None;
    }
    let nsk = v8::String::new(scope, "namespaceURI").unwrap();
    let nk = v8::String::new(scope, "name").unwrap();
    let lk = v8::String::new(scope, "localName").unwrap();
    let vk = v8::String::new(scope, "value").unwrap();
    let ns_v = attr.get(scope, nsk.into())?;
    let ns_opt = ns_v
        .is_string()
        .then(|| ns_v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty());
    let name_s = attr.get(scope, nk.into())?.to_rust_string_lossy(scope);
    let local_s = attr
        .get(scope, lk.into())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| name_s.clone());
    let m = attr_cache(scope, ctx, el)?;
    let mut old: Local<v8::Value> = v8::null(scope).into();
    if let Some(prev_row) = find_row_by_ns(scope, el, ns_opt.as_deref(), &local_s) {
        if let Some(a) = attr_of_row(scope, ctx, el, &prev_row) {
            old = a;
        }
        detach_row(scope, ctx, el, &prev_row);
    }
    let val = attr.get(scope, vk.into())?;
    let q_js: Local<v8::Value> = v8::String::new(scope, &name_s).unwrap().into();
    if ns_opt.is_some() {
        if let Some(f) = ctx_fn(scope, ctx, 8) {
            f.call(scope, el.into(), &[ns_v, q_js, val])?;
        }
    } else if let Some(f) = ctx_fn(scope, ctx, 9) {
        f.call(scope, el.into(), &[q_js, val])?;
    }
    if let Some(slot_o) = call_global_fn(scope, "__diting_liftSlot", &[attr_v])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        slot_o.set(scope, oek.into(), el.into());
    }
    let key_js: Local<v8::Value> = v8::String::new(scope, &row_key(ns_opt.as_deref(), &local_s))
        .unwrap()
        .into();
    let _ = m.set(scope, key_js, attr_v);
    Some(old)
}

fn reflect_obj<'s>(scope: &mut v8::PinScope<'s, '_>) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let rk = v8::String::new(scope, "Reflect").unwrap();
    Local::<v8::Object>::try_from(global.get(scope, rk.into())?).ok()
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_nnm_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    fail(
        scope,
        "Illegal constructor",
        Some("Failed to construct 'NamedNodeMap'"),
    );
}

unsafe extern "C" fn cb_nnm_proxy_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (t, k, r) = (args.get(0), args.get(1), args.get(2));
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        let el = ctx_obj(scope, ctx, 2)
            .and_then(|ow| {
                wm_get(scope, ow, r)
                    .filter(|v| v.is_object())
                    .or_else(|| wm_get(scope, ow, t).filter(|v| v.is_object()))
            })
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if let Some(idx) = parse_index(&ks) {
            let Some(el) = el else {
                rv.set(v8::undefined(scope).into());
                return;
            };
            if let Some(row) = attr_at_fast(scope, el, idx as usize) {
                if let Some(a) = attr_of_row(scope, ctx, el, &row) {
                    rv.set(a);
                }
            } else {
                rv.set(v8::undefined(scope).into());
            }
            return;
        }
        if let (Some(el), Ok(t_obj)) = (el, Local::<v8::Object>::try_from(t)) {
            if !t_obj.has(scope, k).unwrap_or(false) && is_named_prop(is_html_el(scope, el), &ks) {
                if let Some(row) = attr_by_qname_fast(scope, el, &ks) {
                    if let Some(a) = attr_of_row(scope, ctx, el, &row) {
                        rv.set(a);
                    }
                    return;
                }
            }
        }
    }
    if let Some(v) = reflect_obj(scope).and_then(|rf| call_method(scope, rf, "get", &[t, k, r])) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_nnm_proxy_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (t, k) = (args.get(0), args.get(1));
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(el) = ctx_obj(scope, ctx, 2)
            .and_then(|ow| wm_get(scope, ow, t))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(idx) = parse_index(&ks) {
                let has = (idx as usize) < attr_count_fast(scope, el);
                rv.set(v8::Boolean::new(scope, has).into());
                return;
            }
            if is_named_prop(is_html_el(scope, el), &ks)
                && attr_by_qname_fast(scope, el, &ks).is_some()
            {
                rv.set(v8::Boolean::new(scope, true).into());
                return;
            }
        }
    }
    if let Some(v) = reflect_obj(scope).and_then(|rf| call_method(scope, rf, "has", &[t, k])) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_nnm_proxy_ownkeys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let t = args.get(0);
    let el_opt = ctx_obj(scope, ctx, 2)
        .and_then(|ow| wm_get(scope, ow, t))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let (rows, html) = match el_opt {
        Some(el) => (attr_rows(scope, el), is_html_el(scope, el)),
        None => (Vec::new(), false),
    };
    let mut keys: Vec<String> = (0..rows.len()).map(|i| i.to_string()).collect();
    for r in rows {
        if is_named_prop(html, &r.qname) && !keys.contains(&r.qname) {
            keys.push(r.qname);
        }
    }
    let out = v8::Array::new(scope, 0);
    let mut idx = 0u32;
    for k in keys {
        out.set_index(scope, idx, v8::String::new(scope, &k).unwrap().into());
        idx += 1;
    }
    if let Some(tk) = reflect_obj(scope)
        .and_then(|rf| call_method(scope, rf, "ownKeys", &[t]))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..tk.length() {
            if let Some(v) = tk.get_index(scope, i) {
                out.set_index(scope, idx, v);
                idx += 1;
            }
        }
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_nnm_proxy_gopd(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (t, k) = (args.get(0), args.get(1));
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(el) = ctx_obj(scope, ctx, 2)
            .and_then(|ow| wm_get(scope, ow, t))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let target = if let Some(idx) = parse_index(&ks) {
                attr_at_fast(scope, el, idx as usize).map(|r| (r, true))
            } else if is_named_prop(is_html_el(scope, el), &ks) {
                attr_by_qname_fast(scope, el, &ks).map(|r| (r, false))
            } else {
                None
            };
            if let Some((row, enumerable)) = target {
                if let Some(a) = attr_of_row(scope, ctx, el, &row) {
                    let d = v8::Object::new(scope);
                    let vk = v8::String::new(scope, "value").unwrap();
                    let wk = v8::String::new(scope, "writable").unwrap();
                    let ek = v8::String::new(scope, "enumerable").unwrap();
                    let ck = v8::String::new(scope, "configurable").unwrap();
                    let wv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
                    let ev: Local<v8::Value> = v8::Boolean::new(scope, enumerable).into();
                    let cv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
                    d.set(scope, vk.into(), a);
                    d.set(scope, wk.into(), wv);
                    d.set(scope, ek.into(), ev);
                    d.set(scope, ck.into(), cv);
                    rv.set(d.into());
                }
                return;
            }
        }
    }
    if let Some(v) = reflect_obj(scope)
        .and_then(|rf| call_method(scope, rf, "getOwnPropertyDescriptor", &[t, k]))
    {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_nnm_length_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(el) = el_of(scope, ctx, args.this().into()) else {
        return;
    };
    let len = attr_count_fast(scope, el) as u32;
    ReturnValue::from_function_callback_info(info)
        .set(v8::Integer::new_from_unsigned(scope, len).into());
}

unsafe extern "C" fn cb_nnm_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(el) = el_of(scope, ctx, args.this().into()) else {
        return;
    };
    let pre = "Failed to execute 'item' on 'NamedNodeMap'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(n) = unsigned_long(scope, args.get(0), pre) else {
        return;
    };
    if let Some(row) = attr_at_fast(scope, el, n as usize) {
        if let Some(a) = attr_of_row(scope, ctx, el, &row) {
            rv.set(a);
        }
    } else {
        rv.set(v8::null(scope).into());
    }
}

/// Tag 0: NNM.getNamedItem, 1: NNM.removeNamedItem, 2: Element.getAttributeNode.
unsafe extern "C" fn cb_attr_by_name(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some((tag, ctx)) = read_tag_ctx(scope, args.data()) else {
        return;
    };
    let el = if tag == 2 {
        el_ok(scope, args.this().into())
    } else {
        el_of(scope, ctx, args.this().into())
    };
    let Some(el) = el else {
        return;
    };
    let pre = match tag {
        0 => "Failed to execute 'getNamedItem' on 'NamedNodeMap'",
        1 => "Failed to execute 'removeNamedItem' on 'NamedNodeMap'",
        _ => "Failed to execute 'getAttributeNode' on 'Element'",
    };
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(label) = dom_string(scope, args.get(0), pre) else {
        return;
    };
    let row = find_row_by_name(scope, el, &label);
    if tag == 1 {
        if let Some(a) = remove_row(
            scope,
            ctx,
            el,
            row,
            "NamedNodeMap",
            "removeNamedItem",
            &label,
        ) {
            rv.set(a);
        }
    } else {
        match row {
            None => rv.set(v8::null(scope).into()),
            Some(row) => {
                if let Some(a) = attr_of_row(scope, ctx, el, &row) {
                    rv.set(a);
                }
            }
        }
    }
}

/// Tag 0: NNM.getNamedItemNS, 1: NNM.removeNamedItemNS, 2: Element.getAttributeNodeNS.
unsafe extern "C" fn cb_attr_by_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some((tag, ctx)) = read_tag_ctx(scope, args.data()) else {
        return;
    };
    let el = if tag == 2 {
        el_ok(scope, args.this().into())
    } else {
        el_of(scope, ctx, args.this().into())
    };
    let Some(el) = el else {
        return;
    };
    let pre = match tag {
        0 => "Failed to execute 'getNamedItemNS' on 'NamedNodeMap'",
        1 => "Failed to execute 'removeNamedItemNS' on 'NamedNodeMap'",
        _ => "Failed to execute 'getAttributeNodeNS' on 'Element'",
    };
    if !require_args(scope, args.length(), 2, pre) {
        return;
    }
    let ns_arg = args.get(0);
    let ns = if ns_arg.is_null_or_undefined() {
        None
    } else if tag == 2 {
        match js_string_coerce(scope, ns_arg) {
            Some(s) => Some(s),
            None => return,
        }
    } else {
        match dom_string(scope, ns_arg, pre) {
            Some(s) => Some(s),
            None => return,
        }
    };
    let local = if tag == 2 {
        js_string_coerce(scope, args.get(1))
    } else {
        dom_string(scope, args.get(1), pre)
    };
    let Some(local) = local else {
        return;
    };
    let row = find_row_by_ns(scope, el, ns.as_deref(), &local);
    if tag == 1 {
        let label = format!("{}::{}", ns.as_deref().unwrap_or(""), local);
        if let Some(a) = remove_row(
            scope,
            ctx,
            el,
            row,
            "NamedNodeMap",
            "removeNamedItemNS",
            &label,
        ) {
            rv.set(a);
        }
    } else {
        match row {
            None => rv.set(v8::null(scope).into()),
            Some(row) => {
                if let Some(a) = attr_of_row(scope, ctx, el, &row) {
                    rv.set(a);
                }
            }
        }
    }
}

/// Tag 0: NNM.setNamedItem, 1: NNM.setNamedItemNS, 2: Element.setAttributeNode, 3: Element.setAttributeNodeNS.
unsafe extern "C" fn cb_attr_set_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some((tag, ctx)) = read_tag_ctx(scope, args.data()) else {
        return;
    };
    let (cls, method, el) = match tag {
        0 => (
            "NamedNodeMap",
            "setNamedItem",
            el_of(scope, ctx, args.this().into()),
        ),
        1 => (
            "NamedNodeMap",
            "setNamedItemNS",
            el_of(scope, ctx, args.this().into()),
        ),
        2 => (
            "Element",
            "setAttributeNode",
            el_ok(scope, args.this().into()),
        ),
        _ => (
            "Element",
            "setAttributeNodeNS",
            el_ok(scope, args.this().into()),
        ),
    };
    let Some(el) = el else {
        return;
    };
    if !require_args(
        scope,
        args.length(),
        1,
        &format!("Failed to execute '{method}' on '{cls}'"),
    ) {
        return;
    }
    if let Some(old) = put_attr(scope, ctx, el, args.get(0), cls, method) {
        ReturnValue::from_function_callback_info(info).set(old);
    }
}

unsafe extern "C" fn cb_el_attributes_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(el) = el_ok(scope, args.this().into()) else {
        return;
    };
    if let Some(p) = map_of(scope, ctx, el) {
        ReturnValue::from_function_callback_info(info).set(p);
    }
}

unsafe extern "C" fn cb_el_remove_attr_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(el) = el_ok(scope, args.this().into()) else {
        return;
    };
    let pre = "Failed to execute 'removeAttributeNode' on 'Element'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let a_v = args.get(0);
    let global = scope.get_current_context().global(scope);
    if !a_v.is_object() || !is_instance_of_global(scope, global, a_v, "Attr") {
        fail(scope, "parameter 1 is not of type 'Attr'.", Some(pre));
        return;
    }
    let Ok(a) = Local::<v8::Object>::try_from(a_v) else {
        return;
    };
    let oek = v8::String::new(scope, "ownerElement").unwrap();
    if !a
        .get(scope, oek.into())
        .map(|v| v.strict_equals(el.into()))
        .unwrap_or(false)
    {
        let exc = new_dom_exception(
            scope,
            &format!("{pre}: The node provided is owned by another element."),
            "NotFoundError",
        );
        scope.throw_exception(exc);
        return;
    }
    let nsk = v8::String::new(scope, "namespaceURI").unwrap();
    let lk = v8::String::new(scope, "localName").unwrap();
    let ns_v = a
        .get(scope, nsk.into())
        .unwrap_or_else(|| v8::null(scope).into());
    let Some(local_v) = a.get(scope, lk.into()) else {
        return;
    };
    let ns_opt = ns_v
        .is_string()
        .then(|| ns_v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty());
    let local_s = local_v.to_rust_string_lossy(scope);
    if let Some(row) = find_row_by_ns(scope, el, ns_opt.as_deref(), &local_s) {
        detach_row(scope, ctx, el, &row);
    }
    if let Some(orig_rem_ns) = ctx_fn(scope, ctx, 6) {
        orig_rem_ns.call(scope, el.into(), &[ns_v, local_v]);
    }
    ReturnValue::from_function_callback_info(info).set(a_v);
}

unsafe extern "C" fn cb_el_remove_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(el) = el_ok(scope, args.this().into()) else {
        return;
    };
    let pre = "Failed to execute 'removeAttribute' on 'Element'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(name) = dom_string(scope, args.get(0), pre) else {
        return;
    };
    let q = canon_name(scope, el, &name);
    if let Some(row) = find_row_by_name(scope, el, &name) {
        detach_row(scope, ctx, el, &row);
    }
    if let Some(orig_rem) = ctx_fn(scope, ctx, 5) {
        let q_js: Local<v8::Value> = v8::String::new(scope, &q).unwrap().into();
        orig_rem.call(scope, el.into(), &[q_js]);
    }
}

unsafe extern "C" fn cb_el_remove_attr_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(el) = el_ok(scope, args.this().into()) else {
        return;
    };
    if !require_args(
        scope,
        args.length(),
        2,
        "Failed to execute 'removeAttributeNS' on 'Element'",
    ) {
        return;
    }
    let ns_arg = args.get(0);
    let ns = if ns_arg.is_null_or_undefined() {
        None
    } else {
        match js_string_coerce(scope, ns_arg) {
            Some(s) => Some(s),
            None => return,
        }
    };
    let Some(local) = js_string_coerce(scope, args.get(1)) else {
        return;
    };
    if let Some(row) = find_row_by_ns(scope, el, ns.as_deref(), &local) {
        detach_row(scope, ctx, el, &row);
    }
    if let Some(orig_rem_ns) = ctx_fn(scope, ctx, 6) {
        let argv: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
        if let Some(v) = orig_rem_ns.call(scope, el.into(), &argv) {
            ReturnValue::from_function_callback_info(info).set(v);
        }
    }
}

/// Tag 0: toggleAttribute, 1: getAttributeNS, 2: hasAttributeNS.
unsafe extern "C" fn cb_el_toggle_get_has_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some((tag, ctx)) = read_tag_ctx(scope, args.data()) else {
        return;
    };
    let Some(el) = el_ok(scope, args.this().into()) else {
        return;
    };
    if tag == 0 {
        if !require_args(
            scope,
            args.length(),
            1,
            "Failed to execute 'toggleAttribute' on 'Element'",
        ) {
            return;
        }
        let Some(name) = js_string_coerce(scope, args.get(0)) else {
            return;
        };
        if !super::dom_names::is_valid_attribute_name(&name) {
            let exc = new_dom_exception(
                scope,
                &format!("Failed to execute 'toggleAttribute' on 'Element': The attribute name provided ('{name}') contains an invalid character."),
                "InvalidCharacterError",
            );
            scope.throw_exception(exc);
            return;
        }
        let force_off =
            args.length() < 2 || args.get(1).is_undefined() || !args.get(1).boolean_value(scope);
        if force_off {
            if let Some(row) = find_row_by_name(scope, el, &name) {
                detach_row(scope, ctx, el, &row);
            }
        }
        if let Some(orig_toggle) = ctx_fn(scope, ctx, 7) {
            let argv: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
            if let Some(v) = orig_toggle.call(scope, el.into(), &argv) {
                rv.set(v);
            }
        }
        return;
    }
    let pre = if tag == 1 {
        "Failed to execute 'getAttributeNS' on 'Element'"
    } else {
        "Failed to execute 'hasAttributeNS' on 'Element'"
    };
    if !require_args(scope, args.length(), 2, pre) {
        return;
    }
    let ns_arg = args.get(0);
    let want = if ns_arg.is_null_or_undefined() {
        String::new()
    } else {
        match js_string_coerce(scope, ns_arg) {
            Some(s) => s,
            None => return,
        }
    };
    let Some(local) = js_string_coerce(scope, args.get(1)) else {
        return;
    };
    let nid_k = v8::String::new(scope, "_nid").unwrap();
    let nid = el
        .get(scope, nid_k.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let op_k: Local<v8::Value> = v8::String::new(scope, "get_attribute_ns").unwrap().into();
    let arg_js: Local<v8::Value> = v8::String::new(scope, &format!("{want}\0{local}"))
        .unwrap()
        .into();
    if let Some(res) = call_global_fn(scope, "_domParse", &[op_k, nid, arg_js]) {
        if tag == 1 {
            rv.set(res);
        } else {
            rv.set(v8::Boolean::new(scope, !res.is_null()).into());
        }
    }
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn def_tagged(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    target: Local<v8::Object>,
    ctx: Local<v8::Array>,
    name: &str,
    len: i32,
    cb: RawCb,
    tag: i32,
) {
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, v8::Integer::new(scope, tag).into());
    pair.set_index(scope, 1, ctx.into());
    let pslot = alloc_patch_slot(scope, global, pair.into());
    define_method_on(scope, target, name, len, cb, Some(pslot));
}

pub fn install_attributes_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let ek = v8::String::new(scope, "Element").unwrap();
    let pk = v8::String::new(scope, "prototype").unwrap();
    let Some(ep) = global
        .get(scope, ek.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| c.get(scope, pk.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let (Some(nodes_wm), Some(maps_wm), Some(owners_wm)) = (
        new_weak_map(scope, global),
        new_weak_map(scope, global),
        new_weak_map(scope, global),
    ) else {
        return;
    };

    let Some((nnm_ctor, np)) =
        build_iface(scope, global, "NamedNodeMap", 0, cb_nnm_illegal_ctor, None)
    else {
        return;
    };

    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let handler = v8::Object::new(scope);
    let ctx = v8::Array::new(scope, 12);
    ctx.set_index(scope, 0, nodes_wm.into());
    ctx.set_index(scope, 1, maps_wm.into());
    ctx.set_index(scope, 2, owners_wm.into());
    ctx.set_index(scope, 3, np.into());
    ctx.set_index(scope, 4, handler.into());
    for (i, name) in [
        "removeAttribute",
        "removeAttributeNS",
        "toggleAttribute",
        "setAttributeNS",
        "setAttribute",
        "getAttribute",
        "getAttributeNames",
    ]
    .iter()
    .enumerate()
    {
        let k = v8::String::new(scope, name).unwrap();
        ctx.set_index(
            scope,
            5 + i as u32,
            ep.get(scope, k.into()).unwrap_or(undef),
        );
    }

    let ctx_slot = alloc_patch_slot(scope, global, ctx.into());
    for &(name, cb) in &[
        ("get", cb_nnm_proxy_get as RawCb),
        ("has", cb_nnm_proxy_has as RawCb),
        ("ownKeys", cb_nnm_proxy_ownkeys as RawCb),
        ("getOwnPropertyDescriptor", cb_nnm_proxy_gopd as RawCb),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, 0, Some(ctx_slot)) {
            let k = v8::String::new(scope, name).unwrap();
            handler.set(scope, k.into(), f.into());
        }
    }

    if let Some(g) = make_native_fn(scope, cb_nnm_length_get, "get length", 0, Some(ctx_slot)) {
        let lk: Local<Name> = v8::String::new(scope, "length").unwrap().into();
        define_accessor(scope, &h, np, lk, Some(g), None, true, true);
    }
    def_tagged(
        scope,
        global,
        np,
        ctx,
        "getNamedItem",
        1,
        cb_attr_by_name,
        0,
    );
    def_tagged(
        scope,
        global,
        np,
        ctx,
        "getNamedItemNS",
        2,
        cb_attr_by_ns,
        0,
    );
    define_method_on(scope, np, "item", 1, cb_nnm_item, Some(ctx_slot));
    def_tagged(
        scope,
        global,
        np,
        ctx,
        "removeNamedItem",
        1,
        cb_attr_by_name,
        1,
    );
    def_tagged(
        scope,
        global,
        np,
        ctx,
        "removeNamedItemNS",
        2,
        cb_attr_by_ns,
        1,
    );
    def_tagged(
        scope,
        global,
        np,
        ctx,
        "setNamedItem",
        1,
        cb_attr_set_node,
        0,
    );
    def_tagged(
        scope,
        global,
        np,
        ctx,
        "setNamedItemNS",
        1,
        cb_attr_set_node,
        1,
    );

    let ak = v8::String::new(scope, "Array").unwrap();
    let vk = v8::String::new(scope, "values").unwrap();
    if let Some(arr_values) = global
        .get(scope, ak.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| a.get(scope, pk.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| p.get(scope, vk.into()))
    {
        let sym_iter: Local<Name> = v8::Symbol::get_iterator(scope).into();
        let _ = np.define_own_property(scope, sym_iter, arr_values, PropertyAttribute::DONT_ENUM);
    }
    seal_iface(scope, nnm_ctor, np);

    if let Some(g) = make_native_fn(
        scope,
        cb_el_attributes_get,
        "get attributes",
        0,
        Some(ctx_slot),
    ) {
        let ak2: Local<Name> = v8::String::new(scope, "attributes").unwrap().into();
        define_accessor(scope, &h, ep, ak2, Some(g), None, true, true);
    }
    def_tagged(
        scope,
        global,
        ep,
        ctx,
        "getAttributeNode",
        1,
        cb_attr_by_name,
        2,
    );
    def_tagged(
        scope,
        global,
        ep,
        ctx,
        "getAttributeNodeNS",
        2,
        cb_attr_by_ns,
        2,
    );
    def_tagged(
        scope,
        global,
        ep,
        ctx,
        "setAttributeNode",
        1,
        cb_attr_set_node,
        2,
    );
    def_tagged(
        scope,
        global,
        ep,
        ctx,
        "setAttributeNodeNS",
        1,
        cb_attr_set_node,
        3,
    );
    define_method_on(
        scope,
        ep,
        "removeAttributeNode",
        1,
        cb_el_remove_attr_node,
        Some(ctx_slot),
    );
    define_method_on(
        scope,
        ep,
        "removeAttribute",
        1,
        cb_el_remove_attr,
        Some(ctx_slot),
    );
    define_method_on(
        scope,
        ep,
        "removeAttributeNS",
        2,
        cb_el_remove_attr_ns,
        Some(ctx_slot),
    );
    def_tagged(
        scope,
        global,
        ep,
        ctx,
        "toggleAttribute",
        1,
        cb_el_toggle_get_has_attr,
        0,
    );
    def_tagged(
        scope,
        global,
        ep,
        ctx,
        "getAttributeNS",
        2,
        cb_el_toggle_get_has_attr,
        1,
    );
    def_tagged(
        scope,
        global,
        ep,
        ctx,
        "hasAttributeNS",
        2,
        cb_el_toggle_get_has_attr,
        2,
    );
}
