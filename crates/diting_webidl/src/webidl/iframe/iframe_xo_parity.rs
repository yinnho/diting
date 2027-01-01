//! Cross-origin and child `<iframe>` Web Platform parity helpers:
//! - Touch event handler accessors (`ontouchstart`/`ontouchmove`/`ontouchend`/`ontouchcancel`)
//! - Child-realm `Window` interface & viewport metric accessors (`innerWidth`/`outerWidth`/etc.)
//! - Per-iframe `VisualViewport` inheriting from child `EventTarget.prototype`
//! - `location.ancestorOrigins` (`DOMStringList`) for same-origin and cross-origin iframes
//! - Top-realm persona/UA inspection safe from inside child `v8::Context`s.

use v8::{self, Local, PropertyAttribute};

use super::iframe_nav::{frame_el_of_win, page_origin, window_origin};
use super::iframe_xo_globals::{
    def_proto_getter, def_proto_method, make_child_fn, make_child_iface,
};
use crate::webidl::core::bootstrap::mark_native_direct;
use crate::webidl::core::v8_util::{as_obj, priv_get, priv_get_obj, priv_set, prop_obj};
use crate::webidl::fetch::blob_form::{get_prop, v8_str};

pub(super) const TOUCH_EVENT_HANDLERS: &[&str] =
    &["ontouchstart", "ontouchmove", "ontouchend", "ontouchcancel"];

const PRIV_CHILD_TOUCH_ON: &[u8] = b"diting#childTouchOn";
const PRIV_VV_ON: &[u8] = b"diting#xoVvOn";
const PRIV_AO_CACHE_KEY: &[u8] = b"diting#aoCacheKey";
const PRIV_AO_CACHE_VAL: &[u8] = b"diting#aoCacheVal";

