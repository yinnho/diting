//! Cross-origin and opaque-sandboxed `<iframe>` child-realm isolation.
//!
//! Severs prototype-chain paths from a cross-origin or sandboxed child
//! `v8::Context` back to the parent realm (`_IframeWindow.prototype ->
//! Window.prototype -> EventTarget.prototype -> parent Object.prototype`),
//! wraps forwarded functions/constructors and `location`/`history` in
//! child-realm proxies, and backs child `crypto.{getRandomValues,randomUUID}`
//! with OS cryptographic entropy (`getrandom::fill`).

use v8::{self, Local, PropertyAttribute};

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_fn, as_obj, priv_get_obj, priv_set, prop_i32, prop_obj, prop_u32,
};
use crate::webidl::fetch::blob_form::v8_str;

const PRIV_XO_FN_CACHE: &[u8] = b"diting#xoFnCache";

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
        if args.is_construct_call() {
            if let Some(inst) = orig.new_instance(sc, &fwd) {
                rv.set(inst.into());
            }
        } else {
            rv_opt(&mut rv, orig.call(sc, args.this().into(), &fwd));
        }
    });
}

fn cb_xo_fn_has_instance(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
        let Some(orig) = as_obj(args.data()) else {
            rv.set_bool(false);
            return;
        };
        let ok = args.get(0).instance_of(sc, orig).unwrap_or(false);
        rv.set_bool(ok);
    });
}

