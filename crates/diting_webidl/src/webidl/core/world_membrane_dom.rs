//! Extended DOM membrane wrappers for CDP isolated worlds:
//! - Collections (`NodeList`, `HTMLCollection`, `HTMLFormControlsCollection`,
//!   `HTMLOptionsCollection`, `RadioNodeList`) and undetectable `HTMLAllCollection`
//! - Traversal / Range / XPath / Selection (`TreeWalker`, `NodeIterator`,
//!   `Range`, `StaticRange`, `XPathResult`, `Selection`)
//! - DOM `Event` view proxy & listener wrapping (`Element`, `Document`, `Window`)
//! - `MutationObserver` & `MutationRecord` membrane wrappers
//! - Isolated-world `Comment` / `Text` / `DocumentFragment` / `Range` constructors
//! - `TreeWalker` / `NodeIterator` `NodeFilter` argument wrapping

use super::*;
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{istr, set_prop_bool};

/// True only when `val` is a genuine JS/native function (`typeof val === "function"`),
/// excluding undetectable callable host objects such as `document.all` (`typeof === "undefined"`).
#[inline]
pub(super) fn is_typeof_function(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> bool {
    if !val.is_function() {
        return false;
    }
    let fn_ty = istr(scope, b"function");
    val.type_of(scope).strict_equals(fn_ty.into())
}

#[inline]
pub(super) fn is_wrappable_obj(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> bool {
    val.is_object() && !is_typeof_function(scope, val)
}

pub(super) fn parse_array_index(s: &str) -> Option<u32> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    s.parse::<u32>().ok().filter(|&n| n < u32::MAX)
}

fn maybe_wrap_dom_value_depth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    val: Local<'s, v8::Value>,
    depth: u8,
) -> Local<'s, v8::Value> {
    if !is_wrappable_obj(scope, val) {
        return val;
    }
    if depth < 2 && val.is_array() {
        if let Some(arr) = as_arr(val) {
            let len = arr.length();
            let mut changed = false;
            let mut mapped: Vec<Local<'s, v8::Value>> = Vec::with_capacity(len as usize);
            for i in 0..len {
                let item = arr
                    .get_index(scope, i)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let w_item = maybe_wrap_dom_value_depth(scope, global, ms, w, item, depth + 1);
                if !w_item.strict_equals(item) {
                    changed = true;
                }
                mapped.push(w_item);
            }
            if changed {
                return v8::Array::new_with_elements(scope, &mapped).into();
            }
            return val;
        }
    }
    let unwrapped = unwrap_val(scope, ms, val);
    let Some(obj) = as_obj(unwrapped) else {
        return unwrapped;
    };
    if let Some(cached) = cached_wrapper(scope, ms, w, obj) {
        return cached;
    }
    if idx_obj(scope, w, W_REAL_DOC).is_some_and(|rd| rd.strict_equals(obj.into())) {
        if let Some(doc_proxy) = doc::create_world_document(scope, ms, w) {
            return doc_proxy;
        }
    }
    if idx_obj(scope, w, W_HOST_WIN).is_some_and(|hw| hw.strict_equals(obj.into())) {
        if let Some(iso_win) = w
            .get_index(scope, W_ISO_WIN)
            .filter(|v| !v.is_null_or_undefined())
        {
            return iso_win;
        }
    }
    if idx_obj(scope, w, W_REAL_HIST).is_some_and(|rh| rh.strict_equals(obj.into())) {
        if let Some(hp) = w.get_index(scope, W_HIST).filter(|v| !v.is_null()) {
            return hp;
        }
    }
    if idx_obj(scope, w, W_REAL_NAV).is_some_and(|rn| rn.strict_equals(obj.into())) {
        if let Some(np) = w.get_index(scope, W_NAV).filter(|v| !v.is_null()) {
            return np;
        }
    }
    if crate::dom_wrapper::dom_node_nid(scope, obj).is_some()
        || proto_chain_matches(scope, global, obj, "Node")
    {
        return ops::wrap_element(scope, ms, w, obj.into());
    }
    if proto_chain_matches(scope, global, obj, "HTMLAllCollection") {
        return wrap_html_all_proxy(scope, ms, w, obj);
    }
    if proto_chain_matches(scope, global, obj, "HTMLCollection") {
        return wrap_collection_proxy(scope, ms, w, obj, true);
    }
    if proto_chain_matches(scope, global, obj, "NodeList") {
        return wrap_collection_proxy(scope, ms, w, obj, false);
    }
    for iface in [
        "TreeWalker",
        "NodeIterator",
        "Range",
        "StaticRange",
        "XPathResult",
        "Selection",
    ] {
        if proto_chain_matches(scope, global, obj, iface) {
            return ops::wrap_element(scope, ms, w, obj.into());
        }
    }
    val
}

pub(super) fn maybe_wrap_dom_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    maybe_wrap_dom_value_depth(scope, global, ms, w, val, 0)
}

// ============================================================================
// Collection (`NodeList`, `HTMLCollection`, `HTMLAllCollection`) membrane Proxy
// ============================================================================

fn is_live_table_col(scope: &mut v8::PinScope<'_, '_>, real_col: Local<'_, v8::Object>) -> bool {
    if !real_col.is_proxy() {
        return false;
    }
    let Some(raw) = super::super::dispatch::unwrap_platform_proxy(scope, real_col) else {
        return false;
    };
    let k = v8_str(scope, "diting#live-table-col");
    let pk = v8::Private::for_api(scope, Some(k));
    raw.get_private(scope, pk).is_some_and(|v| v.is_true())
}

