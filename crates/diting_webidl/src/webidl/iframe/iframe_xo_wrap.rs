//! Cross-origin and opaque-sandboxed `<iframe>` realm-boundary wrapping helpers.
//!
//! Ensures that NO top-realm `Function`, `Function.prototype`, `Object.prototype`,
//! `Array.prototype`, `Promise.prototype`, `Error.prototype`, or `DOMException`
//! can ever escape into a cross-origin or `sandbox="allow-scripts"` child realm
//! via proxy traps, mirrored WebIDL prototypes, forwarded methods/accessors,
//! bridge getters, or thrown exceptions.

use v8::{self, Local, PropertyAttribute};

use super::iframe_context::{
    existing_child_context_for_win, is_global_xo_or_sb, is_win_xo_or_sb,
    top_global_for_child_global, win_for_child_global,
};
use super::iframe_nav::active_incumbent_window;
use super::iframe_proto::{is_host_webidl_proto, reproto_host_obj_to_iframe};
use super::iframe_proxy::is_window_proxy;
use super::iframe_xo_isolation::{build_xo_obj_proxy, is_typeof_fn, wrap_fn_for_xo_child};
use crate::webidl::core::convert::new_dom_exception;
use crate::webidl::core::v8_util::{
    as_fn, as_map, as_obj, idx_obj, istr, priv_get, priv_get_obj, priv_set, prop_bool, prop_fn,
    prop_i32, prop_obj,
};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};

const PRIV_XO_PROTO_WRAPPED: &[u8] = b"diting#xoProtoWrapped";
const PRIV_XO_OBJ_PROXY_CACHE: &[u8] = b"diting#xoObjProxyCache";
pub(super) const PRIV_PROTO_CTOR_EAGER: &[u8] = b"diting#protoCtorEager";

/// Read a function's `.name` string safely even when `f` is a callable
/// `v8::Proxy` (calling `v8::Function::get_name` directly on a `Proxy` triggers
/// a V8 `Cast<JSFunction>` `SIGTRAP`).
pub(super) fn safe_fn_name<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    f: Local<'_, v8::Function>,
) -> Local<'s, v8::String> {
    let fl = Local::new(scope, f);
    if fl.is_proxy() {
        get_prop(scope, fl.into(), "name")
            .and_then(|v| Local::<v8::String>::try_from(v).ok())
            .unwrap_or_else(|| v8::String::empty(scope))
    } else {
        fl.get_name(scope)
    }
}

/// Register a lazily-synthesized host WebIDL prototype (such as WebGL extension
/// prototypes from `gl_ext_proto_for`) in both `PRIV_HOST_PROTO_SET` and the
/// fast host-prototype lookup table so cross-origin iframes mirror it cleanly
/// instead of falling back to an un-typed proxy.
pub(crate) fn register_dynamic_host_proto(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
) {
    let top_g = top_global_for_child_global(scope, global).unwrap_or(global);
    let set = super::iframe_proto::ensure_host_proto_set(scope, top_g);
    let _ = set.add(scope, proto.into());
    crate::dom_wrapper::iframe_fast_register_host_proto(scope, top_g, proto);
}

/// Ensure mirror prototype `cp` and every ancestor mirror prototype on its
/// `[[Prototype]]` chain terminate in `child_proxy`'s `Object.prototype` /
/// `Error.prototype` (never `top_g`'s) and have all own methods/accessors
/// wrapped in `cscope`.
pub(super) fn ensure_xo_mirror_chain_isolated(
    cscope: &mut v8::PinScope<'_, '_>,
    top_g: Local<'_, v8::Object>,
    child_proxy: Local<'_, v8::Object>,
    start_cp: Local<'_, v8::Object>,
) {
    let top_obj_p =
        prop_obj(cscope, top_g, "Object").and_then(|c| get_prop(cscope, c, "prototype"));
    let top_err_p = prop_obj(cscope, top_g, "Error").and_then(|c| get_prop(cscope, c, "prototype"));
    let child_obj_p =
        prop_obj(cscope, child_proxy, "Object").and_then(|c| get_prop(cscope, c, "prototype"));
    let child_err_p =
        prop_obj(cscope, child_proxy, "Error").and_then(|c| get_prop(cscope, c, "prototype"));

    let mut cur = Some(Local::new(cscope, start_cp));
    for _ in 0..24 {
        let Some(cp) = cur else {
            break;
        };
        if super::iframe_proto::host_proto_of(cscope, cp.into()).is_none() {
            break;
        }
        wrap_xo_child_proto_in_cscope(cscope, child_proxy, cp);
        let next_p = cp.get_prototype(cscope);
        let Some(pv) = next_p else {
            break;
        };
        if pv.is_null_or_undefined() {
            break;
        }
        if let Some(cop) = child_obj_p
            && top_obj_p.is_some_and(|tp| pv.strict_equals(tp))
        {
            let _ = cp.set_prototype(cscope, cop);
            break;
        }
        if let Some(cep) = child_err_p
            && top_err_p.is_some_and(|te| pv.strict_equals(te))
        {
            let _ = cp.set_prototype(cscope, cep);
            break;
        }
        cur = as_obj(pv);
    }
}

