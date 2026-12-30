//! Cross-origin and opaque-sandboxed `<iframe>` child-realm isolation.
//!
//! Severs prototype-chain paths from a cross-origin or sandboxed child
//! `v8::Context` back to the parent realm (`_IframeWindow.prototype ->
//! Window.prototype -> EventTarget.prototype -> parent Object.prototype`),
//! wraps forwarded functions/constructors and `location`/`history` in
//! child-realm proxies, and backs child `crypto.{getRandomValues,randomUUID}`
//! with OS cryptographic entropy (`getrandom::fill`).

use v8::{self, Local, PropertyAttribute};

use crate::webidl::core::bootstrap::mark_native_direct;
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{as_fn, as_obj, priv_get_obj, priv_set, prop_i32, prop_obj};
use crate::webidl::fetch::blob_form::v8_str;

const PRIV_XO_FN_CACHE: &[u8] = b"diting#xoFnCache";
const PRIV_XO_PROTO_PROXY_CACHE: &[u8] = b"diting#xoProtoProxyCache";

fn is_blocked_xo_window_prop(name: &str) -> bool {
    matches!(
        name,
        "_OPS"
            | "_frameEl"
            | "_parentWin"
            | "_iframeWin"
            | "_iframeDoc"
            | "_iframeWinProxy"
            | "_markNative"
            | "_markNativeProto"
            | "_cacheLive"
            | "_ditingIframeViewport"
            | "_selectionFor"
            | "__def"
            | "__hideOwn"
            | "__diting_cdp"
            | "__diting_webmcp"
            | "__diting_objects"
            | "__diting_cdp_dom"
            | "__diting_inspector_claim"
    ) || name.starts_with("__diting_")
        || name.starts_with("_diting")
}

fn is_object_proto_prop(name: &str) -> bool {
    matches!(
        name,
        "constructor"
            | "__proto__"
            | "toString"
            | "valueOf"
            | "hasOwnProperty"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
            | "toLocaleString"
    )
}

fn prop_to_name<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prop: Local<'_, v8::Value>,
) -> Local<'s, v8::Name> {
    let prop_l = Local::new(scope, prop);
    Local::<v8::Name>::try_from(prop_l).unwrap_or_else(|_| v8_str(scope, "").into())
}

fn cb_xo_fn_forward(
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
        rv_opt(
            &mut rv,
            super::iframe_xo_wrap::call_xo_forwarded(
                sc,
                orig,
                args.this().into(),
                &fwd,
                args.is_construct_call(),
            ),
        );
    });
}

fn cb_xo_fn_has_instance(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
        let lhs = args.get(0);
        if !lhs.is_object() {
            rv.set_bool(false);
            return;
        }
        if let Some(wp) = prop_obj(sc, args.this(), "prototype")
            && let Some(lhs_obj) = as_obj(lhs)
        {
            let mut cur = lhs_obj.get_prototype(sc);
            for _ in 0..32 {
                let Some(pv) = cur else {
                    break;
                };
                if pv.is_null_or_undefined() {
                    break;
                }
                if pv.strict_equals(wp.into()) {
                    rv.set_bool(true);
                    return;
                }
                cur = as_obj(pv).and_then(|o| o.get_prototype(sc));
            }
        }
        let Some(orig) = as_obj(args.data()) else {
            rv.set_bool(false);
            return;
        };
        let ok = lhs.instance_of(sc, orig).unwrap_or(false);
        rv.set_bool(ok);
    });
}