fn col_length<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'_, v8::Array>,
    proto: Local<'s, v8::Value>,
    real_col: Local<'_, v8::Object>,
) -> u32 {
    if is_live_table_col(scope, real_col) {
        return prop_u32(scope, real_col, "length").unwrap_or(0);
    }
    let lk = istr(scope, b"length");
    if let Some(d) = find_proto_desc(scope, ms, proto, lk.into()) {
        if let Some(g) = prop_fn(scope, d, "get") {
            if let Some(v) = g.call(scope, real_col.into(), &[]) {
                return v.uint32_value(scope).unwrap_or(0);
            }
        }
    }
    prop_u32(scope, real_col, "length").unwrap_or(0)
}

fn col_named_item<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'_, v8::Array>,
    proto: Local<'s, v8::Value>,
    real_col: Local<'_, v8::Object>,
    prop: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if is_live_table_col(scope, real_col) {
        return call_method(scope, real_col, "namedItem", &[prop])
            .filter(|v| !v.is_null_or_undefined());
    }
    let nk = istr(scope, b"namedItem");
    if let Some(d) = find_proto_desc(scope, ms, proto, nk.into()) {
        if let Some(f) = get_prop(scope, d, "value").and_then(as_fn) {
            return f
                .call(scope, real_col.into(), &[prop])
                .filter(|v| !v.is_null_or_undefined());
        }
    }
    None
}

webidl_cb!(pub(super) fn cb_col_iter_next(scope, global, args, mut rv) -> Option<()> {
    let ictx = as_arr(args.data())?;
    let ms = idx_arr(scope, ictx, 0)?;
    let w = idx_arr(scope, ictx, 1)?;
    let inner_it = idx_obj(scope, ictx, 2)?;
    let is_entries = idx_bool(scope, ictx, 3);
    let step = call_method(scope, inner_it, "next", &[]).and_then(as_obj)?;
    let res = v8::Object::new(scope);
    if prop_bool(scope, step, "done") {
        let undef = v8::undefined(scope);
        set_prop(scope, res, "value", undef.into());
        set_prop_bool(scope, res, "done", true);
        rv.set(res.into());
        return None;
    }
    let raw_val = get_prop(scope, step, "value").unwrap_or_else(|| v8::undefined(scope).into());
    let out_val: Local<v8::Value> = if is_entries {
        if let Some(pair) = as_obj(raw_val) {
            let k = pair
                .get_index(scope, 0)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let v = pair
                .get_index(scope, 1)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let wv = maybe_wrap_dom_value(scope, global, ms, w, v);
            v8::Array::new_with_elements(scope, &[k, wv]).into()
        } else {
            raw_val
        }
    } else {
        maybe_wrap_dom_value(scope, global, ms, w, raw_val)
    };
    set_prop(scope, res, "value", out_val);
    set_prop_bool(scope, res, "done", false);
    rv.set(res.into());
});

fn make_wrapped_dom_iter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    inner_it: Local<'s, v8::Object>,
    is_entries: bool,
) -> Local<'s, v8::Object> {
    let iter = v8::Object::new(scope);
    if let Some(ip) = ms.get_index(scope, MS_ITER_PROTO).filter(|v| v.is_object()) {
        let _ = iter.set_prototype(scope, ip);
    }
    let ent_b = v8::Boolean::new(scope, is_entries);
    let ictx =
        v8::Array::new_with_elements(scope, &[ms.into(), w.into(), inner_it.into(), ent_b.into()]);
    if let Some(next_fn) = make_native_fn(scope, cb_col_iter_next, "next", 0, Some(ictx.into())) {
        def_method(scope, iter, "next", next_fn.into());
    }
    iter
}

webidl_cb!(pub(super) fn cb_col_foreach_cb(scope, global, args) -> Option<()> {
    let fctx = as_arr(args.data())?;
    let ms = idx_arr(scope, fctx, 0)?;
    let w = idx_arr(scope, fctx, 1)?;
    let col_proxy = fctx.get_index(scope, 2)?;
    let user_cb = idx_fn(scope, fctx, 3)?;
    let this_arg = fctx
        .get_index(scope, 4)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let wv = maybe_wrap_dom_value(scope, global, ms, w, args.get(0));
    let _ = user_cb.call(scope, this_arg, &[wv, args.get(1), col_proxy]);
});

