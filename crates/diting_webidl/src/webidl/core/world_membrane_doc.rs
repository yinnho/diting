//! History and Document per-world membrane Proxy wrappers.
//! Split out of `world_membrane_dom.rs` to keep all membrane modules concise.

use super::dom::{
    is_typeof_function, lookup_dom_listener, maybe_wrap_dom_value, wrap_dom_listener,
    wrap_node_filter_arg,
};
use super::*;
use crate::webidl::core::v8_helpers::rv_opt;

webidl_cb!(pub(super) fn cb_hist_method_call(scope, args, mut rv) -> Option<()> {
    let mctx = as_arr(args.data())?;
    let real_hist = idx_obj(scope, mctx, 0)?;
    let w = idx_arr(scope, mctx, 1)?;
    let method_fn = idx_fn(scope, mctx, 2)?;
    let call_args = collect_args(&args);
    if let Some(r) = method_fn.call(scope, real_hist.into(), &call_args) {
        let fl = v8::Boolean::new(scope, false);
        w.set_index(scope, W_HAS_CACHED_HIST, fl.into());
        rv.set(r);
    }
});

webidl_cb!(pub(super) fn cb_hist_proxy_get(scope, global, args, mut rv) -> Option<()> {
    let hctx = as_arr(args.data())?;
    let ms = idx_arr(scope, hctx, 0)?;
    let w = idx_arr(scope, hctx, 1)?;
    let real_hist = idx_obj(scope, hctx, 2)?;
    let proto = hctx.get_index(scope, 3)?;
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    if has_own(scope, t, p) {
        rv_opt(&mut rv, t.get(scope, p));
        return None;
    }
    let Some(d) = find_proto_desc(scope, ms, proto, p) else {
        rv.set_undefined();
        return None;
    };
    if p.is_string() && p.to_rust_string_lossy(scope) == "state" {
        let raw = if let Some(g) = prop_fn(scope, d, "get") {
            g.call(scope, real_hist.into(), &[])?
        } else {
            get_prop(scope, real_hist, "state")?
        };
        let same = idx_bool(scope, w, W_HAS_CACHED_HIST)
            && w.get_index(scope, W_CACHED_HIST_ENTRY)
                .is_some_and(|ce| ce.strict_equals(raw));
        if !same {
            let cloned = if raw.is_null_or_undefined() {
                raw
            } else {
                let sc = if let Some(sc_fn) = idx_fn(scope, ms, MS_STRUCTURED_CLONE) {
                    let undef = v8::undefined(scope);
                    sc_fn.call(scope, undef.into(), &[raw])
                } else {
                    call_global(scope, global, "structuredClone", &[raw])
                };
                sc?
            };
            let tr = v8::Boolean::new(scope, true);
            w.set_index(scope, W_CACHED_HIST_ENTRY, raw);
            w.set_index(scope, W_HAS_CACHED_HIST, tr.into());
            w.set_index(scope, W_CACHED_HIST_STATE, cloned);
        }
        rv_opt(&mut rv, w.get_index(scope, W_CACHED_HIST_STATE));
        return None;
    }
    if let Some(getter) = prop_fn(scope, d, "get") {
        rv_opt(&mut rv, getter.call(scope, real_hist.into(), &[]));
        return None;
    }
    let Some(v) = get_prop(scope, d, "value") else {
        rv.set_undefined();
        return None;
    };
    if is_typeof_function(scope, v) {
        if let Some(method_fn) = as_fn(v) {
            let mctx = v8::Array::new_with_elements(
                scope,
                &[real_hist.into(), w.into(), method_fn.into()],
            );
            rv_opt(
                &mut rv,
                make_native_fn(scope, cb_hist_method_call, "", 0, Some(mctx.into())),
            );
            return None;
        }
    }
    rv.set(v);
});