pub(super) fn wrap_fn_for_xo_child<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    cache_holder: Local<'_, v8::Object>,
    orig: Local<'_, v8::Function>,
) -> Local<'s, v8::Value> {
    let orig = Local::new(cscope, orig);
    let cache = match priv_get_obj(cscope, cache_holder, PRIV_XO_FN_CACHE)
        .and_then(|o| Local::<v8::Map>::try_from(o).ok())
    {
        Some(m) => m,
        None => {
            let m = v8::Map::new(cscope);
            priv_set(cscope, cache_holder, PRIV_XO_FN_CACHE, m.into());
            m
        }
    };
    if let Some(existing) = cache.get(cscope, orig.into()).filter(|v| v.is_function()) {
        return existing;
    }
    let pk = v8_str(cscope, "prototype");
    let is_ctor = orig.has_own_property(cscope, pk.into()).unwrap_or(false);
    let len = prop_i32(cscope, orig.into(), "length").unwrap_or(0);
    let builder = v8::Function::builder(cb_xo_fn_forward)
        .data(orig.into())
        .length(len);
    let wrapper_opt = if is_ctor {
        builder.build(cscope)
    } else {
        builder
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(cscope)
    };
    let Some(wrapper) = wrapper_opt else {
        return v8::undefined(cscope).into();
    };
    let orig_name = super::iframe_xo_wrap::safe_fn_name(cscope, orig);
    if orig_name.length() > 0 {
        wrapper.set_name(orig_name);
    }
    mark_native_direct(cscope, wrapper.into(), None);
    let _ = cache.set(cscope, orig.into(), wrapper.into());

    // Mirror static constants, static methods, and the isolated `.prototype`
    // chain so WebIDL constructors (`TouchEvent`, `PointerEvent`, `HTMLElement`,
    // `Document`, `URL.createObjectURL`, `XMLHttpRequest.DONE`, etc.) preserve
    // full prototype inheritance and `Object.getPrototypeOf(ev) === Ctor.prototype`
    // inside cross-origin / sandboxed iframes without ever leaking parent
    // `Object.prototype` or parent `Function`.
    if is_ctor && let Some(orig_proto) = prop_obj(cscope, orig.into(), "prototype") {
        let cur_g = cscope.get_current_context().global(cscope);
        let top_g_opt = super::iframe_context::top_global_for_child_global(cscope, cur_g);
        let win_opt = super::iframe_context::win_for_child_global(cscope, cur_g);
        let mirror_cp = if super::iframe_proto::host_proto_of(cscope, orig_proto.into()).is_some() {
            Some(orig_proto)
        } else if let (Some(top_g), Some(win)) = (top_g_opt, win_opt)
            && super::iframe_proto::is_host_webidl_proto(cscope, top_g, orig_proto)
        {
            Some(super::iframe_proto::win_child_proto(
                cscope, top_g, win, orig_proto,
            ))
        } else {
            None
        };

        if let Some(cp) = mirror_cp {
            if let Some(top_g) = top_g_opt {
                super::iframe_xo_wrap::ensure_xo_mirror_chain_isolated(cscope, top_g, cur_g, cp);
            }
            let should_set_ctor = super::iframe_proto::host_proto_of(cscope, cp.into())
                .and_then(|hp| crate::webidl::fetch::blob_form::get_prop(cscope, hp, "constructor"))
                .and_then(as_fn)
                .map(|hctor| {
                    let hname = super::iframe_xo_wrap::safe_fn_name(cscope, hctor)
                        .to_rust_string_lossy(cscope);
                    let wname = orig_name.to_rust_string_lossy(cscope);
                    hname.is_empty() || hname == wname
                })
                .unwrap_or(true);
            if should_set_ctor {
                super::iframe_proto::set_child_proto_ctor_if_not_busy(cscope, cp, wrapper.into());
            }
            let _ = wrapper.set(cscope, pk.into(), cp.into());
            let mut pdesc = v8::PropertyDescriptor::new_from_value_writable(cp.into(), false);
            pdesc.set_enumerable(false);
            pdesc.set_configurable(false);
            let _ = wrapper.define_property(cscope, pk.into(), &pdesc);
        } else {
            if let Some(proto_proxy) = build_xo_proto_proxy(cscope, orig_proto) {
                let _ = wrapper.set(cscope, pk.into(), proto_proxy.into());
                let mut pdesc =
                    v8::PropertyDescriptor::new_from_value_writable(proto_proxy.into(), false);
                pdesc.set_enumerable(false);
                pdesc.set_configurable(false);
                let _ = wrapper.define_property(cscope, pk.into(), &pdesc);
            }
            if let Some(has_inst) = v8::Function::builder(cb_xo_fn_has_instance)
                .data(orig.into())
                .length(1)
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(cscope)
            {
                let sym = v8::Symbol::get_has_instance(cscope);
                let _ = wrapper.define_own_property(
                    cscope,
                    sym.into(),
                    has_inst.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }
    if is_ctor && let Some(names) = orig.get_own_property_names(cscope, Default::default()) {
        let n = names.length().min(256);
        for i in 0..n {
            let Some(k) = names.get_index(cscope, i) else {
                continue;
            };
            let ks = k.to_rust_string_lossy(cscope);
            if matches!(
                ks.as_str(),
                "prototype" | "length" | "name" | "arguments" | "caller"
            ) || is_blocked_xo_window_prop(&ks)
            {
                continue;
            }
            if let Some(v) = orig.get(cscope, k) {
                let kn = prop_to_name(cscope, k);
                if v.is_number() || v.is_string() || v.is_boolean() {
                    let _ = wrapper.define_own_property(
                        cscope,
                        kn,
                        v,
                        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
                    );
                } else if is_typeof_fn(cscope, v)
                    && let Some(sf) = as_fn(v)
                {
                    let pair = v8::Array::new(cscope, 2);
                    pair.set_index(cscope, 0, sf.into());
                    pair.set_index(cscope, 1, orig.into());
                    let slen = prop_i32(cscope, sf.into(), "length").unwrap_or(0);
                    if let Some(bound) = v8::Function::builder(cb_xo_bound_method_forward)
                        .data(pair.into())
                        .length(slen)
                        .constructor_behavior(v8::ConstructorBehavior::Throw)
                        .build(cscope)
                    {
                        let sn = super::iframe_xo_wrap::safe_fn_name(cscope, sf);
                        if sn.length() > 0 {
                            bound.set_name(sn);
                        } else {
                            bound.set_name(v8_str(cscope, &ks));
                        }
                        mark_native_direct(cscope, bound.into(), None);
                        let _ = wrapper.define_own_property(
                            cscope,
                            kn,
                            bound.into(),
                            PropertyAttribute::NONE,
                        );
                    }
                }
            }
        }
    }
    wrapper.into()
}

#[inline]
pub(super) fn is_typeof_fn(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> bool {
    if !val.is_function() {
        return false;
    }
    let fn_ty = crate::webidl::core::v8_util::istr(scope, b"function");
    val.type_of(scope).strict_equals(fn_ty.into())
}

fn cb_xo_bridge_get(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
        let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
            return;
        };
        let Some(win) = cfg.get_index(sc, 0).and_then(as_obj) else {
            return;
        };
        let Some(et_proto) = cfg.get_index(sc, 1).and_then(as_obj) else {
            return;
        };
        let Some(target) = as_obj(args.get(0)) else {
            return;
        };
        let prop = args.get(1);
        let key_name = prop_to_name(sc, prop);
        if target.has_own_property(sc, key_name) == Some(true) {
            rv_opt(&mut rv, target.get(sc, prop));
            return;
        }
        if prop.is_string() {
            let name = prop.to_rust_string_lossy(sc);
            if is_object_proto_prop(&name) {
                rv_opt(&mut rv, et_proto.get(sc, prop));
                return;
            }
            if is_blocked_xo_window_prop(&name) {
                rv.set_undefined();
                return;
            }
            if name == "clientInformation" {
                let g = sc.get_current_context().global(sc);
                let nk = v8_str(sc, "navigator");
                rv_opt(&mut rv, g.get(sc, nk.into()));
                return;
            }
        }
        let (val_opt, caught_opt, terminating) = {
            v8::tc_scope!(let tc, sc);
            let v = win.get(tc, prop);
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
                (v, None, false)
            }
        };
        if terminating {
            return;
        }
        if let Some(ex) = caught_opt {
            let safe_ex = super::iframe_xo_wrap::re_realm_xo_error_val(sc, ex);
            sc.throw_exception(safe_ex);
            return;
        }
        if let Some(val) = val_opt {
            if is_typeof_fn(sc, val)
                && let Some(f) = as_fn(val)
            {
                rv.set(wrap_fn_for_xo_child(sc, target, f));
                return;
            }
            rv.set(super::iframe_xo_wrap::re_realm_xo_bridge_obj(
                sc, target, val,
            ));
        }
    });
}