webidl_cb!(pub(super) fn cb_col_method_call(scope, global, args, mut rv) -> Option<()> {
    let mctx = as_arr(args.data())?;
    let cctx = idx_arr(scope, mctx, 0)?;
    let method_fn = idx_fn(scope, mctx, 1)?;
    let p = mctx.get_index(scope, 2)?;
    let ms = idx_arr(scope, cctx, 0)?;
    let w = idx_arr(scope, cctx, 1)?;
    let real_col = idx_obj(scope, cctx, 2)?;
    let col_proxy = cctx.get_index(scope, 5)?;

    let iter_sym = v8::Symbol::get_iterator(scope);
    if p.strict_equals(iter_sym.into()) {
        if let Some(it) = method_fn.call(scope, real_col.into(), &[]).and_then(as_obj) {
            rv.set(make_wrapped_dom_iter(scope, ms, w, it, false).into());
        }
        return None;
    }
    if p.is_string() {
        let ps = p.to_rust_string_lossy(scope);
        if ps == "values" || ps == "entries" {
            if let Some(it) = method_fn.call(scope, real_col.into(), &[]).and_then(as_obj) {
                rv.set(make_wrapped_dom_iter(scope, ms, w, it, ps == "entries").into());
            }
            return None;
        }
        if ps == "forEach" {
            let fctx = v8::Array::new_with_elements(
                scope,
                &[ms.into(), w.into(), col_proxy, args.get(0), args.get(1)],
            );
            if let Some(tramp) =
                make_native_fn(scope, cb_col_foreach_cb, "", 3, Some(fctx.into()))
            {
                let _ = method_fn.call(scope, real_col.into(), &[tramp.into()]);
            }
            return None;
        }
    }
    let argc = args.length();
    let mut call_args = Vec::with_capacity(argc.max(0) as usize);
    for i in 0..argc {
        call_args.push(unwrap_val(scope, ms, args.get(i)));
    }
    if let Some(r) = method_fn.call(scope, real_col.into(), &call_args) {
        rv.set(maybe_wrap_dom_value(scope, global, ms, w, r));
    }
});

webidl_cb!(pub(super) fn cb_col_proxy_get(scope, global, args, mut rv) -> Option<()> {
    let cctx = as_arr(args.data())?;
    let ms = idx_arr(scope, cctx, 0)?;
    let w = idx_arr(scope, cctx, 1)?;
    let real_col = idx_obj(scope, cctx, 2)?;
    let proto = cctx.get_index(scope, 3)?;
    let is_html_col = idx_bool(scope, cctx, 4);
    let t = as_obj(args.get(0))?;
    let p = args.get(1);

    if has_own(scope, t, p) {
        rv_opt(&mut rv, t.get(scope, p));
        return None;
    }
    if p.is_string() {
        let ps = p.to_rust_string_lossy(scope);
        if let Some(idx) = parse_array_index(&ps) {
            let len = col_length(scope, ms, proto, real_col);
            if idx < len {
                if let Some(v) = real_col.get_index(scope, idx) {
                    rv.set(maybe_wrap_dom_value(scope, global, ms, w, v));
                    return None;
                }
            }
            rv.set_undefined();
            return None;
        }
    }
    if is_live_table_col(scope, real_col) {
        let iter_sym = v8::Symbol::get_iterator(scope);
        let is_table_method = p.strict_equals(iter_sym.into())
            || (p.is_string()
                && matches!(
                    p.to_rust_string_lossy(scope).as_str(),
                    "item" | "namedItem"
                ));
        if p.is_string() && p.to_rust_string_lossy(scope) == "length" {
            rv_opt(&mut rv, real_col.get(scope, p));
            return None;
        }
        if is_table_method {
            if let Some(mfn) = real_col.get(scope, p).and_then(as_fn) {
                let mctx = v8::Array::new_with_elements(scope, &[cctx.into(), mfn.into(), p]);
                rv_opt(
                    &mut rv,
                    make_native_fn(scope, cb_col_method_call, "", 0, Some(mctx.into())),
                );
                return None;
            }
        }
    }
    if let Some(d) = find_proto_desc(scope, ms, proto, p) {
        if let Some(getter) = prop_fn(scope, d, "get") {
            if let Some(v) = getter.call(scope, real_col.into(), &[]) {
                rv.set(maybe_wrap_dom_value(scope, global, ms, w, v));
            }
            return None;
        }
        if let Some(dval) = get_prop(scope, d, "value") {
            if is_typeof_function(scope, dval) {
                if let Some(mfn) = as_fn(dval) {
                    let mctx = v8::Array::new_with_elements(scope, &[cctx.into(), mfn.into(), p]);
                    rv_opt(
                        &mut rv,
                        make_native_fn(scope, cb_col_method_call, "", 0, Some(mctx.into())),
                    );
                    return None;
                }
            }
            rv.set(dval);
            return None;
        }
        rv.set_undefined();
        return None;
    }
    if is_html_col && p.is_string() {
        if let Some(v) = col_named_item(scope, ms, proto, real_col, p) {
            rv.set(maybe_wrap_dom_value(scope, global, ms, w, v));
            return None;
        }
    }
    rv.set_undefined();
});

webidl_cb!(pub(super) fn cb_col_proxy_set(scope, args, mut rv) -> Option<()> {
    let cctx = as_arr(args.data())?;
    let ms = idx_arr(scope, cctx, 0)?;
    let real_col = idx_obj(scope, cctx, 2)?;
    let proto = cctx.get_index(scope, 3)?;
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    let v = args.get(2);
    if let Some(d) = find_proto_desc(scope, ms, proto, p) {
        if let Some(setter) = prop_fn(scope, d, "set") {
            let uv = unwrap_val(scope, ms, v);
            let _ = setter.call(scope, real_col.into(), &[uv]);
            rv.set_bool(true);
            return None;
        }
    }
    let _ = t.set(scope, p, v);
    rv.set_bool(true);
});