webidl_cb!(pub(super) fn cb_hist_proxy_set(scope, args, mut rv) -> Option<()> {
    let hctx = as_arr(args.data())?;
    let ms = idx_arr(scope, hctx, 0)?;
    let real_hist = idx_obj(scope, hctx, 2)?;
    let proto = hctx.get_index(scope, 3)?;
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    let v = args.get(2);
    if p.is_string() && p.to_rust_string_lossy(scope) == "scrollRestoration" {
        if let Some(d) = find_proto_desc(scope, ms, proto, p) {
            if let Some(setter) = prop_fn(scope, d, "set") {
                let _ = setter.call(scope, real_hist.into(), &[v]);
                rv.set_bool(true);
                return None;
            }
        }
        let _ = real_hist.set(scope, p, v);
        rv.set_bool(true);
        return None;
    }
    let _ = t.set(scope, p, v);
    rv.set_bool(true);
});

pub(super) fn create_world_history<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(existing) = w.get_index(scope, W_HIST).filter(|v| !v.is_null()) {
        return Some(existing);
    }
    let real_hist = idx_obj(scope, w, W_REAL_HIST).or_else(|| idx_obj(scope, ms, MS_REAL_HIST))?;
    let raw = super::super::dispatch::unwrap_platform_proxy(scope, real_hist).unwrap_or(real_hist);
    let proto = raw
        .get_prototype(scope)
        .or_else(|| get_proto(scope, global, "History").map(Into::into))
        .unwrap_or_else(|| v8::null(scope).into());
    let target = obj_with_proto(scope, proto);
    let hctx = v8::Array::new_with_elements(scope, &[ms.into(), w.into(), real_hist.into(), proto]);
    let handler = v8::Object::new(scope);
    super::super::dispatch::mark_membrane_proxy_handler(scope, handler, real_hist);
    if let Some(f) = make_native_fn(scope, cb_hist_proxy_get, "get", 3, Some(hctx.into())) {
        set_prop(scope, handler, "get", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_hist_proxy_set, "set", 4, Some(hctx.into())) {
        set_prop(scope, handler, "set", f.into());
    }
    let proxy = v8::Proxy::new(scope, target, handler)?;
    record_wrapper(scope, ms, w, real_hist, proxy.into());
    w.set_index(scope, W_HIST, proxy.into());
    Some(proxy.into())
}

webidl_cb!(pub(super) fn cb_doc_method_call(scope, global, args, mut rv) -> Option<()> {
    let mctx = as_arr(args.data())?;
    let ms = idx_arr(scope, mctx, 0)?;
    let w = idx_arr(scope, mctx, 1)?;
    let real_doc = idx_obj(scope, mctx, 2)?;
    let method_fn = idx_fn(scope, mctx, 3)?;
    let p = mctx.get_index(scope, 4)?;
    let doc_proxy = w
        .get_index(scope, W_DOC)
        .filter(|v| !v.is_null_or_undefined())
        .unwrap_or_else(|| real_doc.into());
    let argc = args.length();
    let mut call_args = Vec::with_capacity(argc.max(0) as usize);
    for i in 0..argc {
        call_args.push(unwrap_val(scope, ms, args.get(i)));
    }
    if p.is_string() {
        let ps = p.to_rust_string_lossy(scope);
        if ps == "addEventListener" {
            if let (Some(fn_wraps), Some(l)) = (
                idx_obj(scope, w, W_DOC_LISTENER_WRAPS),
                call_args.get(1).copied(),
            ) {
                call_args[1] = wrap_dom_listener(scope, ms, w, fn_wraps, doc_proxy, l);
            }
        } else if ps == "removeEventListener" {
            if let (Some(fn_wraps), Some(l)) = (
                idx_obj(scope, w, W_DOC_LISTENER_WRAPS),
                call_args.get(1).copied(),
            ) {
                call_args[1] = lookup_dom_listener(scope, ms, fn_wraps, l);
            }
        } else if (ps == "createTreeWalker" || ps == "createNodeIterator") && call_args.len() >= 3
        {
            call_args[2] = wrap_node_filter_arg(scope, ms, w, call_args[2]);
        }
    }
    let call_this = args.this();
    let recv: Local<v8::Value> = if call_this.strict_equals(doc_proxy) {
        real_doc.into()
    } else {
        unwrap_val(scope, ms, call_this.into())
    };
    if let Some(r) = method_fn.call(scope, recv, &call_args) {
        rv.set(maybe_wrap_dom_value(scope, global, ms, w, r));
    }
});