fn wrap_fn_for_xo_child<'s>(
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
    let len = prop_i32(cscope, orig.into(), "length").unwrap_or(0);
    let Some(wrapper) = v8::Function::builder(cb_xo_fn_forward)
        .data(orig.into())
        .length(len)
        .build(cscope)
    else {
        return v8::undefined(cscope).into();
    };
    if let Some(name_s) = crate::webidl::fetch::blob_form::get_prop(cscope, orig.into(), "name")
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
    {
        wrapper.set_name(name_s);
    }
    if let Some(has_inst) = v8::Function::builder(cb_xo_fn_has_instance)
        .data(orig.into())
        .length(1)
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
    // Mirror static constants, static methods, and an isolated `.prototype`
    // proxy so WebIDL constructors (`URL.createObjectURL`, `Response.json`,
    // `Tool.prototype`, `XMLHttpRequest.DONE`, etc.) stay usable inside
    // cross-origin / sandboxed iframes without leaking parent `Object.prototype`
    // or parent `Function`.
    if let Some(orig_proto) = prop_obj(cscope, orig.into(), "prototype")
        && let Some(proto_proxy) = build_xo_proto_proxy(cscope, orig_proto)
    {
        let pk = v8_str(cscope, "prototype");
        // Fresh JS functions already have a non-configurable (`DONT_DELETE`)
        // writable `.prototype` slot; assign first and then freeze
        // writability while preserving `configurable: false` so V8 accepts
        // the descriptor update.
        let _ = wrapper.set(cscope, pk.into(), proto_proxy.into());
        let mut pdesc = v8::PropertyDescriptor::new_from_value_writable(proto_proxy.into(), false);
        pdesc.set_enumerable(false);
        pdesc.set_configurable(false);
        let _ = wrapper.define_property(cscope, pk.into(), &pdesc);
    }
    if let Some(names) = orig.get_own_property_names(cscope, Default::default()) {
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
                        .build(cscope)
                    {
                        if let Some(sn) =
                            crate::webidl::fetch::blob_form::get_prop(cscope, sf.into(), "name")
                                .and_then(|v| Local::<v8::String>::try_from(v).ok())
                        {
                            bound.set_name(sn);
                        }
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
    let _ = cache.set(cscope, orig.into(), wrapper.into());
    wrapper.into()
}

#[inline]
fn is_typeof_fn(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> bool {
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
        }
        if let Some(val) = win.get(sc, prop) {
            if is_typeof_fn(sc, val)
                && let Some(f) = as_fn(val)
            {
                rv.set(wrap_fn_for_xo_child(sc, target, f));
                return;
            }
            rv.set(val);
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

fn cb_xo_bound_method_forward(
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
        rv_opt(&mut rv, orig.call(sc, recv, &fwd));
    });
}

fn wrap_xo_proto_method<'s>(
    sc: &mut v8::PinScope<'s, '_>,
    f: Local<'s, v8::Function>,
) -> Option<Local<'s, v8::Function>> {
    let len = prop_i32(sc, f.into(), "length").unwrap_or(0);
    let wrapped = v8::Function::builder(cb_xo_fn_forward)
        .data(f.into())
        .length(len)
        .build(sc)?;
    if let Some(sn) = crate::webidl::fetch::blob_form::get_prop(sc, f.into(), "name")
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
    {
        wrapped.set_name(sn);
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
        let prop = args.get(1);
        let key_name = prop_to_name(sc, prop);
        if let Some(target) = as_obj(args.get(0))
            && target.has_own_property(sc, key_name) == Some(true)
        {
            rv_opt(&mut rv, target.get(sc, prop));
            return;
        }
        if prop.is_string() {
            let name = prop.to_rust_string_lossy(sc);
            if is_object_proto_prop(&name) && name != "toString" {
                rv_opt(&mut rv, obj_proto.get(sc, prop));
                return;
            }
            if is_blocked_xo_window_prop(&name) {
                rv.set_undefined();
                return;
            }
        }
        let receiver = args.get(2);
        let self_proxy = cfg.get_index(sc, 4);
        let val_opt = if !bind_methods
            && receiver.is_object()
            && !self_proxy.is_some_and(|p| receiver.strict_equals(p))
            && let Some(refl) = prop_obj(sc, sc.get_current_context().global(sc), "Reflect")
        {
            crate::webidl::core::value_families::call_method(
                sc,
                refl,
                "get",
                &[backing.into(), prop, receiver],
            )
        } else {
            backing.get(sc, prop)
        };
        if let Some(val) = val_opt {
            if is_typeof_fn(sc, val)
                && let Some(f) = as_fn(val)
            {
                if bind_methods {
                    let pair = v8::Array::new(sc, 2);
                    pair.set_index(sc, 0, f.into());
                    pair.set_index(sc, 1, backing.into());
                    let len = prop_i32(sc, f.into(), "length").unwrap_or(0);
                    if let Some(bound) = v8::Function::builder(cb_xo_bound_method_forward)
                        .data(pair.into())
                        .length(len)
                        .build(sc)
                    {
                        rv.set(bound.into());
                        return;
                    }
                } else if let Some(fwd) = wrap_xo_proto_method(sc, f) {
                    rv.set(fwd.into());
                    return;
                }
            }
            rv.set(val);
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

fn build_xo_obj_proxy<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    backing: Local<'_, v8::Object>,
    forwarded_setters: &[&str],
) -> Option<Local<'s, v8::Proxy>> {
    build_xo_obj_proxy_inner(cscope, backing, forwarded_setters, true)
}

fn build_xo_proto_proxy<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    backing: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Proxy>> {
    build_xo_obj_proxy_inner(cscope, backing, &[], false)
}