fn cb_xo_bridge_set(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
        let Some(win) = as_obj(args.data()) else {
            rv.set_bool(false);
            return;
        };
        let Some(target) = as_obj(args.get(0)) else {
            rv.set_bool(false);
            return;
        };
        let prop = args.get(1);
        let val = args.get(2);
        // Forward `on*` event handler assignments (e.g. `window.onmessage = fn`)
        // to `win`'s own handler accessor while keeping arbitrary prototype writes
        // isolated inside child `target`.
        if prop.is_string() {
            let name = prop.to_rust_string_lossy(sc);
            let key_name = prop_to_name(sc, prop);
            if name.starts_with("on")
                && name.len() > 2
                && name.bytes().all(|b| b.is_ascii_lowercase())
                && win.has_own_property(sc, key_name) == Some(true)
            {
                let ok = win.set(sc, prop, val).unwrap_or(false);
                rv.set_bool(ok);
                return;
            }
        }
        let ok = target.set(sc, prop, val).unwrap_or(false);
        rv.set_bool(ok);
    });
}

fn cb_xo_bridge_has(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
        let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
            rv.set_bool(false);
            return;
        };
        let Some(win) = cfg.get_index(sc, 0).and_then(as_obj) else {
            rv.set_bool(false);
            return;
        };
        let Some(et_proto) = cfg.get_index(sc, 1).and_then(as_obj) else {
            rv.set_bool(false);
            return;
        };
        let Some(target) = as_obj(args.get(0)) else {
            rv.set_bool(false);
            return;
        };
        let prop = args.get(1);
        if target.has(sc, prop) == Some(true) {
            rv.set_bool(true);
            return;
        }
        if prop.is_string() {
            let name = prop.to_rust_string_lossy(sc);
            if is_object_proto_prop(&name) {
                rv.set_bool(et_proto.has(sc, prop).unwrap_or(false));
                return;
            }
            if is_blocked_xo_window_prop(&name) {
                rv.set_bool(false);
                return;
            }
        }
        rv.set_bool(win.has(sc, prop).unwrap_or(false));
    });
}

fn cb_xo_bridge_get_proto(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_sc, args, mut rv| {
        rv.set(args.data());
    });
}

fn cb_xo_bridge_set_proto_false(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_sc, _args, mut rv| {
        rv.set_bool(false);
    });
}

pub(super) fn cb_xo_bound_method_forward(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
        let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
            return;
        };
        let Some(orig) = pair.get_index(sc, 0).and_then(as_fn) else {
            return;
        };
        let Some(recv) = pair.get_index(sc, 1) else {
            return;
        };
        let argc = args.length().max(0) as usize;
        let mut fwd = Vec::with_capacity(argc);
        for i in 0..argc {
            fwd.push(args.get(i as i32));
        }
        rv_opt(
            &mut rv,
            super::iframe_xo_wrap::call_xo_forwarded(sc, orig, recv, &fwd, false),
        );
    });
}