webidl_cb!(pub(super) fn cb_doc_proxy_get(scope, global, args, mut rv) -> Option<()> {
    let dctx = as_arr(args.data())?;
    let ms = idx_arr(scope, dctx, 0)?;
    let w = idx_arr(scope, dctx, 1)?;
    let real_doc = idx_obj(scope, dctx, 2)?;
    let proto = dctx.get_index(scope, 3)?;
    let mcache = idx_obj(scope, dctx, 4)?;
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    if has_own(scope, t, p) {
        rv_opt(&mut rv, t.get(scope, p));
        return None;
    }
    if p.is_string()
        && p.to_rust_string_lossy(scope) == "location"
        && idx_obj(scope, ms, MS_REAL_DOC).is_some_and(|rd| rd.strict_equals(real_doc.into()))
    {
        if let Some(lg) = idx_fn(scope, ms, MS_ORIG_DOC_LOC_GET) {
            rv_opt(&mut rv, lg.call(scope, real_doc.into(), &[]));
            return None;
        }
    }
    if p.is_string() && p.to_rust_string_lossy(scope) == "location" {
        if let Some(d) = find_proto_desc(scope, ms, proto, p)
            .or_else(|| get_own_desc_val(scope, ms, real_doc, p))
        {
            if let Some(g) = prop_fn(scope, d, "get") {
                rv_opt(&mut rv, g.call(scope, real_doc.into(), &[]));
                return None;
            }
        }
    }
    let Some(d) = find_proto_desc(scope, ms, proto, p) else {
        rv.set_undefined();
        return None;
    };
    if let Some(getter) = prop_fn(scope, d, "get") {
        if let Some(v) = getter.call(scope, real_doc.into(), &[]) {
            rv.set(maybe_wrap_dom_value(scope, global, ms, w, v));
        }
        return None;
    }
    let Some(v) = get_prop(scope, d, "value") else {
        rv.set_undefined();
        return None;
    };
    if is_typeof_function(scope, v) {
        if has_own(scope, mcache, p) {
            rv_opt(&mut rv, mcache.get(scope, p));
            return None;
        }
        if let Some(method_fn) = as_fn(v) {
            let mctx = v8::Array::new_with_elements(
                scope,
                &[ms.into(), w.into(), real_doc.into(), method_fn.into(), p],
            );
            let fname = if p.is_string() {
                p.to_rust_string_lossy(scope)
            } else {
                String::new()
            };
            if let Some(f) = make_native_fn(scope, cb_doc_method_call, &fname, 0, Some(mctx.into()))
            {
                let _ = mcache.set(scope, p, f.into());
                rv.set(f.into());
            }
            return None;
        }
    }
    rv.set(maybe_wrap_dom_value(scope, global, ms, w, v));
});

webidl_cb!(pub(super) fn cb_doc_proxy_set(scope, args, mut rv) -> Option<()> {
    let dctx = as_arr(args.data())?;
    let ms = idx_arr(scope, dctx, 0)?;
    let real_doc = idx_obj(scope, dctx, 2)?;
    let proto = dctx.get_index(scope, 3)?;
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    let v = args.get(2);
    if p.is_string()
        && p.to_rust_string_lossy(scope) == "location"
        && idx_obj(scope, ms, MS_REAL_DOC).is_some_and(|rd| rd.strict_equals(real_doc.into()))
    {
        if let Some(ls) = idx_fn(scope, ms, MS_ORIG_DOC_LOC_SET) {
            let _ = ls.call(scope, real_doc.into(), &[v]);
            rv.set_bool(true);
            return None;
        }
    }
    if let Some(d) = find_proto_desc(scope, ms, proto, p) {
        if let Some(setter) = prop_fn(scope, d, "set") {
            let uv = unwrap_val(scope, ms, v);
            let _ = setter.call(scope, real_doc.into(), &[uv]);
            rv.set_bool(true);
            return None;
        }
    }
    // Isolated-world expandos live exclusively on `t` — never pollute `real_doc`.
    let _ = t.set(scope, p, v);
    rv.set_bool(true);
});