/// Resolve the calling JS realm's `v8::Context` when a cross-origin proxy trap
/// (created in `top_ctx`) is invoked from another realm (e.g. a cross-origin
/// or sandboxed child iframe, synchronous script, microtask, timer, or event).
pub(crate) fn xo_caller_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Context> {
    let entered_diff = {
        let cur = scope.get_current_context();
        let entered = scope.get_entered_or_microtask_context();
        (entered != cur).then(|| v8::Global::new(scope, entered))
    };
    if let Some(eg) = entered_diff {
        return Local::new(scope, &eg);
    }
    if let Some(inc) = active_incumbent_window(scope, global)
        && let Some(cctx) = existing_child_context_for_win(scope, inc)
    {
        return cctx;
    }
    let cur_g = {
        let cur = scope.get_current_context();
        v8::Global::new(scope, cur)
    };
    Local::new(scope, &cur_g)
}

/// True when `obj`'s prototype chain reaches a top-realm ECMAScript intrinsic
/// prototype (`Object.prototype`, `Function.prototype`, `Array.prototype`, or
/// `Error.prototype`) rather than terminating in `null` or child intrinsics.
pub(crate) fn proto_chain_reaches_top_intrinsic(
    cscope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    let cur_g = cscope.get_current_context().global(cscope);
    if cur_g.strict_equals(top_global.into()) {
        return false;
    }
    let top_obj_p =
        prop_obj(cscope, top_global, "Object").and_then(|c| get_prop(cscope, c, "prototype"));
    let top_fn_p =
        prop_obj(cscope, top_global, "Function").and_then(|c| get_prop(cscope, c, "prototype"));
    let top_arr_p =
        prop_obj(cscope, top_global, "Array").and_then(|c| get_prop(cscope, c, "prototype"));
    let top_err_p =
        prop_obj(cscope, top_global, "Error").and_then(|c| get_prop(cscope, c, "prototype"));
    let child_obj_p =
        prop_obj(cscope, cur_g, "Object").and_then(|c| get_prop(cscope, c, "prototype"));
    let child_err_p =
        prop_obj(cscope, cur_g, "Error").and_then(|c| get_prop(cscope, c, "prototype"));

    fn get_proto_unwrapped<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        cur_g: Local<'_, v8::Object>,
        o: Local<'_, v8::Object>,
    ) -> Option<Local<'s, v8::Value>> {
        let u = crate::webidl::core::dispatch::unwrap_platform_proxy(sc, o)
            .unwrap_or_else(|| Local::new(sc, o));
        if u.is_proxy() {
            prop_obj(sc, cur_g, "Object").and_then(|oc| {
                crate::webidl::core::value_families::call_method(
                    sc,
                    oc,
                    "getPrototypeOf",
                    &[u.into()],
                )
            })
        } else {
            u.get_prototype(sc)
        }
    }
    let start_obj = crate::webidl::core::dispatch::unwrap_platform_proxy(cscope, obj)
        .unwrap_or_else(|| Local::new(cscope, obj));
    let mut cur = get_proto_unwrapped(cscope, cur_g, start_obj);
    for _ in 0..20 {
        let Some(pv) = cur else {
            return false;
        };
        if pv.is_null_or_undefined() {
            return false;
        }
        if child_obj_p.is_some_and(|p| pv.strict_equals(p))
            || child_err_p.is_some_and(|p| pv.strict_equals(p))
        {
            return false;
        }
        if top_obj_p.is_some_and(|p| pv.strict_equals(p))
            || top_fn_p.is_some_and(|p| pv.strict_equals(p))
            || top_arr_p.is_some_and(|p| pv.strict_equals(p))
            || top_err_p.is_some_and(|p| pv.strict_equals(p))
        {
            return true;
        }
        cur = as_obj(pv).and_then(|po| get_proto_unwrapped(cscope, cur_g, po));
    }
    false
}

/// True when `obj` is a shared top-window singleton (or a canonical host WebIDL
/// prototype) whose `[[Prototype]]` MUST NEVER be mutated in place.
fn is_shared_top_singleton(
    cscope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    if obj.strict_equals(top_global.into()) || is_host_webidl_proto(cscope, top_global, obj) {
        return true;
    }
    for key in [
        "document",
        "navigator",
        "screen",
        "performance",
        "location",
        "history",
        "crypto",
        "console",
        "chrome",
        "visualViewport",
        "caches",
        "speechSynthesis",
        "cookieStore",
        "scheduler",
        "customElements",
        "navigation",
        "trustedTypes",
        "indexedDB",
        "menubar",
        "toolbar",
        "personalbar",
        "scrollbars",
        "statusbar",
        "locationbar",
        "external",
        "styleMedia",
    ] {
        if let Some(sv) = get_prop(cscope, top_global, key)
            && sv.is_object()
            && sv.strict_equals(obj.into())
        {
            return true;
        }
    }
    false
}