webidl_cb!(pub(super) fn cb_col_proxy_has(scope, args, mut rv) -> Option<()> {
    let cctx = as_arr(args.data())?;
    let ms = idx_arr(scope, cctx, 0)?;
    let real_col = idx_obj(scope, cctx, 2)?;
    let proto = cctx.get_index(scope, 3)?;
    let is_html_col = idx_bool(scope, cctx, 4);
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    if has_own(scope, t, p) {
        rv.set_bool(true);
        return None;
    }
    if p.is_string() {
        let ps = p.to_rust_string_lossy(scope);
        if let Some(idx) = parse_array_index(&ps) {
            rv.set_bool(idx < col_length(scope, ms, proto, real_col));
            return None;
        }
    }
    if find_proto_desc(scope, ms, proto, p).is_some() {
        rv.set_bool(true);
        return None;
    }
    if is_html_col && p.is_string() {
        rv.set_bool(col_named_item(scope, ms, proto, real_col, p).is_some());
        return None;
    }
    rv.set_bool(false);
});

webidl_cb!(pub(super) fn cb_col_proxy_gopd(scope, global, args, mut rv) -> Option<()> {
    let cctx = as_arr(args.data())?;
    let ms = idx_arr(scope, cctx, 0)?;
    let w = idx_arr(scope, cctx, 1)?;
    let real_col = idx_obj(scope, cctx, 2)?;
    let proto = cctx.get_index(scope, 3)?;
    let is_html_col = idx_bool(scope, cctx, 4);
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    if has_own(scope, t, p) {
        if let Some(d) = get_own_desc_val(scope, ms, t, p) {
            rv.set(d.into());
        }
        return None;
    }
    if p.is_string() {
        let ps = p.to_rust_string_lossy(scope);
        if let Some(idx) = parse_array_index(&ps) {
            let len = col_length(scope, ms, proto, real_col);
            if idx < len {
                if let Some(v) = real_col.get_index(scope, idx) {
                    let wv = maybe_wrap_dom_value(scope, global, ms, w, v);
                    let desc = v8::Object::new(scope);
                    set_prop(scope, desc, "value", wv);
                    set_prop_bool(scope, desc, "writable", false);
                    set_prop_bool(scope, desc, "enumerable", true);
                    set_prop_bool(scope, desc, "configurable", true);
                    rv.set(desc.into());
                    return None;
                }
            }
            rv.set_undefined();
            return None;
        }
        if is_html_col && find_proto_desc(scope, ms, proto, p).is_none() {
            if let Some(v) = col_named_item(scope, ms, proto, real_col, p) {
                let wv = maybe_wrap_dom_value(scope, global, ms, w, v);
                let desc = v8::Object::new(scope);
                set_prop(scope, desc, "value", wv);
                set_prop_bool(scope, desc, "writable", false);
                set_prop_bool(scope, desc, "enumerable", false);
                set_prop_bool(scope, desc, "configurable", true);
                rv.set(desc.into());
                return None;
            }
        }
    }
    rv.set_undefined();
});

webidl_cb!(pub(super) fn cb_col_proxy_ownkeys(scope, args, mut rv) -> Option<()> {
    let cctx = as_arr(args.data())?;
    let ms = idx_arr(scope, cctx, 0)?;
    let real_col = idx_obj(scope, cctx, 2)?;
    let proto = cctx.get_index(scope, 3)?;
    let is_html_col = idx_bool(scope, cctx, 4);
    let t = as_obj(args.get(0))?;
    let out = v8::Array::new(scope, 0);
    let mut dst = 0u32;
    let len = col_length(scope, ms, proto, real_col);
    for i in 0..len {
        let s = v8_str(scope, &i.to_string());
        out.set_index(scope, dst, s.into());
        dst += 1;
    }
    if is_html_col {
        if let Some(names) = real_col.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
            let nlen = names.length();
            for i in 0..nlen {
                let Some(k) = names.get_index(scope, i) else {
                    continue;
                };
                if !k.is_string() {
                    continue;
                }
                let ks = k.to_rust_string_lossy(scope);
                if parse_array_index(&ks).is_some() {
                    continue;
                }
                // Only expose genuine named elements, never main-world author expandos.
                if col_named_item(scope, ms, proto, real_col, k).is_some() {
                    out.set_index(scope, dst, k);
                    dst += 1;
                }
            }
        }
    }
    if let Some(tkeys) = t.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
        for i in 0..tkeys.length() {
            if let Some(k) = tkeys.get_index(scope, i) {
                out.set_index(scope, dst, k);
                dst += 1;
            }
        }
    }
    rv.set(out.into());
});

webidl_cb!(pub(super) fn cb_col_proxy_delete(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    let _ = t.delete(scope, p);
    rv.set_bool(true);
});

fn wrap_collection_common<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    real_col: Local<'s, v8::Object>,
    is_html_col: bool,
) -> Local<'s, v8::Value> {
    if let Some(cached) = cached_wrapper(scope, ms, w, real_col) {
        return cached;
    }
    let raw = super::super::dispatch::unwrap_platform_proxy(scope, real_col).unwrap_or(real_col);
    let proto = raw
        .get_prototype(scope)
        .unwrap_or_else(|| v8::null(scope).into());
    let target = obj_with_proto(scope, proto);
    let ihc = v8::Boolean::new(scope, is_html_col);
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let cctx = v8::Array::new_with_elements(
        scope,
        &[
            ms.into(),
            w.into(),
            real_col.into(),
            proto,
            ihc.into(),
            undef,
        ],
    );
    let handler = v8::Object::new(scope);
    super::super::dispatch::mark_membrane_proxy_handler(scope, handler, real_col);
    let pair = v8::Array::new_with_elements(scope, &[ms.into(), w.into()]);
    super::super::dispatch::mark_membrane_world(scope, handler, pair.into());
    for (name, cb, len) in [
        ("get", cb_col_proxy_get as RawCb, 3),
        ("set", cb_col_proxy_set as RawCb, 4),
        ("has", cb_col_proxy_has as RawCb, 2),
        ("getOwnPropertyDescriptor", cb_col_proxy_gopd as RawCb, 2),
        ("ownKeys", cb_col_proxy_ownkeys as RawCb, 1),
        ("deleteProperty", cb_col_proxy_delete as RawCb, 2),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, Some(cctx.into())) {
            set_prop(scope, handler, name, f.into());
        }
    }
    let Some(proxy) = v8::Proxy::new(scope, target, handler) else {
        return real_col.into();
    };
    cctx.set_index(scope, 5, proxy.into());
    record_wrapper(scope, ms, w, real_col, proxy.into());
    proxy.into()
}