fn wrap_xo_cached_method<'s>(
    sc: &mut v8::PinScope<'s, '_>,
    fn_cache: Option<Local<'_, v8::Map>>,
    backing: Local<'_, v8::Object>,
    f: Local<'s, v8::Function>,
    bind_methods: bool,
    fallback_name: Option<&str>,
) -> Option<Local<'s, v8::Function>> {
    if let Some(cache) = fn_cache
        && let Some(hit) = cache.get(sc, f.into()).and_then(as_fn)
    {
        return Some(hit);
    }
    let len = prop_i32(sc, f.into(), "length").unwrap_or(0);
    let wrapped = if bind_methods {
        let pair = v8::Array::new(sc, 2);
        pair.set_index(sc, 0, f.into());
        pair.set_index(sc, 1, backing.into());
        v8::Function::builder(cb_xo_bound_method_forward)
            .data(pair.into())
            .length(len)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(sc)?
    } else {
        v8::Function::builder(cb_xo_fn_forward)
            .data(f.into())
            .length(len)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(sc)?
    };
    let sn = super::iframe_xo_wrap::safe_fn_name(sc, f);
    if sn.length() > 0 {
        wrapped.set_name(sn);
    } else if let Some(fb) = fallback_name
        && !fb.is_empty()
    {
        wrapped.set_name(v8_str(sc, fb));
    }
    mark_native_direct(sc, wrapped.into(), None);
    if let Some(cache) = fn_cache {
        let _ = cache.set(sc, f.into(), wrapped.into());
    }
    Some(wrapped)
}

fn cb_xo_obj_proxy_get(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
        let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
            return;
        };
        let Some(backing) = cfg.get_index(sc, 0).and_then(as_obj) else {
            return;
        };
        let Some(obj_proto) = cfg.get_index(sc, 1).and_then(as_obj) else {
            return;
        };
        let bind_methods = cfg.get_index(sc, 3).is_none_or(|v| v.boolean_value(sc));
        let fn_cache = cfg
            .get_index(sc, 5)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok());
        let prop = args.get(1);
        let key_name = prop_to_name(sc, prop);
        if let Some(target) = as_obj(args.get(0))
            && target.has_own_property(sc, key_name) == Some(true)
        {
            rv_opt(&mut rv, target.get(sc, prop));
            return;
        }
        let prop_str_opt = prop.is_string().then(|| prop.to_rust_string_lossy(sc));
        if let Some(ref name) = prop_str_opt {
            if is_object_proto_prop(name) && name != "toString" {
                rv_opt(&mut rv, obj_proto.get(sc, prop));
                return;
            }
            if is_blocked_xo_window_prop(name) {
                rv.set_undefined();
                return;
            }
        }
        let receiver = args.get(2);
        let self_proxy = cfg.get_index(sc, 4);
        let (val_opt, caught_opt, terminating) = {
            v8::tc_scope!(let tc, sc);
            let v = if !bind_methods
                && receiver.is_object()
                && !self_proxy.is_some_and(|p| receiver.strict_equals(p))
                && let Some(refl) = {
                    let cg = tc.get_current_context().global(tc);
                    prop_obj(tc, cg, "Reflect")
                } {
                crate::webidl::core::value_families::call_method(
                    tc,
                    refl,
                    "get",
                    &[backing.into(), prop, receiver],
                )
            } else {
                backing.get(tc, prop)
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
                (v, None, false)
            }
        };
        if terminating {
            return;
        }
        if let Some(ex) = caught_opt {
            let safe_ex = super::iframe_xo_wrap::re_realm_xo_error_val(sc, ex);
            sc.throw_exception(safe_ex);
            return;
        }
        if let Some(val) = val_opt {
            if is_typeof_fn(sc, val)
                && let Some(f) = as_fn(val)
                && let Some(wrapped) = wrap_xo_cached_method(
                    sc,
                    fn_cache,
                    backing,
                    f,
                    bind_methods,
                    prop_str_opt.as_deref(),
                )
            {
                rv.set(wrapped.into());
                return;
            }
            rv.set(super::iframe_xo_wrap::re_realm_xo_val(sc, val, 0));
        }
    });
}