/// Cached `build_xo_obj_proxy` per `cache_holder` so repeated accesses
/// (e.g. `window.visualViewport === window.visualViewport`) preserve identity.
fn cached_xo_obj_proxy<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    cache_holder: Local<'_, v8::Object>,
    backing: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    let backing_l = Local::new(cscope, backing);
    let cache = match priv_get_obj(cscope, cache_holder, PRIV_XO_OBJ_PROXY_CACHE)
        .and_then(|o| Local::<v8::Map>::try_from(o).ok())
    {
        Some(m) => m,
        None => {
            let m = v8::Map::new(cscope);
            priv_set(cscope, cache_holder, PRIV_XO_OBJ_PROXY_CACHE, m.into());
            m
        }
    };
    if let Some(existing) = cache.get(cscope, backing_l.into())
        && existing.is_object()
    {
        return existing;
    }
    if let Some(proxy) = build_xo_obj_proxy(cscope, backing_l, &[]) {
        let pv: Local<v8::Value> = proxy.into();
        let _ = cache.set(cscope, backing_l.into(), pv);
        return pv;
    }
    v8::undefined(cscope).into()
}

/// Re-realm a caught exception value into `cscope` when `cscope` is a
/// cross-origin/sandboxed child context and `ex` is a non-child object (such as
/// a top-realm `DOMException` or `TypeError` thrown by a host native method).
pub(crate) fn re_realm_xo_error_val<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    ex: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let ex = Local::new(cscope, ex);
    if !ex.is_object() {
        return ex;
    }
    let cur_ctx = cscope.get_current_context();
    let cur_g = cur_ctx.global(cscope);
    if !is_global_xo_or_sb(cscope, cur_g) {
        return ex;
    }
    let Some(top_g) = top_global_for_child_global(cscope, cur_g) else {
        return ex;
    };
    let Some(ex_obj) = as_obj(ex) else {
        return ex;
    };
    if ex_obj.get_creation_context(cscope) == Some(cur_ctx)
        && !proto_chain_reaches_top_intrinsic(cscope, top_g, ex_obj)
    {
        return ex;
    }
    if !proto_chain_reaches_top_intrinsic(cscope, top_g, ex_obj)
        && !ex_obj.is_proxy()
        && ex_obj.get_creation_context(cscope) == Some(cur_ctx)
    {
        return ex;
    }

    let (name_s, msg_s, is_dom_ex) = {
        v8::tc_scope!(let tc, cscope);
        let n = get_prop(tc, ex_obj, "name")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_else(|| "Error".to_string());
        let m = get_prop(tc, ex_obj, "message")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_default();
        let dom_ex = prop_obj(tc, top_g, "DOMException")
            .and_then(|c| get_prop(tc, c, "prototype"))
            .is_some_and(|dp| {
                let mut p = ex_obj.get_prototype(tc);
                for _ in 0..8 {
                    let Some(pv) = p else {
                        return false;
                    };
                    if pv.strict_equals(dp) || super::iframe_proto::proto_matches(tc, pv, dp) {
                        return true;
                    }
                    p = as_obj(pv).and_then(|o| o.get_prototype(tc));
                }
                false
            });
        diting_runtime::tc_reset_safe!(tc);
        (n, m, dom_ex)
    };

    if is_dom_ex {
        return new_dom_exception(cscope, &msg_s, &name_s);
    }
    let mv = v8_str(cscope, &msg_s);
    match name_s.as_str() {
        "TypeError" => v8::Exception::type_error(cscope, mv),
        "RangeError" => v8::Exception::range_error(cscope, mv),
        "SyntaxError" => v8::Exception::syntax_error(cscope, mv),
        "ReferenceError" => v8::Exception::reference_error(cscope, mv),
        "URIError" | "EvalError" => prop_fn(cscope, cur_g, &name_s)
            .and_then(|c| c.new_instance(cscope, &[mv.into()]))
            .map(Local::<v8::Value>::from)
            .unwrap_or_else(|| v8::Exception::error(cscope, mv)),
        "Error" => v8::Exception::error(cscope, mv),
        _ => new_dom_exception(cscope, &msg_s, &name_s),
    }
}

fn cb_xo_prom_exec(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, _| {
        if let Ok(slot) = Local::<v8::Array>::try_from(args.data()) {
            let _ = slot.set_index(sc, 0, args.get(0));
            let _ = slot.set_index(sc, 1, args.get(1));
        }
    });
}