webidl_cb!(pub(super) fn cb_doc_proxy_has(scope, args, mut rv) -> Option<()> {
    let dctx = as_arr(args.data())?;
    let ms = idx_arr(scope, dctx, 0)?;
    let proto = dctx.get_index(scope, 3)?;
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    if has_own(scope, t, p) {
        rv.set_bool(true);
        return None;
    }
    if p.is_string() && p.to_rust_string_lossy(scope) == "location" {
        rv.set_bool(true);
        return None;
    }
    rv.set_bool(find_proto_desc(scope, ms, proto, p).is_some());
});

webidl_cb!(pub(super) fn cb_doc_proxy_gopd(scope, args, mut rv) -> Option<()> {
    let dctx = as_arr(args.data())?;
    let ms = idx_arr(scope, dctx, 0)?;
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    if has_own(scope, t, p) {
        if let Some(d) = get_own_desc_val(scope, ms, t, p) {
            rv.set(d.into());
        }
        return None;
    }
    rv.set_undefined();
});

webidl_cb!(pub(super) fn cb_doc_proxy_ownkeys(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
    if let Some(keys) = t.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
        rv.set(keys.into());
        return None;
    }
    rv.set(v8::Array::new(scope, 0).into());
});

webidl_cb!(pub(super) fn cb_doc_proxy_delete(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
    let _ = t.delete(scope, args.get(1));
    rv.set_bool(true);
});

pub(super) fn create_world_document<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(existing) = w.get_index(scope, W_DOC).filter(|v| !v.is_null()) {
        return Some(existing);
    }
    let real_doc = idx_obj(scope, w, W_REAL_DOC).or_else(|| idx_obj(scope, ms, MS_REAL_DOC))?;
    let raw = super::super::dispatch::unwrap_platform_proxy(scope, real_doc).unwrap_or(real_doc);
    let proto = raw
        .get_prototype(scope)
        .unwrap_or_else(|| v8::null(scope).into());
    let target = obj_with_proto(scope, proto);
    let nl = v8::null(scope);
    let mcache = obj_with_proto(scope, nl.into());
    let dctx = v8::Array::new_with_elements(
        scope,
        &[ms.into(), w.into(), real_doc.into(), proto, mcache.into()],
    );
    let handler = v8::Object::new(scope);
    super::super::dispatch::mark_membrane_proxy_handler(scope, handler, real_doc);
    let pair = v8::Array::new_with_elements(scope, &[ms.into(), w.into()]);
    super::super::dispatch::mark_membrane_world(scope, handler, pair.into());
    for (name, cb, len) in [
        ("get", cb_doc_proxy_get as RawCb, 3),
        ("set", cb_doc_proxy_set as RawCb, 4),
        ("has", cb_doc_proxy_has as RawCb, 2),
        ("getOwnPropertyDescriptor", cb_doc_proxy_gopd as RawCb, 2),
        ("ownKeys", cb_doc_proxy_ownkeys as RawCb, 1),
        ("deleteProperty", cb_doc_proxy_delete as RawCb, 2),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, Some(dctx.into())) {
            set_prop(scope, handler, name, f.into());
        }
    }
    let proxy = v8::Proxy::new(scope, target, handler)?;
    record_wrapper(scope, ms, w, real_doc, proxy.into());
    w.set_index(scope, W_DOC, proxy.into());
    Some(proxy.into())
}