/// Read the top window's active User-Agent string safely even when executing
/// inside a child `v8::Context` (where `current_ua_string(cscope)` would look
/// at `child_proxy` instead of `top_global`).
pub(super) fn top_ua_string(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
) -> String {
    priv_get(scope, top_global, b"diting#g:ua")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .or_else(|| {
            prop_obj(scope, top_global, "navigator")
                .and_then(|n| get_prop(scope, n, "userAgent"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_default()
}

/// True when the top-level session is running an Android mobile Chrome persona.
pub(super) fn is_android_mobile_persona(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
) -> bool {
    let ua = top_ua_string(scope, top_global);
    ua.contains("Android") && crate::webidl::perf::dom_ua::ua_is_mobile(&ua)
}

/// True when touch support is active on the session (`'ontouchstart' in top`
/// or `top.navigator.maxTouchPoints > 0`).
pub(super) fn is_touch_enabled(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
) -> bool {
    let k = v8_str(scope, "ontouchstart");
    if top_global.has(scope, k.into()) == Some(true) {
        return true;
    }
    prop_obj(scope, top_global, "navigator")
        .and_then(|n| get_prop(scope, n, "maxTouchPoints"))
        .and_then(|v| v.int32_value(scope))
        .is_some_and(|mtp| mtp > 0)
}

/// Install `ontouchstart`/`ontouchmove`/`ontouchend`/`ontouchcancel` accessors
/// directly on backing `_IframeWindow` `win` (wired into `PRIV_FRAME_ON`).
pub(super) fn install_win_touch_handlers(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) {
    for &name in TOUCH_EVENT_HANDLERS {
        let kv = v8_str(scope, name);
        let gn = format!("get {name}");
        let sn = format!("set {name}");
        if let (Some(gf), Some(sf)) = (
            crate::webidl::finalize::finalize_window::make_native_fn(
                scope,
                super::iframe_win::cb_iframe_win_on_get,
                &gn,
                0,
                Some(kv.into()),
            ),
            crate::webidl::finalize::finalize_window::make_native_fn(
                scope,
                super::iframe_win::cb_iframe_win_on_set,
                &sn,
                1,
                Some(kv.into()),
            ),
        ) {
            mark_native_direct(scope, gf.into(), None);
            mark_native_direct(scope, sf.into(), None);
            let mut pd = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
            pd.set_enumerable(true);
            pd.set_configurable(true);
            let _ = win.define_property(scope, kv.into(), &pd);
        }
    }
}

fn cb_child_proto_on_get(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
        let key = args.data();
        if let Some(m) = priv_get_obj(sc, args.this(), PRIV_CHILD_TOUCH_ON)
            && let Some(v) = m.get(sc, key)
            && !v.is_undefined()
        {
            rv.set(v);
            return;
        }
        rv.set_null();
    });
}

fn cb_child_proto_on_set(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, _| {
        let key = args.data();
        let this = Local::new(sc, args.this());
        let raw = args.get(0);
        let val: Local<v8::Value> = if raw.is_function() {
            crate::native::event_target::stamp_incumbent_on_handler(sc, raw);
            Local::new(sc, raw)
        } else {
            v8::null(sc).into()
        };
        let store = match priv_get_obj(sc, this, PRIV_CHILD_TOUCH_ON) {
            Some(o) => o,
            None => {
                let o = v8::Object::new(sc);
                priv_set(sc, this, PRIV_CHILD_TOUCH_ON, o.into());
                o
            }
        };
        let _ = store.set(sc, key, val);
        let prop = key.to_rust_string_lossy(sc);
        if let Some(ev_name) = prop.strip_prefix("on") {
            crate::native::event_target::sync_on_handler_listener(sc, this, ev_name, val);
        }
    });
}

/// Install `ontouchstart`/`ontouchmove`/`ontouchend`/`ontouchcancel` accessors
/// on `child_proxy` and child `Document`/`HTMLElement`/`SVGElement` mirror
/// prototypes when touch is enabled on the session.
pub(super) fn install_child_touch_handlers(
    cscope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    child_proxy: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    if !is_touch_enabled(cscope, top_global) {
        return;
    }
    install_win_touch_handlers(cscope, win);
    for &name in TOUCH_EVENT_HANDLERS {
        let kv = v8_str(cscope, name);
        let gn = format!("get {name}");
        let sn = format!("set {name}");
        if let (Some(gf), Some(sf)) = (
            crate::webidl::finalize::finalize_window::make_native_fn(
                cscope,
                super::iframe_win::cb_iframe_win_on_get,
                &gn,
                0,
                Some(kv.into()),
            ),
            crate::webidl::finalize::finalize_window::make_native_fn(
                cscope,
                super::iframe_win::cb_iframe_win_on_set,
                &sn,
                1,
                Some(kv.into()),
            ),
        ) {
            mark_native_direct(cscope, gf.into(), None);
            mark_native_direct(cscope, sf.into(), None);
            let mut pd = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
            pd.set_enumerable(true);
            pd.set_configurable(true);
            let _ = child_proxy.define_property(cscope, kv.into(), &pd);
        }
    }
    for ctor_name in ["Document", "HTMLElement", "SVGElement"] {
        let Some(host_proto) =
            prop_obj(cscope, top_global, ctor_name).and_then(|c| prop_obj(cscope, c, "prototype"))
        else {
            continue;
        };
        let cp = super::iframe_proto::win_child_proto(cscope, top_global, win, host_proto);
        for &name in TOUCH_EVENT_HANDLERS {
            let kv = v8_str(cscope, name);
            let gn = format!("get {name}");
            let sn = format!("set {name}");
            if let (Some(gf), Some(sf)) = (
                make_child_fn(cscope, cb_child_proto_on_get, &gn, 0, Some(kv.into())),
                make_child_fn(cscope, cb_child_proto_on_set, &sn, 1, Some(kv.into())),
            ) {
                let mut pd = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
                pd.set_enumerable(true);
                pd.set_configurable(true);
                let _ = cp.define_property(cscope, kv.into(), &pd);
            }
        }
    }
}

fn cb_child_window_illegal_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, _, _| {
        let msg = v8_str(sc, "Illegal constructor");
        let err = v8::Exception::type_error(sc, msg);
        sc.throw_exception(err);
    });
}