fn cb_xo_prom_resolve(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, _| {
        if let Some(res_fn) = as_fn(args.data()) {
            let safe = re_realm_xo_val(sc, args.get(0), 0);
            let undef = v8::undefined(sc);
            let _ = res_fn.call(sc, undef.into(), &[safe]);
        }
    });
}

fn cb_xo_prom_reject(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, _| {
        if let Some(rej_fn) = as_fn(args.data()) {
            let safe = re_realm_xo_error_val(sc, args.get(0));
            let undef = v8::undefined(sc);
            let _ = rej_fn.call(sc, undef.into(), &[safe]);
        }
    });
}

fn clone_typed_array_in_cscope<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
        let len = ab.byte_length();
        let src = ab.get_backing_store();
        let dst_ab = v8::ArrayBuffer::new(cscope, len);
        let dst = dst_ab.get_backing_store();
        for i in 0..len {
            if let (Some(s), Some(d)) = (src.get(i), dst.get(i)) {
                d.set(s.get());
            }
        }
        return Some(dst_ab.into());
    }
    let view = Local::<v8::ArrayBufferView>::try_from(val).ok()?;
    let byte_len = view.byte_length();
    let byte_off = view.byte_offset();
    let src_ab = view.buffer(cscope)?;
    let src = src_ab.get_backing_store();
    let dst_ab = v8::ArrayBuffer::new(cscope, byte_len);
    let dst = dst_ab.get_backing_store();
    for i in 0..byte_len {
        if let (Some(s), Some(d)) = (src.get(byte_off + i), dst.get(i)) {
            d.set(s.get());
        }
    }
    let ctor_name = if val.is_uint8_array() {
        "Uint8Array"
    } else if val.is_int8_array() {
        "Int8Array"
    } else if val.is_uint8_clamped_array() {
        "Uint8ClampedArray"
    } else if val.is_int16_array() {
        "Int16Array"
    } else if val.is_uint16_array() {
        "Uint16Array"
    } else if val.is_int32_array() {
        "Int32Array"
    } else if val.is_uint32_array() {
        "Uint32Array"
    } else if val.is_float32_array() {
        "Float32Array"
    } else if val.is_float64_array() {
        "Float64Array"
    } else if val.is_big_int64_array() {
        "BigInt64Array"
    } else if val.is_big_uint64_array() {
        "BigUint64Array"
    } else if val.is_data_view() {
        "DataView"
    } else {
        "Uint8Array"
    };
    let cur_g = cscope.get_current_context().global(cscope);
    let ctor = prop_fn(cscope, cur_g, ctor_name)?;
    ctor.new_instance(cscope, &[dst_ab.into()])
        .map(Local::<v8::Value>::from)
}