pub(super) fn wrap_collection_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    real_col: Local<'s, v8::Object>,
    is_html_col: bool,
) -> Local<'s, v8::Value> {
    wrap_collection_common(scope, ms, w, real_col, is_html_col)
}

pub(super) fn wrap_html_all_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    real_all: Local<'s, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(cached) = cached_wrapper(scope, ms, w, real_all) {
        return cached;
    }
    let raw = super::super::dispatch::unwrap_platform_proxy(scope, real_all).unwrap_or(real_all);
    let proto = raw
        .get_prototype(scope)
        .unwrap_or_else(|| v8::null(scope).into());
    let Some(owner_doc) = idx_obj(scope, w, W_REAL_DOC) else {
        return real_all.into();
    };
    let pair = v8::Array::new_with_elements(scope, &[ms.into(), w.into()]);
    let Some(iso_all) = crate::webidl::finalize::html_all::make_html_all_membrane_instance(
        scope, proto, owner_doc, real_all, pair,
    ) else {
        return real_all.into();
    };
    record_wrapper(scope, ms, w, real_all, iso_all.into());
    iso_all.into()
}

// ============================================================================
// DOM Event Proxy & unified listener wrapper (`Element`, `Document`, `Window`)
// ============================================================================

webidl_cb!(pub(super) fn cb_ev_proxy_method(scope, global, args, mut rv) -> Option<()> {
    let mctx = as_arr(args.data())?;
    let ms = idx_arr(scope, mctx, 0)?;
    let w = idx_arr(scope, mctx, 1)?;
    let real_ev = idx_obj(scope, mctx, 2)?;
    let method_fn = idx_fn(scope, mctx, 3)?;
    let argc = args.length();
    let mut call_args = Vec::with_capacity(argc.max(0) as usize);
    for i in 0..argc {
        call_args.push(unwrap_val(scope, ms, args.get(i)));
    }
    if let Some(r) = method_fn.call(scope, real_ev.into(), &call_args) {
        rv.set(maybe_wrap_dom_value(scope, global, ms, w, r));
    }
});

webidl_cb!(pub(super) fn cb_ev_proxy_get(scope, global, args, mut rv) -> Option<()> {
    let ectx = as_arr(args.data())?;
    let ms = idx_arr(scope, ectx, 0)?;
    let w = idx_arr(scope, ectx, 1)?;
    let real_ev = idx_obj(scope, ectx, 2)?;
    let proto = ectx.get_index(scope, 3)?;
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    if has_own(scope, t, p) {
        rv_opt(&mut rv, t.get(scope, p));
        return None;
    }
    if p.is_string() && p.to_rust_string_lossy(scope) == "isTrusted" {
        if let Some(d) = get_own_desc_val(scope, ms, real_ev, p) {
            if let Some(g) = prop_fn(scope, d, "get") {
                rv_opt(&mut rv, g.call(scope, real_ev.into(), &[]));
                return None;
            }
            if let Some(v) = get_prop(scope, d, "value") {
                rv.set(v);
                return None;
            }
        }
    }
    let Some(d) = find_proto_desc(scope, ms, proto, p) else {
        rv.set_undefined();
        return None;
    };
    if let Some(getter) = prop_fn(scope, d, "get") {
        if let Some(v) = getter.call(scope, real_ev.into(), &[]) {
            rv.set(maybe_wrap_dom_value(scope, global, ms, w, v));
        }
        return None;
    }
    let Some(dval) = get_prop(scope, d, "value") else {
        rv.set_undefined();
        return None;
    };
    if is_typeof_function(scope, dval) {
        if let Some(mfn) = as_fn(dval) {
            let mctx = v8::Array::new_with_elements(
                scope,
                &[ms.into(), w.into(), real_ev.into(), mfn.into()],
            );
            rv_opt(
                &mut rv,
                make_native_fn(scope, cb_ev_proxy_method, "", 0, Some(mctx.into())),
            );
            return None;
        }
    }
    rv.set(dval);
});

webidl_cb!(pub(super) fn cb_ev_proxy_set(scope, args, mut rv) -> Option<()> {
    let ectx = as_arr(args.data())?;
    let ms = idx_arr(scope, ectx, 0)?;
    let real_ev = idx_obj(scope, ectx, 2)?;
    let proto = ectx.get_index(scope, 3)?;
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    let v = args.get(2);
    if let Some(d) = find_proto_desc(scope, ms, proto, p) {
        if let Some(setter) = prop_fn(scope, d, "set") {
            let uv = unwrap_val(scope, ms, v);
            let _ = setter.call(scope, real_ev.into(), &[uv]);
            rv.set_bool(true);
            return None;
        }
    }
    let _ = t.set(scope, p, v);
    rv.set_bool(true);
});