/// Install a child-realm `Window` interface whose `.prototype` is `child_proto`
/// (sitting directly on `window`'s prototype chain above `WindowProperties` ->
/// `EventTarget.prototype`), so `window instanceof Window === true`,
/// `window instanceof EventTarget === true`, `window.constructor === Window`,
/// and `Window.constructor === child.Function`.
pub(super) fn install_child_window_iface(
    cscope: &mut v8::PinScope<'_, '_>,
    child_proxy: Local<'_, v8::Object>,
    child_proto: Local<'_, v8::Object>,
) {
    let tpl = v8::FunctionTemplate::builder(cb_child_window_illegal_ctor)
        .length(0)
        .build(cscope);
    let wname = v8_str(cscope, "Window");
    tpl.set_class_name(wname);
    let Some(ctor) = tpl.get_function(cscope) else {
        return;
    };
    ctor.set_name(wname);
    mark_native_direct(cscope, ctor.into(), None);

    for (cname, cval) in [("TEMPORARY", 0i32), ("PERSISTENT", 1i32)] {
        let ck = v8_str(cscope, cname);
        let cv = v8::Integer::new(cscope, cval);
        let _ = ctor.define_own_property(
            cscope,
            ck.into(),
            cv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
        );
        let _ = child_proto.define_own_property(
            cscope,
            ck.into(),
            cv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
        );
    }

    let pk = v8_str(cscope, "prototype");
    let _ = ctor.set(cscope, pk.into(), child_proto.into());
    let mut pdesc = v8::PropertyDescriptor::new_from_value_writable(child_proto.into(), false);
    pdesc.set_enumerable(false);
    pdesc.set_configurable(false);
    let _ = ctor.define_property(cscope, pk.into(), &pdesc);

    let ck = v8_str(cscope, "constructor");
    let _ = child_proto.define_own_property(
        cscope,
        ck.into(),
        ctor.into(),
        PropertyAttribute::DONT_ENUM,
    );
    super::iframe_direct_win::install_iframe_win_event_accessor(cscope, child_proto);
    let _ = child_proxy.define_own_property(
        cscope,
        wname.into(),
        ctor.into(),
        PropertyAttribute::DONT_ENUM,
    );
}

/// Install own enumerable viewport dimension getters (`innerWidth`,
/// `innerHeight`, `outerWidth`, `outerHeight`) on an XO child global proxy with
/// proper getter names (`"get innerWidth"`, etc.) and child-realm functions.
pub(super) fn install_child_viewport_accessors(
    cscope: &mut v8::PinScope<'_, '_>,
    child_proxy: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    let cb = |scope: &mut v8::PinScope<'_, '_>,
              args: v8::FunctionCallbackArguments<'_>,
              rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
                rv.set_int32(0);
                return;
            };
            let (Some(w), Some(k)) = (
                pair.get_index(sc, 0).and_then(as_obj),
                pair.get_index(sc, 1),
            ) else {
                rv.set_int32(0);
                return;
            };
            let n = w
                .get(sc, k)
                .and_then(|v| v.number_value(sc))
                .filter(|x| x.is_finite())
                .unwrap_or(0.0);
            rv.set_double(n);
        });
    };
    let undef: Local<v8::Value> = v8::undefined(cscope).into();
    for prop in ["innerWidth", "innerHeight", "outerWidth", "outerHeight"] {
        let kv = v8_str(cscope, prop);
        let pair = v8::Array::new(cscope, 2);
        pair.set_index(cscope, 0, win.into());
        pair.set_index(cscope, 1, kv.into());
        let gn = format!("get {prop}");
        if let Some(gf) = make_child_fn(cscope, cb, &gn, 0, Some(pair.into())) {
            let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), undef);
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let _ = child_proxy.define_property(cscope, kv.into(), &desc);
        }
    }
}