fn build_xo_obj_proxy_inner<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    backing: Local<'_, v8::Object>,
    forwarded_setters: &[&str],
    bind_methods: bool,
) -> Option<Local<'s, v8::Proxy>> {
    let target = v8::Object::new(cscope);
    let obj_proto = target.get_prototype(cscope)?;
    let obj_proto_o = as_obj(obj_proto)?;
    let fwd_set = v8::Set::new(cscope);
    for &name in forwarded_setters {
        let k = v8_str(cscope, name);
        let _ = fwd_set.add(cscope, k.into());
    }
    let cfg = v8::Array::new(cscope, 5);
    cfg.set_index(cscope, 0, backing.into());
    cfg.set_index(cscope, 1, obj_proto_o.into());
    cfg.set_index(cscope, 2, fwd_set.into());
    cfg.set_index(cscope, 3, v8::Boolean::new(cscope, bind_methods).into());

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
            let prop = args.get(1);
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
            if prop.is_string() {
                let ks = prop.to_rust_string_lossy(sc);
                if is_blocked_xo_window_prop(&ks) || is_object_proto_prop(&ks) {
                    rv.set_undefined();
                    return;
                }
            }
            if bk.has_own_property(sc, key_name) != Some(true) {
                rv.set_undefined();
                return;
            }
            // Preserve accessor descriptors (e.g. `Tool.prototype` getters)
            // without invoking getters against `bk` (which would throw
            // `Illegal invocation`), wrapping `get`/`set` via `cb_xo_fn_forward`
            // so caller's `this` is preserved.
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
                        fv: Option<Local<'s, v8::Value>>,
                        arity: i32,
                    ) -> Local<'s, v8::Value> {
                        if let Some(f) = fv.and_then(as_fn) {
                            v8::Function::builder(cb_xo_fn_forward)
                                .data(f.into())
                                .length(arity)
                                .build(sc2)
                                .map(Into::into)
                                .unwrap_or_else(|| v8::undefined(sc2).into())
                        } else {
                            v8::undefined(sc2).into()
                        }
                    }
                    let wg = wrap_xo_acc(sc, get_v, 0);
                    let ws = wrap_xo_acc(sc, set_v, 1);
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
                let wrapped = if is_typeof_fn(sc, val) {
                    if let Some(f) = as_fn(val) {
                        if bind_methods {
                            let pair = v8::Array::new(sc, 2);
                            pair.set_index(sc, 0, f.into());
                            pair.set_index(sc, 1, bk.into());
                            let len = prop_i32(sc, f.into(), "length").unwrap_or(0);
                            v8::Function::builder(cb_xo_bound_method_forward)
                                .data(pair.into())
                                .length(len)
                                .build(sc)
                                .map(Into::into)
                                .unwrap_or(val)
                        } else {
                            wrap_xo_proto_method(sc, f).map(Into::into).unwrap_or(val)
                        }
                    } else {
                        val
                    }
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
        .data(obj_proto)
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

fn build_xo_child_num_mirror<'s>(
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
            .build(cscope)
        {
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
        .build(cscope)
    {
        let k = v8_str(cscope, "toJSON");
        let _ = dst.define_own_property(cscope, k.into(), tj.into(), PropertyAttribute::DONT_ENUM);
    }
    dst
}

/// Install fresh child-realm `navigator`, `screen`, `console`, `crypto`,
/// `performance`, `location`, and `history` objects on a cross-origin/sandboxed
/// iframe's `child_proxy`. Every object and function created here belongs to
/// `cscope`, severing `*.constructor.constructor` paths back to the parent realm.
pub(super) fn install_isolated_child_globals(
    cscope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    child_proxy: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    is_sb_opaque: bool,
) {
    let copy_prim = |sc: &mut v8::PinScope<'_, '_>,
                     src: Local<'_, v8::Object>,
                     dst: Local<'_, v8::Object>,
                     key: &str| {
        if let Some(v) = crate::webidl::fetch::blob_form::get_prop(sc, src, key)
            && (v.is_string() || v.is_number() || v.is_boolean() || v.is_null())
        {
            let k = v8_str(sc, key);
            let _ = dst.set(sc, k.into(), v);
        }
    };

    // Child-realm `navigator`
    let nav = v8::Object::new(cscope);
    if let Some(top_nav) = prop_obj(cscope, top_global, "navigator") {
        for k in [
            "userAgent",
            "appName",
            "appVersion",
            "appCodeName",
            "platform",
            "vendor",
            "product",
            "language",
            "cookieEnabled",
            "onLine",
            "hardwareConcurrency",
            "deviceMemory",
            "pdfViewerEnabled",
            "maxTouchPoints",
            "webdriver",
        ] {
            copy_prim(cscope, top_nav, nav, k);
        }
        let langs = v8::Array::new(cscope, 0);
        if let Some(src_langs) = prop_obj(cscope, top_nav, "languages") {
            let n = prop_u32(cscope, src_langs, "length").unwrap_or(0).min(16);
            for i in 0..n {
                if let Some(v) = src_langs.get_index(cscope, i).filter(|v| v.is_string()) {
                    let _ = langs.set_index(cscope, i, v);
                }
            }
        }
        let lk = v8_str(cscope, "languages");
        let _ = nav.set(cscope, lk.into(), langs.into());
        // Mirror WebIDL sub-APIs (e.g. `modelContext`, `permissions`, `sendBeacon`,
        // `serviceWorker`, `clipboard`, `userActivation`, `locks`, `storage`)
        // through isolated child-realm proxies/bound forwarders.
        let nav_src = prop_obj(cscope, win, "navigator").unwrap_or(top_nav);
        for k in [
            "modelContext",
            "permissions",
            "serviceWorker",
            "clipboard",
            "userActivation",
            "locks",
            "storage",
            "credentials",
            "mediaDevices",
            "userAgentData",
            "wakeLock",
            "scheduling",
        ] {
            if let Some(sub) = prop_obj(cscope, nav_src, k)
                && let Some(sub_p) = build_xo_obj_proxy(cscope, sub, &[])
            {
                let sk = v8_str(cscope, k);
                let _ = nav.set(cscope, sk.into(), sub_p.into());
            }
        }
        for m in ["sendBeacon", "vibrate"] {
            if let Some(mf) =
                crate::webidl::fetch::blob_form::get_prop(cscope, nav_src, m).and_then(as_fn)
            {
                let pair = v8::Array::new(cscope, 2);
                pair.set_index(cscope, 0, mf.into());
                pair.set_index(cscope, 1, nav_src.into());
                let len = prop_i32(cscope, mf.into(), "length").unwrap_or(0);
                if let Some(bf) = v8::Function::builder(cb_xo_bound_method_forward)
                    .data(pair.into())
                    .length(len)
                    .build(cscope)
                {
                    let mk = v8_str(cscope, m);
                    let _ = nav.set(cscope, mk.into(), bf.into());
                }
            }
        }
    }
    let nk = v8_str(cscope, "navigator");
    let _ = child_proxy.define_own_property(cscope, nk.into(), nav.into(), PropertyAttribute::NONE);

    // Child-realm `screen`
    let scr = v8::Object::new(cscope);
    if let Some(top_scr) = prop_obj(cscope, top_global, "screen") {
        for k in [
            "width",
            "height",
            "availWidth",
            "availHeight",
            "availLeft",
            "availTop",
            "colorDepth",
            "pixelDepth",
        ] {
            copy_prim(cscope, top_scr, scr, k);
        }
    }
    let sk = v8_str(cscope, "screen");
    let _ = child_proxy.define_own_property(cscope, sk.into(), scr.into(), PropertyAttribute::NONE);

    // Child-realm `console`
    let con = v8::Object::new(cscope);
    let noop_cb = |scope: &mut v8::PinScope<'_, '_>,
                   args: v8::FunctionCallbackArguments<'_>,
                   rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_, _, mut rv| {
            rv.set_undefined();
        });
    };
    for m in [
        "log", "warn", "error", "debug", "info", "trace", "dir", "clear",
    ] {
        if let Some(f) = v8::Function::new(cscope, noop_cb) {
            let mk = v8_str(cscope, m);
            let _ = con.set(cscope, mk.into(), f.into());
        }
    }
    let ck = v8_str(cscope, "console");
    let _ = child_proxy.define_own_property(cscope, ck.into(), con.into(), PropertyAttribute::NONE);

    // Child-realm `performance` with 100us quantized monotonic `now()` (non-COI
    // cross-origin frame posture) plus isolated proxies for timing methods.
    let perf = v8::Object::new(cscope);
    let raw_perf = crate::webidl::iframe::iframe_runner::iframe_backing_perf(cscope, win)
        .or_else(|| prop_obj(cscope, top_global, "performance"));
    let perf_to = raw_perf
        .and_then(|rp| {
            crate::webidl::fetch::blob_form::get_prop(cscope, rp, "timeOrigin")
                .and_then(|v| v.number_value(cscope))
                .filter(|n| n.is_finite() && *n > 0.0)
        })
        .unwrap_or_else(crate::webidl::perf::perf_api::clock_ms_now);
    let perf_state = v8::Array::new(cscope, 2);
    perf_state.set_index(cscope, 0, v8::Number::new(cscope, perf_to).into());
    perf_state.set_index(cscope, 1, v8::Number::new(cscope, 0.0).into());
    let now_cb = |scope: &mut v8::PinScope<'_, '_>,
                  args: v8::FunctionCallbackArguments<'_>,
                  rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
                rv.set(v8::Number::new(sc, 0.0).into());
                return;
            };
            let to = st
                .get_index(sc, 0)
                .and_then(|v| v.number_value(sc))
                .unwrap_or(0.0);
            let last = st
                .get_index(sc, 1)
                .and_then(|v| v.number_value(sc))
                .unwrap_or(0.0);
            let mut ms = crate::webidl::perf::perf_api::coarsen_elapsed_ms(
                crate::webidl::perf::perf_api::raw_epoch_ms_now() - to,
                false,
            );
            if ms < last {
                ms = last;
            }
            let mv = v8::Number::new(sc, ms);
            let _ = st.set_index(sc, 1, mv.into());
            rv.set(mv.into());
        });
    };
    if let Some(f) = v8::Function::builder(now_cb)
        .data(perf_state.into())
        .length(0)
        .build(cscope)
    {
        let k = v8_str(cscope, "now");
        let _ = perf.set(cscope, k.into(), f.into());
    }
    let tok = v8_str(cscope, "timeOrigin");
    let _ = perf.set(cscope, tok.into(), v8::Number::new(cscope, perf_to).into());
    if let Some(raw_perf) = raw_perf {
        crate::webidl::core::v8_util::priv_set(cscope, perf, b"diting#rawPerf", raw_perf.into());
        if let Some(raw_timing) = prop_obj(cscope, raw_perf, "timing") {
            let child_timing = build_xo_child_num_mirror(
                cscope,
                raw_timing,
                &crate::webidl::perf::perf_entries::RESERVED_TIMING_ATTRS,
            );
            let tk = v8_str(cscope, "timing");
            let _ = perf.set(cscope, tk.into(), child_timing.into());
        }
        if let Some(raw_nav) = prop_obj(cscope, raw_perf, "navigation") {
            let child_nav = build_xo_child_num_mirror(cscope, raw_nav, &["type", "redirectCount"]);
            let nk = v8_str(cscope, "navigation");
            let _ = perf.set(cscope, nk.into(), child_nav.into());
        }
        for m in [
            "getEntries",
            "getEntriesByType",
            "getEntriesByName",
            "mark",
            "measure",
            "clearMarks",
            "clearMeasures",
            "clearResourceTimings",
            "setResourceTimingBufferSize",
            "toJSON",
        ] {
            if let Some(mf) =
                crate::webidl::fetch::blob_form::get_prop(cscope, raw_perf, m).and_then(as_fn)
            {
                let pair = v8::Array::new(cscope, 2);
                pair.set_index(cscope, 0, mf.into());
                pair.set_index(cscope, 1, raw_perf.into());
                let len = prop_i32(cscope, mf.into(), "length").unwrap_or(0);
                if let Some(bf) = v8::Function::builder(cb_xo_bound_method_forward)
                    .data(pair.into())
                    .length(len)
                    .build(cscope)
                {
                    let mk = v8_str(cscope, m);
                    let _ = perf.set(cscope, mk.into(), bf.into());
                }
            }
        }
    }
    let pk = v8_str(cscope, "performance");
    let _ =
        child_proxy.define_own_property(cscope, pk.into(), perf.into(), PropertyAttribute::NONE);

    // Child-realm `crypto` backed by OS CSPRNG (`getrandom::fill`) with spec
    // `TypeError`, `TypeMismatchError`, and `QuotaExceededError` validation.
    let cry = v8::Object::new(cscope);
    let grv_cb = |scope: &mut v8::PinScope<'_, '_>,
                  args: v8::FunctionCallbackArguments<'_>,
                  rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            if args.length() < 1 {
                let msg = v8_str(
                    sc,
                    "Failed to execute 'getRandomValues' on 'Crypto': 1 argument required, but only 0 present.",
                );
                let err = v8::Exception::type_error(sc, msg);
                sc.throw_exception(err);
                return;
            }
            let v = args.get(0);
            let is_int_typed = v.is_array_buffer_view()
                && !v.is_data_view()
                && !v.is_float32_array()
                && !v.is_float64_array()
                && !v.is_float16_array();
            if !is_int_typed {
                crate::webidl::core::convert::throw_dom_exception(
                    sc,
                    "The provided ArrayBufferView is not an integer-typed array",
                    "TypeMismatchError",
                );
                return;
            }
            let Ok(ta) = Local::<v8::ArrayBufferView>::try_from(v) else {
                return;
            };
            let len = ta.byte_length();
            if len > 65536 {
                crate::webidl::core::convert::throw_dom_exception(
                    sc,
                    "The requested length exceeds 65536 bytes",
                    "QuotaExceededError",
                );
                return;
            }
            let mut buf = vec![0u8; len];
            if getrandom::fill(&mut buf).is_err() {
                crate::webidl::core::convert::throw_dom_exception(
                    sc,
                    "Failed to obtain OS cryptographic entropy",
                    "OperationError",
                );
                return;
            }
            let off = ta.byte_offset();
            if let Some(ab) = ta.buffer(sc) {
                let store = ab.get_backing_store();
                for (i, byte) in buf.iter().enumerate() {
                    if let Some(cell) = store.get(off + i) {
                        cell.set(*byte);
                    }
                }
            }
            rv.set(v);
        });
    };
    if let Some(f) = v8::Function::new(cscope, grv_cb) {
        let k = v8_str(cscope, "getRandomValues");
        let _ = cry.set(cscope, k.into(), f.into());
    }
    let uuid_cb = |scope: &mut v8::PinScope<'_, '_>,
                   args: v8::FunctionCallbackArguments<'_>,
                   rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, _args, mut rv| {
            let mut b = [0u8; 16];
            if getrandom::fill(&mut b).is_err() {
                crate::webidl::core::convert::throw_dom_exception(
                    sc,
                    "Failed to obtain OS cryptographic entropy",
                    "OperationError",
                );
                return;
            }
            b[6] = (b[6] & 0x0f) | 0x40;
            b[8] = (b[8] & 0x3f) | 0x80;
            let uuid = format!(
                "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                b[0],
                b[1],
                b[2],
                b[3],
                b[4],
                b[5],
                b[6],
                b[7],
                b[8],
                b[9],
                b[10],
                b[11],
                b[12],
                b[13],
                b[14],
                b[15]
            );
            rv.set(v8_str(sc, &uuid).into());
        });
    };
    if let Some(f) = v8::Function::new(cscope, uuid_cb) {
        let k = v8_str(cscope, "randomUUID");
        let _ = cry.set(cscope, k.into(), f.into());
    }
    if let Some(top_cry) = prop_obj(cscope, top_global, "crypto")
        && let Some(subtle) = prop_obj(cscope, top_cry, "subtle")
        && let Some(sp) = build_xo_obj_proxy(cscope, subtle, &[])
    {
        let sk = v8_str(cscope, "subtle");
        let _ = cry.set(cscope, sk.into(), sp.into());
    }
    let crk = v8_str(cscope, "crypto");
    let _ =
        child_proxy.define_own_property(cscope, crk.into(), cry.into(), PropertyAttribute::NONE);

    // Child-realm `history` wrapper (severing parent Object.prototype).
    if let Some(raw_hist) = prop_obj(cscope, win, "history")
        && let Some(hist_proxy) = build_xo_obj_proxy(cscope, raw_hist, &["scrollRestoration"])
    {
        let hk = v8_str(cscope, "history");
        let _ = child_proxy.define_own_property(
            cscope,
            hk.into(),
            hist_proxy.into(),
            PropertyAttribute::NONE,
        );
    }

    // Child-realm `location` accessor (wrapping backing `Location` in a child
    // proxy while preserving `[PutForwards=href]` on `location = url`).
    if let Some(raw_loc) = prop_obj(cscope, win, "location")
        && let Some(loc_proxy) = build_xo_obj_proxy(
            cscope,
            raw_loc,
            &[
                "href", "hash", "search", "pathname", "protocol", "host", "hostname", "port",
            ],
        )
    {
        let loc_get_cb = |scope: &mut v8::PinScope<'_, '_>,
                          args: v8::FunctionCallbackArguments<'_>,
                          rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_sc, args, mut rv| {
                rv.set(args.data());
            });
        };
        let loc_set_cb = |scope: &mut v8::PinScope<'_, '_>,
                          args: v8::FunctionCallbackArguments<'_>,
                          rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, _| {
                if let Some(bk) = as_obj(args.data()) {
                    crate::webidl::fetch::blob_form::set_prop(sc, bk, "href", args.get(0));
                }
            });
        };
        if let (Some(oc), Some(gf), Some(sf)) = (
            prop_obj(cscope, child_proxy, "Object"),
            v8::Function::builder(loc_get_cb)
                .data(loc_proxy.into())
                .length(0)
                .build(cscope),
            v8::Function::builder(loc_set_cb)
                .data(raw_loc.into())
                .length(1)
                .build(cscope),
        ) {
            let desc = v8::Object::new(cscope);
            let tr = v8::Boolean::new(cscope, true);
            crate::webidl::fetch::blob_form::set_prop(cscope, desc, "get", gf.into());
            crate::webidl::fetch::blob_form::set_prop(cscope, desc, "set", sf.into());
            crate::webidl::fetch::blob_form::set_prop(cscope, desc, "enumerable", tr.into());
            crate::webidl::fetch::blob_form::set_prop(cscope, desc, "configurable", tr.into());
            let lk = v8_str(cscope, "location");
            let _ = crate::webidl::core::value_families::call_method(
                cscope,
                oc,
                "defineProperty",
                &[child_proxy.into(), lk.into(), desc.into()],
            );
        }
    }

    if is_sb_opaque {
        let opaque_idb =
            crate::webidl::worker::worker_net::make_opaque_indexed_db(cscope, top_global, None);
        let ik = v8_str(cscope, "indexedDB");
        let _ = child_proxy.define_own_property(
            cscope,
            ik.into(),
            opaque_idb.into(),
            PropertyAttribute::NONE,
        );
        let _ = win.define_own_property(
            cscope,
            ik.into(),
            opaque_idb.into(),
            PropertyAttribute::NONE,
        );
    } else if let Some(win_idb) = prop_obj(cscope, win, "indexedDB") {
        let ik = v8_str(cscope, "indexedDB");
        let _ = child_proxy.define_own_property(
            cscope,
            ik.into(),
            win_idb.into(),
            PropertyAttribute::NONE,
        );
    }
}