pub(super) fn wrap_dom_event_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    ev_val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let real_ev = match prep_wrap(scope, ms, w, ev_val) {
        Ok(o) => o,
        Err(v) => return v,
    };
    let raw = super::super::dispatch::unwrap_platform_proxy(scope, real_ev).unwrap_or(real_ev);
    let proto = raw
        .get_prototype(scope)
        .unwrap_or_else(|| v8::null(scope).into());
    let target = obj_with_proto(scope, proto);
    let ectx = v8::Array::new_with_elements(scope, &[ms.into(), w.into(), real_ev.into(), proto]);
    let handler = v8::Object::new(scope);
    super::super::dispatch::mark_membrane_proxy_handler(scope, handler, real_ev);
    if let Some(f) = make_native_fn(scope, cb_ev_proxy_get, "get", 3, Some(ectx.into())) {
        set_prop(scope, handler, "get", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_ev_proxy_set, "set", 4, Some(ectx.into())) {
        set_prop(scope, handler, "set", f.into());
    }
    let Some(proxy) = v8::Proxy::new(scope, target, handler) else {
        return ev_val;
    };
    record_wrapper(scope, ms, w, real_ev, proxy.into());
    proxy.into()
}

webidl_cb!(pub(super) fn cb_dom_listener_wrap(scope, args, mut rv) -> Option<()> {
    let lctx = as_arr(args.data())?;
    let ms = idx_arr(scope, lctx, 0)?;
    let w = idx_arr(scope, lctx, 1)?;
    let listener = lctx.get_index(scope, 2)?;
    let recv_proxy = lctx.get_index(scope, 3)?;
    let ev_wrapped = wrap_dom_event_proxy(scope, ms, w, args.get(0));
    let this_val = if recv_proxy.is_null_or_undefined() {
        w.get_index(scope, W_ISO_WIN)
            .filter(|v| !v.is_null_or_undefined())
            .or_else(|| w.get_index(scope, W_HOST_WIN))
            .unwrap_or_else(|| v8::undefined(scope).into())
    } else {
        recv_proxy
    };
    if let Some(lfn) = as_fn(listener) {
        rv_opt(&mut rv, lfn.call(scope, this_val, &[ev_wrapped]));
    } else if let Some(lobj) = as_obj(listener) {
        if let Some(hf) = get_prop(scope, lobj, "handleEvent").and_then(as_fn) {
            rv_opt(&mut rv, hf.call(scope, lobj.into(), &[ev_wrapped]));
        }
    }
});

pub(super) fn wrap_dom_listener<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    fn_wraps: Local<'_, v8::Object>,
    recv_proxy: Local<'s, v8::Value>,
    listener: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if listener.is_null_or_undefined() || (!listener.is_function() && !listener.is_object()) {
        return listener;
    }
    if let Some(existing) = wm_get(scope, ms, fn_wraps, listener).filter(|v| !v.is_undefined()) {
        return existing;
    }
    let lctx = v8::Array::new_with_elements(scope, &[ms.into(), w.into(), listener, recv_proxy]);
    let Some(wf) = make_native_fn(scope, cb_dom_listener_wrap, "", 1, Some(lctx.into())) else {
        return listener;
    };
    def_orig_listener(scope, wf, listener);
    wm_set(scope, ms, fn_wraps, listener, wf.into());
    wf.into()
}

pub(super) fn lookup_dom_listener<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'_, v8::Array>,
    fn_wraps: Local<'_, v8::Object>,
    listener: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if listener.is_null_or_undefined() || (!listener.is_function() && !listener.is_object()) {
        return listener;
    }
    wm_get(scope, ms, fn_wraps, listener)
        .filter(|v| !v.is_undefined())
        .unwrap_or(listener)
}

// ============================================================================
// TreeWalker / NodeIterator NodeFilter argument wrapper
// ============================================================================

webidl_cb!(pub(super) fn cb_tw_filter_wrap(scope, global, args, mut rv) -> Option<()> {
    let fctx = as_arr(args.data())?;
    let ms = idx_arr(scope, fctx, 0)?;
    let w = idx_arr(scope, fctx, 1)?;
    let orig = fctx.get_index(scope, 2)?;
    let wn = maybe_wrap_dom_value(scope, global, ms, w, args.get(0));
    if let Some(f) = as_fn(orig) {
        let undef = v8::undefined(scope);
        rv_opt(&mut rv, f.call(scope, undef.into(), &[wn]));
    } else if let Some(o) = as_obj(orig) {
        if let Some(af) = get_prop(scope, o, "acceptNode").and_then(as_fn) {
            rv_opt(&mut rv, af.call(scope, o.into(), &[wn]));
        }
    }
});

pub(super) fn wrap_node_filter_arg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    filter: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if filter.is_null_or_undefined() || (!filter.is_function() && !filter.is_object()) {
        return filter;
    }
    let fctx = v8::Array::new_with_elements(scope, &[ms.into(), w.into(), filter]);
    if let Some(wf) = make_native_fn(scope, cb_tw_filter_wrap, "acceptNode", 1, Some(fctx.into())) {
        return wf.into();
    }
    filter
}

// ============================================================================
// MutationObserver & MutationRecord membrane wrappers
// ============================================================================