/// Sanitize a JS value returned from a top-realm function/getter into a
/// cross-origin or sandboxed child context `cscope` so no top-realm `Function`,
/// `Array`, `Promise`, `Object.prototype`, `Error`, or un-mirrored host WebIDL
/// prototype can escape into the child realm.
pub(crate) fn re_realm_xo_val<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
    depth: u8,
) -> Local<'s, v8::Value> {
    let val = Local::new(cscope, val);
    if !val.is_object() || depth >= 8 {
        return val;
    }
    let cur_ctx = cscope.get_current_context();
    let cur_g = cur_ctx.global(cscope);
    if !is_global_xo_or_sb(cscope, cur_g) {
        return val;
    }
    let Some(top_g) = top_global_for_child_global(cscope, cur_g) else {
        return val;
    };
    let Some(obj) = as_obj(val) else {
        return val;
    };
    if obj.strict_equals(cur_g.into()) || is_window_proxy(cscope, obj) {
        return val;
    }

    if is_typeof_fn(cscope, val) {
        if !obj.is_proxy() && obj.get_creation_context(cscope) == Some(cur_ctx) {
            return val;
        }
        if let Some(f) = as_fn(val) {
            return wrap_fn_for_xo_child(cscope, cur_g, f);
        }
    }

    if val.is_array() {
        if !obj.is_proxy()
            && obj.get_creation_context(cscope) == Some(cur_ctx)
            && !proto_chain_reaches_top_intrinsic(cscope, top_g, obj)
        {
            return val;
        }
        if let Ok(arr) = Local::<v8::Array>::try_from(val) {
            let len = arr.length().min(65_536);
            let out = v8::Array::new(cscope, len as i32);
            for i in 0..len {
                if let Some(elem) = arr.get_index(cscope, i) {
                    let safe = re_realm_xo_val(cscope, elem, depth + 1);
                    let _ = out.set_index(cscope, i, safe);
                }
            }
            return out.into();
        }
    }

    if val.is_promise() {
        if !obj.is_proxy() && obj.get_creation_context(cscope) == Some(cur_ctx) {
            return val;
        }
        if let (Ok(host_p), Some(prom_ctor)) = (
            Local::<v8::Promise>::try_from(val),
            prop_fn(cscope, cur_g, "Promise"),
        ) {
            let slot = v8::Array::new(cscope, 2);
            if let Some(exec) = v8::Function::builder(cb_xo_prom_exec)
                .data(slot.into())
                .length(2)
                .build(cscope)
                && let Some(child_prom) = prom_ctor.new_instance(cscope, &[exec.into()])
                && let (Some(res_fn), Some(rej_fn)) = (
                    slot.get_index(cscope, 0).and_then(as_fn),
                    slot.get_index(cscope, 1).and_then(as_fn),
                )
            {
                let on_ok = v8::Function::builder(cb_xo_prom_resolve)
                    .data(res_fn.into())
                    .length(1)
                    .build(cscope);
                let on_err = v8::Function::builder(cb_xo_prom_reject)
                    .data(rej_fn.into())
                    .length(1)
                    .build(cscope);
                if let (Some(ok_f), Some(err_f)) = (on_ok, on_err) {
                    let _ = host_p.then2(cscope, ok_f, err_f);
                    return child_prom.into();
                }
            }
        }
    }

    if val.is_array_buffer() || val.is_array_buffer_view() {
        if !obj.is_proxy() && obj.get_creation_context(cscope) == Some(cur_ctx) {
            return val;
        }
        if let Some(cloned) = clone_typed_array_in_cscope(cscope, val) {
            return cloned;
        }
    }

    if !proto_chain_reaches_top_intrinsic(cscope, top_g, obj) {
        return val;
    }

    if val.is_native_error() {
        return re_realm_xo_error_val(cscope, val);
    }

    let top_obj_p =
        prop_obj(cscope, top_g, "Object").and_then(|c| get_prop(cscope, c, "prototype"));
    let unwrapped_obj = crate::webidl::core::dispatch::unwrap_platform_proxy(cscope, obj)
        .unwrap_or_else(|| Local::new(cscope, obj));
    let cur_p = unwrapped_obj.get_prototype(cscope);

    // Plain top-realm data object (e.g. `performance.toJSON()`, descriptor, dict):
    // clone into a fresh child-realm object when it has no own functions and is not
    // a platform proxy or DOM node.
    if cur_p.is_some_and(|p| top_obj_p.is_some_and(|tp| p.strict_equals(tp)))
        && !obj.is_proxy()
        && crate::dom_wrapper::dom_node_nid(cscope, obj).is_none()
        && let Some(keys) = obj.get_own_property_names(
            cscope,
            v8::GetPropertyNamesArgs {
                mode: v8::KeyCollectionMode::OwnOnly,
                property_filter: v8::PropertyFilter::ONLY_ENUMERABLE,
                ..Default::default()
            },
        )
    {
        let n = keys.length().min(256);
        let mut has_fn = false;
        let mut pairs: Vec<(Local<v8::Value>, Local<v8::Value>)> = Vec::with_capacity(n as usize);
        for i in 0..n {
            let Some(k) = keys.get_index(cscope, i) else {
                continue;
            };
            if let Some(v) = obj.get(cscope, k) {
                if is_typeof_fn(cscope, v) {
                    has_fn = true;
                    break;
                }
                pairs.push((k, v));
            }
        }
        if !has_fn {
            let cloned = v8::Object::new(cscope);
            for (k, v) in pairs {
                let safe = re_realm_xo_val(cscope, v, depth + 1);
                let _ = cloned.set(cscope, k, safe);
            }
            return cloned.into();
        }
    }

    // Per-iframe host WebIDL instance (not a shared top singleton): re-prototype
    // onto `win`'s child mirror prototype chain (which terminates in child's
    // `Object.prototype` and wraps all own methods/accessors in `child_ctx`).
    if !is_shared_top_singleton(cscope, top_g, obj)
        && let Some(win) = win_for_child_global(cscope, cur_g)
        && let Some(po) = cur_p.and_then(as_obj)
        && is_host_webidl_proto(cscope, top_g, po)
    {
        reproto_host_obj_to_iframe(cscope, top_g, win, obj);
        if !proto_chain_reaches_top_intrinsic(cscope, top_g, obj) {
            return val;
        }
    }

    cached_xo_obj_proxy(cscope, cur_g, obj)
}

/// Sanitize a non-function object read through `cb_xo_bridge_get` (`window.<prop>`).
/// Never mutates prototypes of shared top-window singletons — wraps them in a
/// cached child-realm `build_xo_obj_proxy`.
pub(crate) fn re_realm_xo_bridge_obj<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    cache_holder: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if !val.is_object() {
        return val;
    }
    let cur_ctx = cscope.get_current_context();
    let cur_g = cur_ctx.global(cscope);
    if !is_global_xo_or_sb(cscope, cur_g) {
        return val;
    }
    let Some(top_g) = top_global_for_child_global(cscope, cur_g) else {
        return val;
    };
    let Some(obj) = as_obj(val) else {
        return val;
    };
    if obj.strict_equals(cur_g.into()) || is_window_proxy(cscope, obj) {
        return val;
    }
    if val.is_array()
        || val.is_promise()
        || val.is_native_error()
        || val.is_array_buffer()
        || val.is_array_buffer_view()
    {
        return re_realm_xo_val(cscope, val, 0);
    }
    if !proto_chain_reaches_top_intrinsic(cscope, top_g, obj) {
        return val;
    }
    cached_xo_obj_proxy(cscope, cache_holder, obj)
}