/// Install a per-iframe child-realm `VisualViewport` (inheriting from child
/// `EventTarget.prototype`) reflecting the iframe's own `innerWidth` /
/// `innerHeight` / scroll offsets / scale.
pub(super) fn install_child_visual_viewport(
    cscope: &mut v8::PinScope<'_, '_>,
    child_proxy: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    et_proto: Local<'_, v8::Object>,
) {
    let vv_proto = make_child_iface(cscope, child_proxy, "VisualViewport");
    let _ = vv_proto.set_prototype(cscope, et_proto.into());

    let metric_cb = |scope: &mut v8::PinScope<'_, '_>,
                     args: v8::FunctionCallbackArguments<'_>,
                     rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
                rv.set_double(0.0);
                return;
            };
            let kind = pair
                .get_index(sc, 1)
                .and_then(|v| v.int32_value(sc))
                .unwrap_or(0);
            match kind {
                0 | 1 => rv.set_double(0.0), // offsetLeft, offsetTop
                2 => rv.set_double(1.0),     // scale
                3..=6 => {
                    let prop = match kind {
                        3 => "scrollX",
                        4 => "scrollY",
                        5 => "innerWidth",
                        _ => "innerHeight",
                    };
                    let n = pair
                        .get_index(sc, 0)
                        .and_then(as_obj)
                        .and_then(|w| get_prop(sc, w, prop))
                        .and_then(|v| v.number_value(sc))
                        .filter(|x| x.is_finite())
                        .unwrap_or(0.0);
                    rv.set_double(n);
                }
                _ => rv.set_double(0.0),
            }
        });
    };
    for (name, kind) in [
        ("offsetLeft", 0i32),
        ("offsetTop", 1),
        ("pageLeft", 3),
        ("pageTop", 4),
        ("width", 5),
        ("height", 6),
        ("scale", 2),
    ] {
        let pair = v8::Array::new(cscope, 2);
        pair.set_index(cscope, 0, win.into());
        pair.set_index(cscope, 1, v8::Integer::new(cscope, kind).into());
        def_proto_getter(cscope, vv_proto, name, metric_cb, Some(pair.into()));
    }

    let on_get_cb = |scope: &mut v8::PinScope<'_, '_>,
                     args: v8::FunctionCallbackArguments<'_>,
                     rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            if let Some(m) = priv_get_obj(sc, args.this(), PRIV_VV_ON)
                && let Some(v) = m.get(sc, args.data())
                && !v.is_undefined()
            {
                rv.set(v);
                return;
            }
            rv.set_null();
        });
    };
    let on_set_cb = |scope: &mut v8::PinScope<'_, '_>,
                     args: v8::FunctionCallbackArguments<'_>,
                     rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, _| {
            let key = args.data();
            let this = Local::new(sc, args.this());
            let raw = args.get(0);
            let val: Local<v8::Value> = if raw.is_function() {
                Local::new(sc, raw)
            } else {
                v8::null(sc).into()
            };
            let m = match priv_get_obj(sc, this, PRIV_VV_ON) {
                Some(o) => o,
                None => {
                    let o = v8::Object::new(sc);
                    priv_set(sc, this, PRIV_VV_ON, o.into());
                    o
                }
            };
            let _ = m.set(sc, key, val);
            let prop = key.to_rust_string_lossy(sc);
            if let Some(ev_name) = prop.strip_prefix("on") {
                crate::native::event_target::sync_on_handler_listener(sc, this, ev_name, val);
            }
        });
    };
    for prop in ["onresize", "onscroll", "onscrollend"] {
        let kv = v8_str(cscope, prop);
        let gn = format!("get {prop}");
        let sn = format!("set {prop}");
        if let (Some(gf), Some(sf)) = (
            make_child_fn(cscope, on_get_cb, &gn, 0, Some(kv.into())),
            make_child_fn(cscope, on_set_cb, &sn, 1, Some(kv.into())),
        ) {
            let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let _ = vv_proto.define_property(cscope, kv.into(), &desc);
        }
    }

    let vv = v8::Object::with_prototype_and_properties(cscope, vv_proto.into(), &[], &[]);
    let vk = v8_str(cscope, "visualViewport");
    let _ = child_proxy.define_own_property(cscope, vk.into(), vv.into(), PropertyAttribute::NONE);
}

/// Collect ancestor browsing-context origins in HTML `location.ancestorOrigins`
/// order (index 0 = immediate parent, ..., last = top-level browsing context).
pub(super) fn collect_ancestor_origins(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Vec<String> {
    let mut origins: Vec<String> = Vec::new();
    let mut cur_win = frame_el_of_win(scope, win).and_then(|fe| prop_obj(scope, fe, "_parentWin"));
    for _ in 0..32 {
        let Some(w) = cur_win else {
            break;
        };
        if w.strict_equals(top_global.into()) {
            origins.push(page_origin(scope, top_global, "null"));
            break;
        }
        origins.push(window_origin(scope, top_global, Some(w), "null"));
        cur_win = frame_el_of_win(scope, w).and_then(|fe| prop_obj(scope, fe, "_parentWin"));
    }
    if origins.is_empty() && !win.strict_equals(top_global.into()) {
        origins.push(page_origin(scope, top_global, "null"));
    }
    origins
}

fn populate_dom_string_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'s, v8::Object>,
    origins: &[String],
) -> Local<'s, v8::Object> {
    let list = v8::Object::with_prototype_and_properties(scope, proto.into(), &[], &[]);
    for (i, orig) in origins.iter().enumerate() {
        let ov = v8_str(scope, orig);
        let ik = v8_str(scope, &i.to_string());
        let mut d = v8::PropertyDescriptor::new_from_value_writable(ov.into(), false);
        d.set_enumerable(true);
        d.set_configurable(false);
        let _ = list.define_property(scope, ik.into(), &d);
    }
    priv_set(
        scope,
        list,
        b"diting#xoLen",
        v8::Integer::new_from_unsigned(scope, origins.len() as u32).into(),
    );
    list
}