webidl_cb!(pub(super) fn cb_mr_proxy_get(scope, global, args, mut rv) -> Option<()> {
    let rctx = as_arr(args.data())?;
    let ms = idx_arr(scope, rctx, 0)?;
    let w = idx_arr(scope, rctx, 1)?;
    let real_mr = idx_obj(scope, rctx, 2)?;
    let proto = rctx.get_index(scope, 3)?;
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    if has_own(scope, t, p) {
        rv_opt(&mut rv, t.get(scope, p));
        return None;
    }
    if let Some(d) = find_proto_desc(scope, ms, proto, p) {
        if let Some(g) = prop_fn(scope, d, "get") {
            if let Some(v) = g.call(scope, real_mr.into(), &[]) {
                rv.set(maybe_wrap_dom_value(scope, global, ms, w, v));
            }
            return None;
        }
        if let Some(v) = get_prop(scope, d, "value") {
            rv.set(v);
            return None;
        }
    }
    if let Some(v) = real_mr.get(scope, p) {
        rv.set(maybe_wrap_dom_value(scope, global, ms, w, v));
    }
});

fn wrap_mutation_record<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    rec_val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let real_mr = match prep_wrap(scope, ms, w, rec_val) {
        Ok(o) => o,
        Err(v) => return v,
    };
    let proto = real_mr
        .get_prototype(scope)
        .unwrap_or_else(|| v8::null(scope).into());
    let target = obj_with_proto(scope, proto);
    let rctx = v8::Array::new_with_elements(scope, &[ms.into(), w.into(), real_mr.into(), proto]);
    let handler = v8::Object::new(scope);
    super::super::dispatch::mark_membrane_proxy_handler(scope, handler, real_mr);
    if let Some(f) = make_native_fn(scope, cb_mr_proxy_get, "get", 3, Some(rctx.into())) {
        set_prop(scope, handler, "get", f.into());
    }
    let Some(proxy) = v8::Proxy::new(scope, target, handler) else {
        return rec_val;
    };
    record_wrapper(scope, ms, w, real_mr, proxy.into());
    proxy.into()
}

fn wrap_mutation_records<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    recs_val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Some(arr) = as_arr(recs_val) else {
        return recs_val;
    };
    let len = arr.length();
    let out = v8::Array::new(scope, len as i32);
    for i in 0..len {
        if let Some(rec) = arr.get_index(scope, i) {
            let wrec = wrap_mutation_record(scope, ms, w, rec);
            out.set_index(scope, i, wrec);
        }
    }
    out.into()
}

webidl_cb!(pub(super) fn cb_iso_mo_tramp(scope, args) -> Option<()> {
    let tctx = as_arr(args.data())?;
    let ms = idx_arr(scope, tctx, 0)?;
    let w = idx_arr(scope, tctx, 1)?;
    let user_cb = idx_fn(scope, tctx, 2)?;
    let mo_wrap = tctx.get_index(scope, 3)?;
    let wrapped_recs = wrap_mutation_records(scope, ms, w, args.get(0));
    let _ = user_cb.call(scope, mo_wrap, &[wrapped_recs, mo_wrap]);
});

webidl_cb!(pub(super) fn cb_iso_mo_op(scope, args, mut rv) -> Option<()> {
    let octx = as_arr(args.data())?;
    let ms = idx_arr(scope, octx, 0)?;
    let w = idx_arr(scope, octx, 1)?;
    let real_mo = idx_obj(scope, octx, 2)?;
    let op = idx_i32(scope, octx, 3).unwrap_or(-1);
    match op {
        0 => {
            let target = unwrap_val(scope, ms, args.get(0));
            let opts = args.get(1);
            if args.length() >= 2 {
                rv_opt(&mut rv, call_method(scope, real_mo, "observe", &[target, opts]));
            } else {
                rv_opt(&mut rv, call_method(scope, real_mo, "observe", &[target]));
            }
        }
        1 => {
            rv_opt(&mut rv, call_method(scope, real_mo, "disconnect", &[]));
        }
        2 => {
            if let Some(recs) = call_method(scope, real_mo, "takeRecords", &[]) {
                rv.set(wrap_mutation_records(scope, ms, w, recs));
            }
        }
        _ => {}
    }
});

webidl_cb!(pub(super) fn cb_iso_mo_ctor(scope, global, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'MutationObserver': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let (ms, w) = unpack_ms_w(scope, args.data())?;
    let Some(user_cb) = as_fn(args.get(0)) else {
        throw_type_error(
            scope,
            "Failed to construct 'MutationObserver': parameter 1 is not of type 'Function'.",
        );
        return None;
    };
    let mo_ctor = idx_fn(scope, ms, MS_ORIG_MO_CTOR)
        .or_else(|| prop_fn(scope, global, "MutationObserver"))?;
    let wrapper = obj_with_global_proto(scope, global, "MutationObserver");
    let tctx =
        v8::Array::new_with_elements(scope, &[ms.into(), w.into(), user_cb.into(), wrapper.into()]);
    let tramp = make_native_fn(scope, cb_iso_mo_tramp, "", 2, Some(tctx.into()))?;
    let real_mo = mo_ctor.new_instance(scope, &[tramp.into()])?;
    let base = [ms.into(), w.into(), real_mo.into()];
    def_op_methods(
        scope,
        wrapper,
        cb_iso_mo_op,
        &base,
        &[
            ("observe", "observe", 1, 0),
            ("disconnect", "disconnect", 0, 1),
            ("takeRecords", "takeRecords", 0, 2),
        ],
    );
    record_wrapper(scope, ms, w, real_mo, wrapper.into());
    rv.set(wrapper.into());
});