/// Forward a call or construct invocation from an XO child realm to a host
/// function `orig`, re-realming both the returned value and any thrown exception
/// while never swallowing V8 execution termination.
pub(crate) fn call_xo_forwarded<'s>(
    sc: &mut v8::PinScope<'s, '_>,
    orig: Local<'_, v8::Function>,
    recv: Local<'_, v8::Value>,
    fwd: &[Local<'_, v8::Value>],
    is_construct: bool,
) -> Option<Local<'s, v8::Value>> {
    let orig_l = Local::new(sc, orig);
    let recv_l = Local::new(sc, recv);
    let fwd_l: Vec<Local<v8::Value>> = fwd.iter().map(|a| Local::new(sc, *a)).collect();
    let (res_opt, caught_opt, terminating) = {
        v8::tc_scope!(let tc, sc);
        let r = if is_construct {
            orig_l
                .new_instance(tc, &fwd_l)
                .map(Local::<v8::Value>::from)
        } else {
            orig_l.call(tc, recv_l, &fwd_l)
        };
        if tc.has_terminated() || tc.is_execution_terminating() {
            if tc.has_caught() {
                let _ = tc.rethrow();
            }
            (None, None, true)
        } else if tc.has_caught() {
            let ex = tc.exception();
            diting_runtime::tc_reset_safe!(tc);
            (None, ex, false)
        } else {
            (r, None, false)
        }
    };
    if terminating {
        return None;
    }
    if let Some(ex) = caught_opt {
        let safe_ex = re_realm_xo_error_val(sc, ex);
        sc.throw_exception(safe_ex);
        return None;
    }
    res_opt.map(|v| re_realm_xo_val(sc, v, 0))
}

fn cb_xo_proto_fn_forward(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
        let Some(orig) = as_fn(args.data()) else {
            return;
        };
        let argc = args.length().max(0) as usize;
        let mut fwd = Vec::with_capacity(argc);
        for i in 0..argc {
            fwd.push(args.get(i as i32));
        }
        if let Some(val) = call_xo_forwarded(sc, orig, args.this().into(), &fwd, false) {
            rv.set(val);
        }
    });
}

#[inline]
fn needs_xo_fn_wrap(
    cscope: &mut v8::PinScope<'_, '_>,
    cur_ctx: Local<'_, v8::Context>,
    val: Local<'_, v8::Value>,
) -> bool {
    if !is_typeof_fn(cscope, val) {
        return false;
    }
    let Some(obj) = as_obj(val) else {
        return false;
    };
    obj.is_proxy() || obj.get_creation_context(cscope) != Some(cur_ctx)
}

/// Build a lightweight child-context forwarder for a mirrored WebIDL prototype
/// method or getter/setter so `method.constructor === child.Function`.
pub(crate) fn wrap_xo_proto_fn<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    orig: Local<'_, v8::Function>,
) -> Option<Local<'s, v8::Function>> {
    let orig_l = Local::new(cscope, orig);
    let len = prop_i32(cscope, orig_l.into(), "length").unwrap_or(0);
    let wrapped = v8::Function::builder(cb_xo_proto_fn_forward)
        .data(orig_l.into())
        .length(len)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(cscope)?;
    if let Some(name_s) =
        get_prop(cscope, orig_l.into(), "name").and_then(|v| Local::<v8::String>::try_from(v).ok())
    {
        wrapped.set_name(name_s);
    }
    crate::webidl::core::bootstrap::mark_native_direct(cscope, wrapped.into(), None);
    Some(wrapped)
}