pub(super) fn build_xo_child_proto_bridge<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
    et_proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Proxy>> {
    let target = v8::Object::new(cscope);
    let _ = target.set_prototype(cscope, et_proto.into());
    super::iframe_xo_parity::set_to_string_tag(cscope, target, "WindowProperties");
    let cfg = v8::Array::new(cscope, 2);
    cfg.set_index(cscope, 0, win.into());
    cfg.set_index(cscope, 1, et_proto.into());

    let handler = v8::Object::new(cscope);
    if let Some(f) = v8::Function::builder(cb_xo_bridge_get)
        .data(cfg.into())
        .length(3)
        .build(cscope)
    {
        let k = v8_str(cscope, "get");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    if let Some(f) = v8::Function::builder(cb_xo_bridge_set)
        .data(win.into())
        .length(4)
        .build(cscope)
    {
        let k = v8_str(cscope, "set");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    if let Some(f) = v8::Function::builder(cb_xo_bridge_has)
        .data(cfg.into())
        .length(2)
        .build(cscope)
    {
        let k = v8_str(cscope, "has");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    if let Some(f) = v8::Function::builder(cb_xo_bridge_get_proto)
        .data(et_proto.into())
        .length(1)
        .build(cscope)
    {
        let k = v8_str(cscope, "getPrototypeOf");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    if let Some(f) = v8::Function::builder(cb_xo_bridge_set_proto_false)
        .length(2)
        .build(cscope)
    {
        let k = v8_str(cscope, "setPrototypeOf");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    v8::Proxy::new(cscope, target, handler)
}

pub(super) fn build_xo_obj_proxy<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    backing: Local<'_, v8::Object>,
    forwarded_setters: &[&str],
) -> Option<Local<'s, v8::Proxy>> {
    build_xo_obj_proxy_inner(cscope, backing, forwarded_setters, true, None)
}

fn build_xo_proto_proxy<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    backing: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Proxy>> {
    build_xo_proto_proxy_depth(cscope, backing, 0)
}

fn build_xo_proto_proxy_depth<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    backing: Local<'_, v8::Object>,
    depth: u8,
) -> Option<Local<'s, v8::Proxy>> {
    let cur_g = cscope.get_current_context().global(cscope);
    let cache = match priv_get_obj(cscope, cur_g, PRIV_XO_PROTO_PROXY_CACHE)
        .and_then(|o| Local::<v8::Map>::try_from(o).ok())
    {
        Some(m) => m,
        None => {
            let m = v8::Map::new(cscope);
            priv_set(cscope, cur_g, PRIV_XO_PROTO_PROXY_CACHE, m.into());
            m
        }
    };
    if let Some(hit) = cache
        .get(cscope, backing.into())
        .and_then(|v| Local::<v8::Proxy>::try_from(v).ok())
    {
        return Some(hit);
    }
    let parent_proto = resolve_xo_parent_proto(cscope, cur_g, backing, depth);
    let proxy = build_xo_obj_proxy_inner(cscope, backing, &[], false, parent_proto)?;
    let _ = cache.set(cscope, backing.into(), proxy.into());
    Some(proxy)
}

fn resolve_xo_parent_proto<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    cur_g: Local<'_, v8::Object>,
    backing: Local<'_, v8::Object>,
    depth: u8,
) -> Option<Local<'s, v8::Value>> {
    let child_obj_p = prop_obj(cscope, cur_g, "Object")
        .and_then(|c| crate::webidl::fetch::blob_form::get_prop(cscope, c, "prototype"));
    if depth >= 16 {
        return child_obj_p;
    }
    let raw_parent = backing.get_prototype(cscope)?;
    if raw_parent.is_null_or_undefined() {
        return Some(v8::null(cscope).into());
    }
    let top_g_opt = super::iframe_context::top_global_for_child_global(cscope, cur_g);
    let top_obj_p = top_g_opt.and_then(|tg| {
        prop_obj(cscope, tg, "Object")
            .and_then(|c| crate::webidl::fetch::blob_form::get_prop(cscope, c, "prototype"))
    });
    let top_err_p = top_g_opt.and_then(|tg| {
        prop_obj(cscope, tg, "Error")
            .and_then(|c| crate::webidl::fetch::blob_form::get_prop(cscope, c, "prototype"))
    });
    let child_err_p = prop_obj(cscope, cur_g, "Error")
        .and_then(|c| crate::webidl::fetch::blob_form::get_prop(cscope, c, "prototype"));
    if child_obj_p.is_some_and(|p| raw_parent.strict_equals(p))
        || top_obj_p.is_some_and(|p| raw_parent.strict_equals(p))
    {
        return child_obj_p;
    }
    if child_err_p.is_some_and(|p| raw_parent.strict_equals(p))
        || top_err_p.is_some_and(|p| raw_parent.strict_equals(p))
    {
        return child_err_p.or(child_obj_p);
    }
    let parent_obj = as_obj(raw_parent)?;
    if super::iframe_proto::host_proto_of(cscope, parent_obj.into()).is_some() {
        if let Some(top_g) = top_g_opt {
            super::iframe_xo_wrap::ensure_xo_mirror_chain_isolated(
                cscope, top_g, cur_g, parent_obj,
            );
        }
        return Some(parent_obj.into());
    }
    if let (Some(top_g), Some(win)) = (
        top_g_opt,
        super::iframe_context::win_for_child_global(cscope, cur_g),
    ) && super::iframe_proto::is_host_webidl_proto(cscope, top_g, parent_obj)
    {
        let cp = super::iframe_proto::win_child_proto(cscope, top_g, win, parent_obj);
        super::iframe_xo_wrap::ensure_xo_mirror_chain_isolated(cscope, top_g, cur_g, cp);
        return Some(cp.into());
    }
    build_xo_proto_proxy_depth(cscope, parent_obj, depth + 1)
        .map(Into::into)
        .or(child_obj_p)
}