/// Build (or return cached) child-realm `DOMStringList` for `location.ancestorOrigins`
/// inside a cross-origin/sandboxed iframe.
pub(super) fn build_child_ancestor_origins_list<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    child_proxy: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    cache_holder: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let origins = collect_ancestor_origins(cscope, top_global, win);
    let sig = origins.join("\x1f");
    if let Some(prev) = priv_get(cscope, cache_holder, PRIV_AO_CACHE_KEY)
        && prev.to_rust_string_lossy(cscope) == sig
        && let Some(cached) = priv_get_obj(cscope, cache_holder, PRIV_AO_CACHE_VAL)
    {
        return cached;
    }
    let proto = if let Some(existing) = prop_obj(cscope, child_proxy, "DOMStringList")
        .and_then(|c| prop_obj(cscope, c, "prototype"))
        .filter(|p| priv_get(cscope, *p, b"diting#xoDslReady").is_some())
    {
        existing
    } else {
        let p = make_child_iface(cscope, child_proxy, "DOMStringList");
        let len_cb = |scope: &mut v8::PinScope<'_, '_>,
                      args: v8::FunctionCallbackArguments<'_>,
                      rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
                let n = priv_get(sc, args.this(), b"diting#xoLen")
                    .and_then(|v| v.uint32_value(sc))
                    .unwrap_or(0);
                rv.set_uint32(n);
            });
        };
        let item_cb = |scope: &mut v8::PinScope<'_, '_>,
                       args: v8::FunctionCallbackArguments<'_>,
                       rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
                let n = priv_get(sc, args.this(), b"diting#xoLen")
                    .and_then(|v| v.uint32_value(sc))
                    .unwrap_or(0);
                let idx = args.get(0).uint32_value(sc).unwrap_or(u32::MAX);
                if idx < n
                    && let Some(v) = args.this().get_index(sc, idx)
                    && !v.is_undefined()
                {
                    rv.set(v);
                } else {
                    rv.set_null();
                }
            });
        };
        let contains_cb = |scope: &mut v8::PinScope<'_, '_>,
                           args: v8::FunctionCallbackArguments<'_>,
                           rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
                let needle = args.get(0).to_rust_string_lossy(sc);
                let n = priv_get(sc, args.this(), b"diting#xoLen")
                    .and_then(|v| v.uint32_value(sc))
                    .unwrap_or(0);
                for i in 0..n {
                    if let Some(v) = args.this().get_index(sc, i)
                        && v.is_string()
                        && v.to_rust_string_lossy(sc) == needle
                    {
                        rv.set_bool(true);
                        return;
                    }
                }
                rv.set_bool(false);
            });
        };
        def_proto_getter(cscope, p, "length", len_cb, None);
        def_proto_method(cscope, p, "item", 1, item_cb, None);
        def_proto_method(cscope, p, "contains", 1, contains_cb, None);
        if let Some(arr_ctor) = prop_obj(cscope, child_proxy, "Array")
            && let Some(ap) = prop_obj(cscope, arr_ctor, "prototype")
        {
            let it_sym = v8::Symbol::get_iterator(cscope);
            if let Some(it_fn) = ap.get(cscope, it_sym.into()) {
                let _ = p.define_own_property(
                    cscope,
                    it_sym.into(),
                    it_fn,
                    PropertyAttribute::DONT_ENUM,
                );
            }
        }
        priv_set(
            cscope,
            p,
            b"diting#xoDslReady",
            v8::Boolean::new(cscope, true).into(),
        );
        p
    };
    let list = populate_dom_string_list(cscope, proto, &origins);
    let sig_v = v8_str(cscope, &sig);
    priv_set(cscope, cache_holder, PRIV_AO_CACHE_KEY, sig_v.into());
    priv_set(cscope, cache_holder, PRIV_AO_CACHE_VAL, list.into());
    list
}