/// Wrap all own top-realm methods and getter/setter accessors on child mirror
/// prototype `cp` inside `cscope` (the XO child `v8::Context`).
fn wrap_xo_child_proto_in_cscope(
    cscope: &mut v8::PinScope<'_, '_>,
    child_proxy: Local<'_, v8::Object>,
    cp: Local<'_, v8::Object>,
) {
    if priv_get(cscope, cp, PRIV_XO_PROTO_WRAPPED).is_some_and(|v| v.boolean_value(cscope)) {
        return;
    }
    let tr = v8::Boolean::new(cscope, true);
    priv_set(cscope, cp, PRIV_XO_PROTO_WRAPPED, tr.into());

    let Some(keys) = cp.get_own_property_names(
        cscope,
        v8::GetPropertyNamesArgs {
            mode: v8::KeyCollectionMode::OwnOnly,
            property_filter: v8::PropertyFilter::ALL_PROPERTIES,
            ..Default::default()
        },
    ) else {
        return;
    };
    let cur_ctx = cscope.get_current_context();
    let k_ctor = istr(cscope, b"constructor");
    let k_value = istr(cscope, b"value");
    let k_get = istr(cscope, b"get");
    let k_set = istr(cscope, b"set");
    let ctor_is_eager =
        priv_get(cscope, cp, PRIV_PROTO_CTOR_EAGER).is_some_and(|v| v.boolean_value(cscope));

    v8::tc_scope!(let tc, cscope);
    for i in 0..keys.length() {
        let Some(k) = keys.get_index(tc, i) else {
            continue;
        };
        if k.strict_equals(k_ctor.into()) {
            if !ctor_is_eager {
                continue;
            }
            if let Some(ctor_v) = cp.get(tc, k)
                && needs_xo_fn_wrap(tc, cur_ctx, ctor_v)
                && let Some(ctor_fn) = as_fn(ctor_v)
            {
                let cname_opt = get_prop(tc, ctor_fn.into(), "name")
                    .and_then(|v| Local::<v8::String>::try_from(v).ok());
                let cname_s = cname_opt
                    .map(|s| s.to_rust_string_lossy(tc))
                    .unwrap_or_default();
                let wrapped = if let Some(cname) = cname_opt
                    && !cname_s.is_empty()
                    && let Some(v) = child_proxy.get(tc, cname.into())
                    && v.is_function()
                {
                    v
                } else {
                    wrap_fn_for_xo_child(tc, child_proxy, ctor_fn)
                };
                let _ = cp.define_own_property(
                    tc,
                    k_ctor.into(),
                    wrapped,
                    PropertyAttribute::DONT_ENUM,
                );
            }
            diting_runtime::tc_reset_safe!(tc);
            continue;
        }
        let Ok(k_name) = Local::<v8::Name>::try_from(k) else {
            continue;
        };
        let desc_opt = cp.get_own_property_descriptor(tc, k_name).and_then(as_obj);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            continue;
        }
        let Some(desc) = desc_opt else {
            continue;
        };
        if !prop_bool(tc, desc, "configurable") {
            continue;
        }
        let enumerable = prop_bool(tc, desc, "enumerable");
        let has_val = desc.has_own_property(tc, k_value.into()) == Some(true);
        if has_val {
            let Some(vv) = desc.get(tc, k_value.into()) else {
                continue;
            };
            if !needs_xo_fn_wrap(tc, cur_ctx, vv) {
                continue;
            }
            let Some(vf) = as_fn(vv) else {
                continue;
            };
            let Some(wf) = wrap_xo_proto_fn(tc, vf) else {
                continue;
            };
            let writable = prop_bool(tc, desc, "writable");
            let mut pd = v8::PropertyDescriptor::new_from_value_writable(wf.into(), writable);
            pd.set_enumerable(enumerable);
            pd.set_configurable(true);
            let _ = cp.define_property(tc, k_name, &pd);
            diting_runtime::tc_reset_safe!(tc);
        } else {
            let gv = desc
                .get(tc, k_get.into())
                .unwrap_or_else(|| v8::undefined(tc).into());
            let sv = desc
                .get(tc, k_set.into())
                .unwrap_or_else(|| v8::undefined(tc).into());
            let wrap_g = needs_xo_fn_wrap(tc, cur_ctx, gv);
            let wrap_s = needs_xo_fn_wrap(tc, cur_ctx, sv);
            if !wrap_g && !wrap_s {
                continue;
            }
            let new_g: Local<v8::Value> = if wrap_g
                && let Some(gf) = as_fn(gv)
                && let Some(wg) = wrap_xo_proto_fn(tc, gf)
            {
                wg.into()
            } else {
                gv
            };
            let new_s: Local<v8::Value> = if wrap_s
                && let Some(sf) = as_fn(sv)
                && let Some(ws) = wrap_xo_proto_fn(tc, sf)
            {
                ws.into()
            } else {
                sv
            };
            let mut pd = v8::PropertyDescriptor::new_from_get_set(new_g, new_s);
            pd.set_enumerable(enumerable);
            pd.set_configurable(true);
            let _ = cp.define_property(tc, k_name, &pd);
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

/// Called inside `ensure_child_context_for_win` right after `reparent_child_root_protos`
/// for cross-origin / opaque-sandboxed iframes: wraps all methods and accessors on
/// every mirror prototype already materialized before `child_ctx` existed.
pub(crate) fn wrap_existing_xo_child_protos(
    cscope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) {
    let win = super::iframe_context::unwrap_iframe_win(cscope, Local::new(cscope, win));
    let Some(map) = crate::dom_wrapper::iframe_fast_proto_map_for_win(cscope, win)
        .or_else(|| priv_get(cscope, win, b"diting#childProtoMap").and_then(as_map))
    else {
        return;
    };
    if map.size() == 0 {
        return;
    }
    let child_proxy = cscope.get_current_context().global(cscope);
    let kv = map.as_array(cscope);
    let mut i = 1u32;
    while i < kv.length() {
        if let Some(cp) = idx_obj(cscope, kv, i) {
            wrap_xo_child_proto_in_cscope(cscope, child_proxy, cp);
        }
        i += 2;
    }
}

/// Called at the end of `win_child_proto_inner` when lazily creating a new mirror
/// prototype: if `win` is cross-origin/sandboxed and its `child_ctx` already
/// exists, immediately wraps all copied methods and accessors in `child_ctx`.
pub(crate) fn wrap_single_xo_child_proto(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
    cp: Local<'_, v8::Object>,
) {
    if !is_win_xo_or_sb(scope, win) {
        return;
    }
    let Some(child_ctx) = existing_child_context_for_win(scope, win) else {
        return;
    };
    let cscope = &mut v8::ContextScope::new(scope, child_ctx);
    let child_proxy = child_ctx.global(cscope);
    wrap_xo_child_proto_in_cscope(cscope, child_proxy, cp);
}

/// Wrap `cp.constructor` inside `child_ctx` after a lazy per-iframe constructor
/// (`DOMException`, `MessageEvent`, `Blob`, etc.) stamps an eager host-realm
/// constructor onto an already-wrapped XO/sandboxed child prototype.
pub(crate) fn wrap_single_xo_child_proto_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
    cp: Local<'_, v8::Object>,
) {
    if !is_win_xo_or_sb(scope, win) {
        return;
    }
    let Some(child_ctx) = existing_child_context_for_win(scope, win) else {
        return;
    };
    let cscope = &mut v8::ContextScope::new(scope, child_ctx);
    let child_proxy = child_ctx.global(cscope);
    let cur_ctx = cscope.get_current_context();
    let k_ctor = istr(cscope, b"constructor");
    v8::tc_scope!(let tc, cscope);
    if let Some(ctor_v) = cp.get(tc, k_ctor.into())
        && needs_xo_fn_wrap(tc, cur_ctx, ctor_v)
        && let Some(ctor_fn) = as_fn(ctor_v)
    {
        let wrapped = wrap_fn_for_xo_child(tc, child_proxy, ctor_fn);
        let _ = cp.define_own_property(tc, k_ctor.into(), wrapped, PropertyAttribute::DONT_ENUM);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

/// Resolve a lazy `"constructor"` property for a cross-origin/sandboxed
/// iframe's mirror prototype directly from the child context's global object
/// so `document.constructor` / `div.constructor` return the child-realm wrapped
/// constructor instead of the top-realm proxy.
pub(crate) fn resolve_xo_lazy_ctor<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
    cname: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if !is_win_xo_or_sb(cscope, win) {
        return None;
    }
    let child_ctx = existing_child_context_for_win(cscope, win)?;
    let xo_scope = &mut v8::ContextScope::new(cscope, child_ctx);
    let child_g = child_ctx.global(xo_scope);
    child_g.get(xo_scope, cname).filter(|v| !v.is_undefined())
}

/// Clone a property descriptor object `dobj` into `cscope` (used when an XO
/// child inspects `Object.getOwnPropertyDescriptor` on a `WindowProxy` or
/// `Location` proxy in its own `same_origin` branch).
pub(crate) fn clone_desc_in_cscope<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    dobj: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let out = v8::Object::new(cscope);
    let k_val = istr(cscope, b"value");
    let has_val = dobj.has_own_property(cscope, k_val.into()) == Some(true);
    let en = prop_bool(cscope, dobj, "enumerable");
    let cf = prop_bool(cscope, dobj, "configurable");
    set_prop(
        cscope,
        out,
        "enumerable",
        v8::Boolean::new(cscope, en).into(),
    );
    set_prop(
        cscope,
        out,
        "configurable",
        v8::Boolean::new(cscope, cf).into(),
    );
    if has_val {
        let wr = prop_bool(cscope, dobj, "writable");
        set_prop(cscope, out, "writable", v8::Boolean::new(cscope, wr).into());
        if let Some(v) = get_prop(cscope, dobj, "value") {
            let safe = re_realm_xo_val(cscope, v, 0);
            set_prop(cscope, out, "value", safe);
        }
    } else {
        if let Some(g) = get_prop(cscope, dobj, "get") {
            let safe = re_realm_xo_val(cscope, g, 0);
            set_prop(cscope, out, "get", safe);
        }
        if let Some(s) = get_prop(cscope, dobj, "set") {
            let safe = re_realm_xo_val(cscope, s, 0);
            set_prop(cscope, out, "set", safe);
        }
    }
    out
}