fn build_xo_obj_proxy_inner<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    backing: Local<'_, v8::Object>,
    forwarded_setters: &[&str],
    bind_methods: bool,
    proto_override: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Proxy>> {
    let target = v8::Object::new(cscope);
    let obj_proto = target.get_prototype(cscope)?;
    let obj_proto_o = as_obj(obj_proto)?;
    let eff_proto = proto_override.unwrap_or(obj_proto);
    if !eff_proto.strict_equals(obj_proto) {
        let _ = target.set_prototype(cscope, eff_proto);
    }
    let fwd_set = v8::Set::new(cscope);
    for &name in forwarded_setters {
        let k = v8_str(cscope, name);
        let _ = fwd_set.add(cscope, k.into());
    }
    let fn_cache = v8::Map::new(cscope);
    let cfg = v8::Array::new(cscope, 6);
    cfg.set_index(cscope, 0, backing.into());
    cfg.set_index(cscope, 1, obj_proto_o.into());
    cfg.set_index(cscope, 2, fwd_set.into());
    cfg.set_index(cscope, 3, v8::Boolean::new(cscope, bind_methods).into());
    cfg.set_index(cscope, 5, fn_cache.into());

    // Keep all writes isolated inside child-local `target` so a cross-origin or
    // sandboxed iframe can NEVER mutate shared parent prototypes or singletons
    // (`XMLHttpRequest.prototype`, `Element.prototype`, `crypto.subtle`, etc.).
    // Only explicit per-frame navigation setters (e.g. `location.href`) forward
    // to `backing`.
    let set_cb = |scope: &mut v8::PinScope<'_, '_>,
                  args: v8::FunctionCallbackArguments<'_>,
                  rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let Some(target) = as_obj(args.get(0)) else {
                rv.set_bool(false);
                return;
            };
            let prop = args.get(1);
            let val = args.get(2);
            if let Ok(cfg) = Local::<v8::Array>::try_from(args.data())
                && let (Some(bk), Some(fset)) = (
                    cfg.get_index(sc, 0).and_then(as_obj),
                    cfg.get_index(sc, 2)
                        .and_then(|v| Local::<v8::Set>::try_from(v).ok()),
                )
                && fset.size() > 0
                && prop.is_string()
                && fset.has(sc, prop) == Some(true)
            {
                let ok = bk.set(sc, prop, val).unwrap_or(false);
                rv.set_bool(ok);
                return;
            }
            let ok = target.set(sc, prop, val).unwrap_or(false);
            rv.set_bool(ok);
        });
    };

    let def_prop_cb = |scope: &mut v8::PinScope<'_, '_>,
                       args: v8::FunctionCallbackArguments<'_>,
                       rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let Some(target) = as_obj(args.get(0)) else {
                rv.set_bool(false);
                return;
            };
            let prop = args.get(1);
            let desc = args.get(2);
            let Some(oc) = prop_obj(sc, sc.get_current_context().global(sc), "Object") else {
                rv.set_bool(false);
                return;
            };
            let ok = crate::webidl::core::value_families::call_method(
                sc,
                oc,
                "defineProperty",
                &[target.into(), prop, desc],
            )
            .is_some();
            rv.set_bool(ok);
        });
    };

    let del_prop_cb = |scope: &mut v8::PinScope<'_, '_>,
                       args: v8::FunctionCallbackArguments<'_>,
                       rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let Some(target) = as_obj(args.get(0)) else {
                rv.set_bool(false);
                return;
            };
            let prop = args.get(1);
            let ok = target.delete(sc, prop).unwrap_or(false);
            rv.set_bool(ok);
        });
    };

    let own_keys_cb = |scope: &mut v8::PinScope<'_, '_>,
                       args: v8::FunctionCallbackArguments<'_>,
                       rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let Some(bk) = as_obj(args.data()) else {
                rv.set(v8::Array::new(sc, 0).into());
                return;
            };
            let out = v8::Array::new(sc, 0);
            let seen = v8::Set::new(sc);
            let mut idx = 0u32;
            let make_kargs = || {
                v8::GetPropertyNamesArgsBuilder::new()
                    .mode(v8::KeyCollectionMode::OwnOnly)
                    .property_filter(v8::PropertyFilter::ALL_PROPERTIES)
                    .build()
            };
            if let Some(target) = as_obj(args.get(0))
                && let Some(tnames) = target.get_own_property_names(sc, make_kargs())
            {
                let tn = tnames.length().min(256);
                for i in 0..tn {
                    let Some(k) = tnames.get_index(sc, i) else {
                        continue;
                    };
                    if seen.has(sc, k) == Some(true) {
                        continue;
                    }
                    let _ = seen.add(sc, k);
                    let _ = out.set_index(sc, idx, k);
                    idx += 1;
                }
            }
            if let Some(names) = bk.get_own_property_names(sc, make_kargs()) {
                let n = names.length().min(256);
                for i in 0..n {
                    let Some(k) = names.get_index(sc, i) else {
                        continue;
                    };
                    if seen.has(sc, k) == Some(true) {
                        continue;
                    }
                    if k.is_string() {
                        let ks = k.to_rust_string_lossy(sc);
                        if is_blocked_xo_window_prop(&ks) || is_object_proto_prop(&ks) {
                            continue;
                        }
                    }
                    let _ = seen.add(sc, k);
                    let _ = out.set_index(sc, idx, k);
                    idx += 1;
                }
            }
            rv.set(out.into());
        });
    };

    let gopd_cb = |scope: &mut v8::PinScope<'_, '_>,
                   args: v8::FunctionCallbackArguments<'_>,
                   rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
                rv.set_undefined();
                return;
            };
            let Some(bk) = cfg.get_index(sc, 0).and_then(as_obj) else {
                rv.set_undefined();
                return;
            };
            let bind_methods = cfg.get_index(sc, 3).is_none_or(|v| v.boolean_value(sc));
            let fn_cache = cfg
                .get_index(sc, 5)
                .and_then(|v| Local::<v8::Map>::try_from(v).ok());
            let prop = args.get(1);
            let prop_str_opt = prop.is_string().then(|| prop.to_rust_string_lossy(sc));
            let key_name = prop_to_name(sc, prop);
            if let Some(target) = as_obj(args.get(0))
                && target.has_own_property(sc, key_name) == Some(true)
                && let Some(oc) = prop_obj(sc, sc.get_current_context().global(sc), "Object")
            {
                rv_opt(
                    &mut rv,
                    crate::webidl::core::value_families::call_method(
                        sc,
                        oc,
                        "getOwnPropertyDescriptor",
                        &[target.into(), prop],
                    ),
                );
                return;
            }
            if let Some(ref ks) = prop_str_opt
                && (is_blocked_xo_window_prop(ks) || is_object_proto_prop(ks))
            {
                rv.set_undefined();
                return;
            }
            if bk.has_own_property(sc, key_name) != Some(true) {
                rv.set_undefined();
                return;
            }
            // Preserve accessor descriptors (e.g. `Tool.prototype` getters)
            // without invoking getters against `bk` (which would throw
            // `Illegal invocation`), wrapping `get`/`set` via `cb_xo_fn_forward`
            // so caller's `this` is preserved, with cached names and
            // `ConstructorBehavior::Throw`.
            if let Some(oc) = prop_obj(sc, sc.get_current_context().global(sc), "Object")
                && let Some(raw_desc) = crate::webidl::core::value_families::call_method(
                    sc,
                    oc,
                    "getOwnPropertyDescriptor",
                    &[bk.into(), prop],
                )
                .and_then(as_obj)
            {
                let vk = v8_str(sc, "value");
                let has_val = raw_desc.has_own_property(sc, vk.into()) == Some(true);
                let get_v = crate::webidl::fetch::blob_form::get_prop(sc, raw_desc, "get");
                let set_v = crate::webidl::fetch::blob_form::get_prop(sc, raw_desc, "set");
                if !has_val
                    && (get_v.is_some_and(|v| !v.is_undefined())
                        || set_v.is_some_and(|v| !v.is_undefined()))
                {
                    let desc = v8::Object::new(sc);
                    let tr = v8::Boolean::new(sc, true);
                    let enum_b =
                        crate::webidl::fetch::blob_form::get_prop(sc, raw_desc, "enumerable")
                            .is_none_or(|v| v.boolean_value(sc));
                    crate::webidl::fetch::blob_form::set_prop(sc, desc, "configurable", tr.into());
                    crate::webidl::fetch::blob_form::set_prop(
                        sc,
                        desc,
                        "enumerable",
                        v8::Boolean::new(sc, enum_b).into(),
                    );
                    fn wrap_xo_acc<'s>(
                        sc2: &mut v8::PinScope<'s, '_>,
                        cache: Option<Local<'_, v8::Map>>,
                        fv: Option<Local<'s, v8::Value>>,
                        arity: i32,
                        prefix: &str,
                        prop_name: Option<&str>,
                    ) -> Local<'s, v8::Value> {
                        if let Some(f) = fv.and_then(as_fn) {
                            if let Some(cm) = cache
                                && let Some(hit) = cm.get(sc2, f.into()).filter(|v| v.is_function())
                            {
                                return hit;
                            }
                            if let Some(wf) = v8::Function::builder(cb_xo_fn_forward)
                                .data(f.into())
                                .length(arity)
                                .constructor_behavior(v8::ConstructorBehavior::Throw)
                                .build(sc2)
                            {
                                let sn = super::iframe_xo_wrap::safe_fn_name(sc2, f);
                                if sn.length() > 0 {
                                    wf.set_name(sn);
                                } else if let Some(pn) = prop_name {
                                    let fb = format!("{prefix} {pn}");
                                    wf.set_name(v8_str(sc2, &fb));
                                }
                                mark_native_direct(sc2, wf.into(), None);
                                if let Some(cm) = cache {
                                    let _ = cm.set(sc2, f.into(), wf.into());
                                }
                                wf.into()
                            } else {
                                v8::undefined(sc2).into()
                            }
                        } else {
                            v8::undefined(sc2).into()
                        }
                    }
                    let wg = wrap_xo_acc(sc, fn_cache, get_v, 0, "get", prop_str_opt.as_deref());
                    let ws = wrap_xo_acc(sc, fn_cache, set_v, 1, "set", prop_str_opt.as_deref());
                    crate::webidl::fetch::blob_form::set_prop(sc, desc, "get", wg);
                    crate::webidl::fetch::blob_form::set_prop(sc, desc, "set", ws);
                    rv.set(desc.into());
                    return;
                }
            }
            let desc = v8::Object::new(sc);
            let tr = v8::Boolean::new(sc, true);
            crate::webidl::fetch::blob_form::set_prop(sc, desc, "configurable", tr.into());
            crate::webidl::fetch::blob_form::set_prop(sc, desc, "enumerable", tr.into());
            if let Some(val) = bk.get(sc, prop) {
                let wrapped = if is_typeof_fn(sc, val)
                    && let Some(f) = as_fn(val)
                {
                    wrap_xo_cached_method(
                        sc,
                        fn_cache,
                        bk,
                        f,
                        bind_methods,
                        prop_str_opt.as_deref(),
                    )
                    .map(Into::into)
                    .unwrap_or(val)
                } else {
                    val
                };
                crate::webidl::fetch::blob_form::set_prop(sc, desc, "value", wrapped);
                crate::webidl::fetch::blob_form::set_prop(sc, desc, "writable", tr.into());
            }
            rv.set(desc.into());
        });
    };

    let handler = v8::Object::new(cscope);
    if let Some(f) = v8::Function::builder(cb_xo_obj_proxy_get)
        .data(cfg.into())
        .length(3)
        .build(cscope)
    {
        let k = v8_str(cscope, "get");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    if let Some(f) = v8::Function::builder(cb_xo_bridge_has)
        .data(cfg.into())
        .length(2)
        .build(cscope)
    {
        let k = v8_str(cscope, "has");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    if let Some(f) = v8::Function::builder(set_cb)
        .data(cfg.into())
        .length(4)
        .build(cscope)
    {
        let k = v8_str(cscope, "set");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    if let Some(f) = v8::Function::builder(def_prop_cb).length(3).build(cscope) {
        let k = v8_str(cscope, "defineProperty");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    if let Some(f) = v8::Function::builder(del_prop_cb).length(2).build(cscope) {
        let k = v8_str(cscope, "deleteProperty");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    if let Some(f) = v8::Function::builder(own_keys_cb)
        .data(backing.into())
        .length(1)
        .build(cscope)
    {
        let k = v8_str(cscope, "ownKeys");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    if let Some(f) = v8::Function::builder(gopd_cb)
        .data(cfg.into())
        .length(2)
        .build(cscope)
    {
        let k = v8_str(cscope, "getOwnPropertyDescriptor");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    if let Some(f) = v8::Function::builder(cb_xo_bridge_get_proto)
        .data(eff_proto)
        .length(1)
        .build(cscope)
    {
        let k = v8_str(cscope, "getPrototypeOf");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    if let Some(f) = v8::Function::builder(cb_xo_bridge_set_proto_false)
        .length(2)
        .build(cscope)
    {
        let k = v8_str(cscope, "setPrototypeOf");
        let _ = handler.set(cscope, k.into(), f.into());
    }
    crate::webidl::core::dispatch::mark_membrane_proxy_handler(cscope, handler, backing);
    let proxy = v8::Proxy::new(cscope, target, handler)?;
    cfg.set_index(cscope, 4, proxy.into());
    Some(proxy)
}

pub(super) fn build_xo_child_num_mirror<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    raw_src: Local<'_, v8::Object>,
    keys: &[&str],
) -> Local<'s, v8::Object> {
    let dst = v8::Object::new(cscope);
    let undef: Local<v8::Value> = v8::undefined(cscope).into();
    let get_num_cb = |scope: &mut v8::PinScope<'_, '_>,
                      args: v8::FunctionCallbackArguments<'_>,
                      rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
                rv.set_double(0.0);
                return;
            };
            let (Some(src), Some(key)) = (
                pair.get_index(sc, 0).and_then(as_obj),
                pair.get_index(sc, 1),
            ) else {
                rv.set_double(0.0);
                return;
            };
            let n = src
                .get(sc, key)
                .and_then(|v| v.number_value(sc))
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            rv.set_double(n);
        });
    };
    for &k in keys {
        let kv = v8_str(cscope, k);
        let pair = v8::Array::new(cscope, 2);
        pair.set_index(cscope, 0, raw_src.into());
        pair.set_index(cscope, 1, kv.into());
        if let Some(gf) = v8::Function::builder(get_num_cb)
            .data(pair.into())
            .length(0)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(cscope)
        {
            let gname = format!("get {k}");
            gf.set_name(v8_str(cscope, &gname));
            mark_native_direct(cscope, gf.into(), None);
            let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), undef);
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let _ = dst.define_property(cscope, kv.into(), &desc);
        }
    }
    let keys_arr = v8::Array::new(cscope, keys.len() as i32);
    for (i, &k) in keys.iter().enumerate() {
        let kv = v8_str(cscope, k);
        keys_arr.set_index(cscope, i as u32, kv.into());
    }
    let tj_data = v8::Array::new(cscope, 2);
    tj_data.set_index(cscope, 0, raw_src.into());
    tj_data.set_index(cscope, 1, keys_arr.into());
    let to_json_cb = |scope: &mut v8::PinScope<'_, '_>,
                      args: v8::FunctionCallbackArguments<'_>,
                      rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let out = v8::Object::new(sc);
            if let Ok(pair) = Local::<v8::Array>::try_from(args.data())
                && let (Some(src), Some(ks)) = (
                    pair.get_index(sc, 0).and_then(as_obj),
                    pair.get_index(sc, 1)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
                )
            {
                for i in 0..ks.length() {
                    let Some(kv) = ks.get_index(sc, i) else {
                        continue;
                    };
                    let n = src
                        .get(sc, kv)
                        .and_then(|v| v.number_value(sc))
                        .filter(|v| v.is_finite())
                        .unwrap_or(0.0);
                    let nv = v8::Number::new(sc, n);
                    let _ = out.set(sc, kv, nv.into());
                }
            }
            rv.set(out.into());
        });
    };
    if let Some(tj) = v8::Function::builder(to_json_cb)
        .data(tj_data.into())
        .length(0)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(cscope)
    {
        let k = v8_str(cscope, "toJSON");
        tj.set_name(k);
        mark_native_direct(cscope, tj.into(), None);
        let _ = dst.define_own_property(cscope, k.into(), tj.into(), PropertyAttribute::DONT_ENUM);
    }
    dst
}