// ============================================================================
// Window EventTarget + DOM Constructors (`Comment`, `Text`, `DocumentFragment`, `Range`)
// ============================================================================

webidl_cb!(pub(super) fn cb_iso_win_et(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let ms = idx_arr(scope, ctx, 0)?;
    let w = idx_arr(scope, ctx, 1)?;
    let op = idx_i32(scope, ctx, 2).unwrap_or(-1);
    let host_win = idx_obj(scope, w, W_HOST_WIN)?;
    let fn_wraps = idx_obj(scope, w, W_WIN_LISTENER_WRAPS)?;
    let argc = args.length();
    let mut call_args = Vec::with_capacity(argc.max(0) as usize);
    for i in 0..argc {
        call_args.push(unwrap_val(scope, ms, args.get(i)));
    }
    let null_recv: Local<v8::Value> = v8::null(scope).into();
    match op {
        0 => {
            if let Some(l) = call_args.get(1).copied() {
                call_args[1] = wrap_dom_listener(scope, ms, w, fn_wraps, null_recv, l);
            }
            call_slot_rv(scope, ms, MS_ORIG_ET_ADD, host_win, &call_args, &mut rv);
        }
        1 => {
            if let Some(l) = call_args.get(1).copied() {
                call_args[1] = lookup_dom_listener(scope, ms, fn_wraps, l);
            }
            call_slot_rv(scope, ms, MS_ORIG_ET_REM, host_win, &call_args, &mut rv);
        }
        2 => {
            call_slot_rv(scope, ms, MS_ORIG_ET_DISP, host_win, &call_args, &mut rv);
        }
        _ => {}
    }
});

webidl_cb!(pub(super) fn cb_iso_dom_ctor(scope, global, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let ms = idx_arr(scope, ctx, 0)?;
    let w = idx_arr(scope, ctx, 1)?;
    let orig_ctor = idx_fn(scope, ctx, 2)?;
    let argc = args.length();
    let mut call_args = Vec::with_capacity(argc.max(0) as usize);
    for i in 0..argc {
        call_args.push(unwrap_val(scope, ms, args.get(i)));
    }
    let inst = if args.is_construct_call() {
        orig_ctor.new_instance(scope, &call_args).map(Into::into)?
    } else {
        let undef = v8::undefined(scope);
        orig_ctor.call(scope, undef.into(), &call_args)?
    };
    rv.set(maybe_wrap_dom_value(scope, global, ms, w, inst));
});

/// Install isolated-world `Window` EventTarget wrappers (`addEventListener` /
/// `removeEventListener` / `dispatchEvent`), `MutationObserver`, and DOM node
/// constructors (`Comment` / `Text` / `DocumentFragment` / `Range`) onto
/// `proto_proxy` so all callbacks and constructed objects receive consistent
/// world-wrapped nodes.
pub(super) fn install_world_win_methods_and_ctors<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    proto_proxy: Local<'_, v8::Object>,
) {
    let base = [ms.into(), w.into()];
    for (name, len, op) in [
        ("addEventListener", 2, 0),
        ("removeEventListener", 2, 1),
        ("dispatchEvent", 1, 2),
    ] {
        let d = mk_op_arr(scope, &base, op);
        if let Some(f) = make_native_fn(scope, cb_iso_win_et, name, len, Some(d)) {
            set_prop(scope, proto_proxy, name, f.into());
        }
    }
    let mo_ctx = v8::Array::new_with_elements(scope, &[ms.into(), w.into()]);
    if let Some(mo_fn) = v8::Function::builder_raw(cb_iso_mo_ctor)
        .length(1)
        .data(mo_ctx.into())
        .build(scope)
    {
        let ns = v8_str(scope, "MutationObserver");
        mo_fn.set_name(ns);
        if let Some(mp) = get_proto(scope, global, "MutationObserver") {
            let pk = v8_str(scope, "prototype");
            let _ = mo_fn.define_own_property(
                scope,
                pk.into(),
                mp.into(),
                PropertyAttribute::READ_ONLY
                    | PropertyAttribute::DONT_ENUM
                    | PropertyAttribute::DONT_DELETE,
            );
        }
        set_prop(scope, proto_proxy, "MutationObserver", mo_fn.into());
    }
    let host_win = idx_obj(scope, w, W_HOST_WIN).unwrap_or(global);
    for cname in ["Comment", "Text", "DocumentFragment", "Range"] {
        let orig_ctor = prop_fn(scope, host_win, cname).or_else(|| prop_fn(scope, global, cname));
        let Some(orig_ctor) = orig_ctor else {
            continue;
        };
        let cctx = v8::Array::new_with_elements(scope, &[ms.into(), w.into(), orig_ctor.into()]);
        if let Some(cf) = v8::Function::builder_raw(cb_iso_dom_ctor)
            .length(0)
            .data(cctx.into())
            .build(scope)
        {
            let ns = v8_str(scope, cname);
            cf.set_name(ns);
            if let Some(cp) = get_prop(scope, orig_ctor.into(), "prototype") {
                let pk = v8_str(scope, "prototype");
                let _ = cf.define_own_property(
                    scope,
                    pk.into(),
                    cp,
                    PropertyAttribute::READ_ONLY
                        | PropertyAttribute::DONT_ENUM
                        | PropertyAttribute::DONT_DELETE,
                );
            }
            set_prop(scope, proto_proxy, cname, cf.into());
        }
    }
}