/// Build (or return cached) `DOMStringList` for same-origin `make_frame_location`'s
/// `location.ancestorOrigins`.
pub(super) fn build_frame_ancestor_origins_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let top_g = super::iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
    let origins = collect_ancestor_origins(scope, top_g, win);
    let sig = origins.join("\x1f");
    if let Some(prev) = priv_get(scope, win, PRIV_AO_CACHE_KEY)
        && prev.to_rust_string_lossy(scope) == sig
        && let Some(cached) = priv_get_obj(scope, win, PRIV_AO_CACHE_VAL)
    {
        return cached;
    }
    let proto = prop_obj(scope, top_g, "DOMStringList")
        .and_then(|c| prop_obj(scope, c, "prototype"))
        .map(|hp| super::iframe_proto::win_child_proto(scope, top_g, win, hp))
        .unwrap_or_else(|| v8::Object::new(scope));
    let list = populate_dom_string_list(scope, proto, &origins);
    // Provide own non-enumerable `length`/`item`/`contains` fallback if host
    // DOMStringList prototype relies on IDB private slots.
    let len_cb = |sc: &mut v8::PinScope<'_, '_>,
                  args: v8::FunctionCallbackArguments<'_>,
                  rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(sc, args, rv, |sc2, args2, mut rv2| {
            let n = priv_get(sc2, args2.this(), b"diting#xoLen")
                .and_then(|v| v.uint32_value(sc2))
                .unwrap_or(0);
            rv2.set_uint32(n);
        });
    };
    let item_cb = |sc: &mut v8::PinScope<'_, '_>,
                   args: v8::FunctionCallbackArguments<'_>,
                   rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(sc, args, rv, |sc2, args2, mut rv2| {
            let n = priv_get(sc2, args2.this(), b"diting#xoLen")
                .and_then(|v| v.uint32_value(sc2))
                .unwrap_or(0);
            let idx = args2.get(0).uint32_value(sc2).unwrap_or(u32::MAX);
            if idx < n
                && let Some(v) = args2.this().get_index(sc2, idx)
                && !v.is_undefined()
            {
                rv2.set(v);
            } else {
                rv2.set_null();
            }
        });
    };
    let contains_cb = |sc: &mut v8::PinScope<'_, '_>,
                       args: v8::FunctionCallbackArguments<'_>,
                       rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(sc, args, rv, |sc2, args2, mut rv2| {
            let needle = args2.get(0).to_rust_string_lossy(sc2);
            let n = priv_get(sc2, args2.this(), b"diting#xoLen")
                .and_then(|v| v.uint32_value(sc2))
                .unwrap_or(0);
            for i in 0..n {
                if let Some(v) = args2.this().get_index(sc2, i)
                    && v.is_string()
                    && v.to_rust_string_lossy(sc2) == needle
                {
                    rv2.set_bool(true);
                    return;
                }
            }
            rv2.set_bool(false);
        });
    };
    if let Some(gf) = make_child_fn(scope, len_cb, "get length", 0, None) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let mut d = v8::PropertyDescriptor::new_from_get_set(gf.into(), undef);
        d.set_enumerable(false);
        d.set_configurable(true);
        let lk = v8_str(scope, "length");
        let _ = list.define_property(scope, lk.into(), &d);
    }
    if let Some(f) = make_child_fn(scope, item_cb, "item", 1, None) {
        let ik = v8_str(scope, "item");
        let _ = list.define_own_property(scope, ik.into(), f.into(), PropertyAttribute::DONT_ENUM);
    }
    if let Some(f) = make_child_fn(scope, contains_cb, "contains", 1, None) {
        let ck = v8_str(scope, "contains");
        let _ = list.define_own_property(scope, ck.into(), f.into(), PropertyAttribute::DONT_ENUM);
    }
    let sig_v = v8_str(scope, &sig);
    priv_set(scope, win, PRIV_AO_CACHE_KEY, sig_v.into());
    priv_set(scope, win, PRIV_AO_CACHE_VAL, list.into());
    list
}

/// Set `[Symbol.toStringTag]` on `proto` (non-writable, non-enumerable, configurable).
pub(super) fn set_to_string_tag(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    tag: &str,
) {
    let sym = v8::Symbol::get_to_string_tag(scope);
    let tv = v8_str(scope, tag);
    let mut td = v8::PropertyDescriptor::new_from_value_writable(tv.into(), false);
    td.set_enumerable(false);
    td.set_configurable(true);
    let _ = proto.define_property(scope, sym.into(), &td);
}
