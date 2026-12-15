//! Unified live `WindowProxy` for `<iframe>` elements (Phase D1n-2).
//!
//! Preserves `WindowProxy` object identity across same-origin, `srcdoc`,
//! cross-origin, and sandboxed navigations while dynamically enforcing
//! cross-origin access restrictions against the iframe's current `_iframeWin`.

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, new_weak_map, read_patch_slot, wm_get, wm_set};
use super::iframe_doc_d1n::def_own_val;
use super::iframe_nav_d1n::{
    find_named_child_frame, frame_el_of_win, is_ascii_digits, is_same_origin_frame, is_xo_allowed,
    throw_xo_sec_err,
};
use super::value_families::call_method;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

fn live_win_from_holder<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    holder: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(el) = holder
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(w) =
            get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(w);
        }
    }
    holder
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn holder_is_same_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    holder: Local<'_, v8::Array>,
) -> bool {
    let Some(el) = holder
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    if get_prop(scope, el, "_iframeBlocked").is_some_and(|v| v.boolean_value(scope)) {
        return false;
    }
    if let Some(inc) = super::iframe_nav_d1n::active_incumbent_window(scope, global) {
        if holder
            .get_index(scope, 0)
            .is_some_and(|p| inc.strict_equals(p))
            || live_win_from_holder(scope, holder).is_some_and(|w| inc.strict_equals(w.into()))
        {
            return true;
        }
    }
    is_same_origin_frame(scope, global, el)
}

pub(super) fn unwrap_window_proxy_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    proxy: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let wm = get_prop(scope, global, "__diting_winProxyElWm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, wm, "get", &[proxy.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn should_bind_window_proxy_method(prop: &str) -> bool {
    matches!(
        prop,
        "postMessage"
            | "eval"
            | "setTimeout"
            | "clearTimeout"
            | "setInterval"
            | "clearInterval"
            | "requestAnimationFrame"
            | "cancelAnimationFrame"
            | "getComputedStyle"
            | "matchMedia"
            | "getSelection"
            | "fetch"
            | "close"
            | "focus"
            | "blur"
            | "scrollTo"
            | "scrollBy"
            | "scroll"
    )
}

pub(super) fn clear_window_proxy_listeners(
    scope: &mut v8::PinScope<'_, '_>,
    proxy: Local<'_, v8::Object>,
) {
    let name = super::blob_form_d1e::v8_str(scope, "diting#et-listeners");
    let key = v8::Private::for_api(scope, Some(name));
    let _ = proxy.delete_private(scope, key);
}

pub(super) fn event_target_for_iframe_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let win_s = Local::new(scope, win);
    if let Some(el) = frame_el_of_win(scope, win_s) {
        if super::iframe_nav_d1n::is_same_origin_with_host(scope, global, el) {
            if let Some(p) = ensure_xo_window_proxy(scope, global, Some(el), win_s)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                return p;
            }
        }
    }
    win_s
}

pub(super) unsafe extern "C" fn cb_xo_loc_replace(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(holder) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(target) = live_win_from_holder(scope, holder) else {
        return;
    };
    if let Some(loc) =
        get_prop(scope, target, "location").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, loc, "replace", &[args.get(0)]);
    }
}

// data: [holder, is_set_bool]
pub(super) unsafe extern "C" fn cb_xo_loc_trap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(holder) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(target) = live_win_from_holder(scope, holder) else {
        return;
    };
    let is_set = cfg
        .get_index(scope, 1)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let prop = args.get(1);
    if !is_set {
        if prop.is_string() {
            let ps = prop.to_rust_string_lossy(scope);
            if ps == "replace" {
                if let Some(f) =
                    make_native_fn(scope, cb_xo_loc_replace, "replace", 1, Some(holder.into()))
                {
                    rv.set(f.into());
                }
                return;
            }
            if ps == "then" {
                rv.set(v8::undefined(scope).into());
                return;
            }
        }
        throw_xo_sec_err(scope, global);
    } else {
        if prop.is_string() && prop.to_rust_string_lossy(scope) == "href" {
            if let Some(loc) = get_prop(scope, target, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                set_prop(scope, loc, "href", args.get(2));
            }
            rv.set(v8::Boolean::new(scope, true).into());
            return;
        }
        throw_xo_sec_err(scope, global);
    }
}

pub(super) unsafe extern "C" fn cb_xo_empty_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(holder) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if holder_is_same_origin(scope, global, holder) {
            if let Some(t) = live_win_from_holder(scope, holder) {
                if let Some(refl) = get_prop(scope, global, "Reflect")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(keys) = call_method(scope, refl, "ownKeys", &[t.into()]) {
                        rv.set(keys);
                        return;
                    }
                }
            }
        }
    }
    rv.set(v8::Array::new(scope, 0).into());
}

// data: [xo_loc, holder([proxy, el, fallback_win]), op]
// op: 0=get, 1=set, 2=has, 3=getOwnPropertyDescriptor, 4=deleteProperty, 5=defineProperty, 6=getPrototypeOf
pub(super) unsafe extern "C" fn cb_xo_win_trap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(holder) = cfg
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let op = cfg
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let prop = args.get(1);
    let prop_str = if prop.is_string() {
        Some(prop.to_rust_string_lossy(scope))
    } else {
        None
    };
    let cur_win = live_win_from_holder(scope, holder);
    let same_origin = holder_is_same_origin(scope, global, holder);

    if same_origin {
        let Some(t) = cur_win else {
            return;
        };
        match op {
            0 => {
                if matches!(
                    prop_str.as_deref(),
                    Some("window" | "self" | "frames" | "globalThis")
                ) {
                    if let Some(p) = holder.get_index(scope, 0) {
                        rv.set(p);
                        return;
                    }
                }
                if let Some(v) = t.get(scope, prop) {
                    if v.is_function()
                        && prop_str
                            .as_deref()
                            .is_some_and(should_bind_window_proxy_method)
                    {
                        if let Ok(f) = Local::<v8::Object>::try_from(v) {
                            if let Some(bound) = call_method(scope, f, "bind", &[t.into()]) {
                                rv.set(bound);
                                return;
                            }
                        }
                    }
                    rv.set(v);
                }
            }
            1 => {
                let ok = t.set(scope, prop, args.get(2)).unwrap_or(false);
                rv.set(v8::Boolean::new(scope, ok).into());
            }
            2 => {
                let ok = t.has(scope, prop).unwrap_or(false);
                rv.set(v8::Boolean::new(scope, ok).into());
            }
            3 => {
                if let Some(oc) = get_prop(scope, global, "Object")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(d) =
                        call_method(scope, oc, "getOwnPropertyDescriptor", &[t.into(), prop])
                    {
                        if let Ok(dobj) = Local::<v8::Object>::try_from(d) {
                            let tr = v8::Boolean::new(scope, true);
                            set_prop(scope, dobj, "configurable", tr.into());
                            rv.set(dobj.into());
                            return;
                        }
                    }
                }
                rv.set(v8::undefined(scope).into());
            }
            4 => {
                let ok = t.delete(scope, prop).unwrap_or(false);
                rv.set(v8::Boolean::new(scope, ok).into());
            }
            5 => {
                let ok = get_prop(scope, global, "Reflect")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|r| {
                        call_method(scope, r, "defineProperty", &[t.into(), prop, args.get(2)])
                    })
                    .is_some_and(|v| v.boolean_value(scope));
                rv.set(v8::Boolean::new(scope, ok).into());
            }
            6 => {
                if let Some(proto) = t.get_prototype(scope) {
                    rv.set(proto);
                } else {
                    rv.set(v8::null(scope).into());
                }
            }
            _ => {}
        }
        return;
    }

    match op {
        0 => {
            if let Some(ps) = prop_str.as_deref() {
                if ps == "then" {
                    rv.set(v8::undefined(scope).into());
                    return;
                }
                if ps == "location" {
                    if let Some(xl) = cfg.get_index(scope, 0) {
                        rv.set(xl);
                    }
                    return;
                }
                if ps == "window" || ps == "self" || ps == "frames" {
                    if let Some(p) = holder.get_index(scope, 0) {
                        rv.set(p);
                    }
                    return;
                }
                if let Some(t) = cur_win {
                    if is_ascii_digits(ps) || is_xo_allowed(ps) {
                        if let Some(v) = t.get(scope, prop) {
                            if let Ok(f) = Local::<v8::Object>::try_from(v) {
                                if v.is_function() {
                                    if let Some(bound) = call_method(scope, f, "bind", &[t.into()])
                                    {
                                        rv.set(bound);
                                        return;
                                    }
                                }
                            }
                            rv.set(v);
                            return;
                        }
                    }
                    if let Some(named_child) = find_named_child_frame(scope, global, t, ps) {
                        rv.set(named_child);
                        return;
                    }
                }
            }
            throw_xo_sec_err(scope, global);
        }
        1 => {
            if prop_str.as_deref() == Some("location") {
                if let Some(t) = cur_win {
                    if let Some(loc) = get_prop(scope, t, "location")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        set_prop(scope, loc, "href", args.get(2));
                    }
                }
                rv.set(v8::Boolean::new(scope, true).into());
                return;
            }
            throw_xo_sec_err(scope, global);
        }
        2 => {
            let ok = prop_str
                .as_deref()
                .map(|ps| {
                    is_ascii_digits(ps)
                        || is_xo_allowed(ps)
                        || cur_win
                            .and_then(|t| find_named_child_frame(scope, global, t, ps))
                            .is_some()
                })
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, ok).into());
        }
        3 => {
            if let Some(ps) = prop_str.as_deref() {
                if is_xo_allowed(ps) {
                    let desc = v8::Object::new(scope);
                    let tr = v8::Boolean::new(scope, true);
                    let fl = v8::Boolean::new(scope, false);
                    let und = v8::undefined(scope);
                    set_prop(scope, desc, "configurable", tr.into());
                    set_prop(scope, desc, "enumerable", fl.into());
                    set_prop(scope, desc, "writable", fl.into());
                    set_prop(scope, desc, "value", und.into());
                    rv.set(desc.into());
                    return;
                }
            }
            throw_xo_sec_err(scope, global);
        }
        4 | 5 => throw_xo_sec_err(scope, global),
        6 => rv.set(v8::null(scope).into()),
        _ => {}
    }
}

pub(super) fn ensure_xo_window_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    target: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(el) = el {
        if let Some(cached) = get_prop(scope, el, "_iframeWinProxy") {
            if cached.boolean_value(scope) {
                return Some(cached);
            }
        }
    }
    let holder = v8::Array::new(scope, 3);
    if let Some(el) = el {
        holder.set_index(scope, 1, el.into());
    } else {
        let nl = v8::null(scope);
        holder.set_index(scope, 1, nl.into());
    }
    holder.set_index(scope, 2, target.into());

    let loc_handler = v8::Object::new(scope);
    let loc_get_cfg = v8::Array::new(scope, 2);
    loc_get_cfg.set_index(scope, 0, holder.into());
    let fl = v8::Boolean::new(scope, false);
    loc_get_cfg.set_index(scope, 1, fl.into());
    if let Some(f) = make_native_fn(scope, cb_xo_loc_trap, "get", 2, Some(loc_get_cfg.into())) {
        set_prop(scope, loc_handler, "get", f.into());
    }
    let loc_set_cfg = v8::Array::new(scope, 2);
    loc_set_cfg.set_index(scope, 0, holder.into());
    let tr = v8::Boolean::new(scope, true);
    loc_set_cfg.set_index(scope, 1, tr.into());
    if let Some(f) = make_native_fn(scope, cb_xo_loc_trap, "set", 3, Some(loc_set_cfg.into())) {
        set_prop(scope, loc_handler, "set", f.into());
    }
    let loc_target = v8::Object::new(scope);
    let xo_loc = v8::Proxy::new(scope, loc_target, loc_handler)?;

    let win_handler = v8::Object::new(scope);
    for (tname, len, op) in [
        ("get", 2, 0),
        ("set", 3, 1),
        ("has", 2, 2),
        ("getOwnPropertyDescriptor", 2, 3),
        ("deleteProperty", 2, 4),
        ("defineProperty", 3, 5),
        ("getPrototypeOf", 1, 6),
    ] {
        let cfg = v8::Array::new(scope, 3);
        cfg.set_index(scope, 0, xo_loc.into());
        cfg.set_index(scope, 1, holder.into());
        let ov = v8::Integer::new(scope, op);
        cfg.set_index(scope, 2, ov.into());
        if let Some(f) = make_native_fn(scope, cb_xo_win_trap, tname, len, Some(cfg.into())) {
            set_prop(scope, win_handler, tname, f.into());
        }
    }
    if let Some(ok_fn) = make_native_fn(scope, cb_xo_empty_keys, "ownKeys", 0, Some(holder.into()))
    {
        set_prop(scope, win_handler, "ownKeys", ok_fn.into());
    }
    let dummy_target = v8::Object::new(scope);
    let proxy = v8::Proxy::new(scope, dummy_target, win_handler)?;
    holder.set_index(scope, 0, proxy.into());
    if let Some(el) = el {
        def_own_val(scope, global, el, "_iframeWinProxy", proxy.into());
        let wm = match get_prop(scope, global, "__diting_winProxyElWm")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            Some(m) => Some(m),
            None => get_prop(scope, global, "WeakMap")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| c.new_instance(scope, &[]))
                .inspect(|m| {
                    def_own_val(scope, global, global, "__diting_winProxyElWm", (*m).into());
                }),
        };
        if let Some(wm) = wm {
            let _ = call_method(scope, wm, "set", &[proxy.into(), el.into()]);
        }
    }
    Some(proxy.into())
}

pub(super) fn frame_window_face_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let target =
        get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    ensure_xo_window_proxy(scope, global, Some(el), target)
}

pub(super) fn window_proxy_for_receiver<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    sender_win: Option<Local<'s, v8::Object>>,
    _receiver_win: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::Value> {
    let Some(sw) = sender_win else {
        return global.into();
    };
    if let Some(fe) = frame_el_of_win(scope, sw) {
        if let Some(proxy) = frame_window_face_for(scope, global, fe) {
            return proxy;
        }
    }
    ensure_xo_window_proxy(scope, global, None, sw).unwrap_or_else(|| sw.into())
}

pub(super) unsafe extern "C" fn cb_frame_window_face(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(v8::null(scope).into());
        return;
    };
    if let Some(face) = frame_window_face_for(scope, global, el) {
        rv.set(face);
    } else {
        rv.set(v8::null(scope).into());
    }
}

fn get_or_create_iframe_scope_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let wm = match get_prop(scope, global, "__diting_iframeScopeWm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(m) => m,
        None => {
            let m = new_weak_map(scope, global)?;
            install_hidden_val(scope, global, "__diting_iframeScopeWm", m.into());
            m
        }
    };
    if let Some(existing) =
        wm_get(scope, wm, win.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(existing);
    }
    let factory = match get_prop(scope, global, "__diting_mkIframeScopeProxy")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        Some(f) => f,
        None => {
            let fc = get_prop(scope, global, "Function")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let src = r#"
                const objProto = Object.prototype;
                const getOwnDesc = Object.getOwnPropertyDescriptor;
                const proto = Object.getPrototypeOf(win);
                return new Proxy(win, {
                    has(t, k) {
                        const d = getOwnDesc(t, k);
                        if (d && !d.configurable) return true;
                        if (k === 'eval') return false;
                        if (typeof k === 'symbol' || k in objProto) {
                            return d !== undefined;
                        }
                        if (!Reflect.has(t, k)) return false;
                        if (k === 'addEventListener' || k === 'removeEventListener' || k === 'dispatchEvent' || k === 'localStorage' || k === 'sessionStorage') {
                            return true;
                        }
                        return !(k in host) || Reflect.get(t, k, t) !== host[k];
                    },
                    get(t, k) {
                        if (k === 'window' || k === 'self' || k === 'frames' || k === 'globalThis') {
                            return et;
                        }
                        const v = Reflect.get(t, k, t);
                        if (typeof v === 'function' && proto && (k in proto) && !(k in objProto)) {
                            if (k === 'addEventListener' || k === 'removeEventListener' || k === 'dispatchEvent') {
                                return v.bind(et);
                            }
                            return v.bind(t);
                        }
                        return v;
                    },
                    set(t, k, v) {
                        return Reflect.set(t, k, v, t);
                    }
                });
            "#;
            let params: [Local<v8::Value>; 4] = [
                v8_str(scope, "win").into(),
                v8_str(scope, "host").into(),
                v8_str(scope, "et").into(),
                v8_str(scope, src).into(),
            ];
            let f = crate::vm::with_internal_codegen_allowed(scope, |s| {
                fc.new_instance(s, &params)
                    .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
            })?;
            install_hidden_val(scope, global, "__diting_mkIframeScopeProxy", f.into());
            f
        }
    };
    let win_et = event_target_for_iframe_win(scope, global, win);
    let proxy = factory
        .call(
            scope,
            global.into(),
            &[win.into(), global.into(), win_et.into()],
        )
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    wm_set(scope, wm, win.into(), proxy.into());
    Some(proxy)
}

fn extract_top_level_decls(code: &str) -> (Vec<String>, Vec<String>) {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut fns = Vec::new();
    let mut vars = Vec::new();
    let is_id_start = |b: u8| b.is_ascii_alphabetic() || b == b'_' || b == b'$';
    let is_id_cont = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    while i < len {
        let b = bytes[i];
        if b == b'/' && i + 1 < len {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(len);
                continue;
            }
        }
        if b == b'\'' || b == b'"' || b == b'`' {
            let q = b;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        match b {
            b'{' | b'(' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b')' | b']' => {
                depth = (depth - 1).max(0);
                i += 1;
            }
            _ if depth == 0 && is_id_start(b) => {
                let start = i;
                while i < len && is_id_cont(bytes[i]) {
                    i += 1;
                }
                let word = &code[start..i];
                if word == "function" {
                    let mut j = i;
                    while j < len && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < len && bytes[j] == b'*' {
                        j += 1;
                        while j < len && bytes[j].is_ascii_whitespace() {
                            j += 1;
                        }
                    }
                    if j < len && is_id_start(bytes[j]) {
                        let ns = j;
                        while j < len && is_id_cont(bytes[j]) {
                            j += 1;
                        }
                        let name = &code[ns..j];
                        let mut k = j;
                        while k < len && bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if k < len
                            && bytes[k] == b'('
                            && !fns.iter().any(|s| s == name)
                            && fns.len() < 128
                        {
                            fns.push(name.to_string());
                        }
                    }
                } else if word == "var" {
                    let mut j = i;
                    let mut d = 0i32;
                    let mut expect_ident = true;
                    while j < len {
                        let c = bytes[j];
                        if c == b'/' && j + 1 < len {
                            if bytes[j + 1] == b'/' {
                                j += 2;
                                while j < len && bytes[j] != b'\n' {
                                    j += 1;
                                }
                                continue;
                            }
                            if bytes[j + 1] == b'*' {
                                j += 2;
                                while j + 1 < len && !(bytes[j] == b'*' && bytes[j + 1] == b'/') {
                                    j += 1;
                                }
                                j = (j + 2).min(len);
                                continue;
                            }
                        }
                        if c == b'\'' || c == b'"' || c == b'`' {
                            j += 1;
                            while j < len {
                                if bytes[j] == b'\\' {
                                    j = (j + 2).min(len);
                                    continue;
                                }
                                if bytes[j] == c {
                                    j += 1;
                                    break;
                                }
                                j += 1;
                            }
                            continue;
                        }
                        if c == b'{' || c == b'(' || c == b'[' {
                            d += 1;
                            j += 1;
                            continue;
                        }
                        if c == b'}' || c == b')' || c == b']' {
                            d = (d - 1).max(0);
                            j += 1;
                            continue;
                        }
                        if d == 0 {
                            if c == b';' {
                                j += 1;
                                break;
                            }
                            if c == b',' {
                                expect_ident = true;
                                j += 1;
                                continue;
                            }
                            if c == b'=' {
                                expect_ident = false;
                                j += 1;
                                continue;
                            }
                            if expect_ident && is_id_start(c) {
                                let ns = j;
                                while j < len && is_id_cont(bytes[j]) {
                                    j += 1;
                                }
                                let name = &code[ns..j];
                                if !vars.iter().any(|s| s == name) && vars.len() < 128 {
                                    vars.push(name.to_string());
                                }
                                expect_ident = false;
                                continue;
                            }
                            if !expect_ident && c == b'\n' {
                                // Stop at newline unless continuation comma follows
                                let mut k = j + 1;
                                while k < len && bytes[k].is_ascii_whitespace() {
                                    k += 1;
                                }
                                if k < len && bytes[k] != b',' {
                                    break;
                                }
                            }
                        }
                        j += 1;
                    }
                    i = j;
                }
            }
            _ => i += 1,
        }
    }
    (fns, vars)
}

fn has_leading_use_strict(code: &str) -> bool {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < len {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(len);
                continue;
            }
        }
        let rest = &code[i..];
        if rest.starts_with("\"use strict\"") || rest.starts_with("'use strict'") {
            return true;
        }
        break;
    }
    false
}

pub(super) fn eval_code_in_iframe_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    w: Local<'_, v8::Object>,
    code: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let helper = match get_prop(scope, global, "__diting_iframeEvalHelper")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        Some(h) => h,
        None => {
            let fc = get_prop(scope, global, "Function")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let params: [Local<v8::Value>; 15] = [
                v8_str(scope, "window").into(),
                v8_str(scope, "document").into(),
                v8_str(scope, "self").into(),
                v8_str(scope, "location").into(),
                v8_str(scope, "frames").into(),
                v8_str(scope, "parent").into(),
                v8_str(scope, "top").into(),
                v8_str(scope, "frameElement").into(),
                v8_str(scope, "globalThis").into(),
                v8_str(scope, "history").into(),
                v8_str(scope, "__scope").into(),
                v8_str(scope, "__win").into(),
                v8_str(scope, "__hoist").into(),
                v8_str(scope, "code").into(),
                v8_str(
                    scope,
                    "with (__scope) { var __diting_r = eval(code); if (__hoist) { for (var __diting_i = 0; __diting_i < __hoist.length; __diting_i++) { var __diting_k = __hoist[__diting_i]; try { var __diting_v = eval(__diting_k); if (typeof __diting_v === 'function') __win[__diting_k] = __diting_v; } catch (_) {} } } return __diting_r; }",
                )
                .into(),
            ];
            let h = crate::vm::with_internal_codegen_allowed(scope, |s| {
                fc.new_instance(s, &params)
                    .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
            })?;
            install_hidden_val(scope, global, "__diting_iframeEvalHelper", h.into());
            h
        }
    };
    let scope_arg: Local<v8::Value> = get_or_create_iframe_scope_proxy(scope, global, w)
        .map(Into::into)
        .unwrap_or_else(|| w.into());
    let d = get_prop(scope, w, "document").unwrap_or_else(|| v8::undefined(scope).into());
    let loc = get_prop(scope, w, "location").unwrap_or_else(|| v8::undefined(scope).into());
    let par = get_prop(scope, w, "parent")
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| global.into());
    let fe = get_prop(scope, w, "frameElement").unwrap_or_else(|| v8::null(scope).into());
    let hist = get_prop(scope, w, "history")
        .filter(|v| v.boolean_value(scope))
        .or_else(|| get_prop(scope, global, "history"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let hoist_arg: Local<v8::Value> = if code.is_string() {
        let code_s = code.to_rust_string_lossy(scope);
        let (names, _) = extract_top_level_decls(&code_s);
        if names.is_empty() {
            v8::null(scope).into()
        } else {
            let arr = v8::Array::new(scope, names.len() as i32);
            for (idx, n) in names.iter().enumerate() {
                let nv = v8_str(scope, n);
                arr.set_index(scope, idx as u32, nv.into());
            }
            arr.into()
        }
    } else {
        v8::null(scope).into()
    };
    let win_view = event_target_for_iframe_win(scope, global, w);
    let argv = [
        win_view.into(),
        d,
        win_view.into(),
        loc,
        win_view.into(),
        par,
        global.into(),
        fe,
        win_view.into(),
        hist,
        scope_arg,
        w.into(),
        hoist_arg,
        code,
    ];
    helper.call(scope, win_view.into(), &argv)
}

/// Compile and execute a classic `<script>` inside an iframe window without
/// calling `eval(code)` at runtime, so a parent document CSP that omits
/// `'unsafe-eval'` never throws `EvalError` on the engine's own iframe script
/// runner while `eval()`/`new Function()` calls *inside* the iframe script
/// remain subject to V8's codegen gate.
pub(super) fn exec_script_in_iframe_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    w: Local<'_, v8::Object>,
    code_str: &str,
) -> Option<Local<'s, v8::Value>> {
    if code_str.trim().is_empty() {
        return None;
    }
    let fc = get_prop(scope, global, "Function")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let is_strict = has_leading_use_strict(code_str);
    let (fns, vars) = extract_top_level_decls(code_str);
    let mut body = String::with_capacity(code_str.len() + (fns.len() + vars.len()) * 64 + 96);
    let reserved = |n: &str| {
        matches!(
            n,
            "window"
                | "document"
                | "self"
                | "location"
                | "frames"
                | "parent"
                | "top"
                | "frameElement"
                | "globalThis"
                | "history"
                | "__scope"
                | "__win"
        )
    };
    if is_strict {
        // Run inside an inner strict IIFE nested in `with (__scope)` so `"use strict"`
        // stays active (e.g., `eval` / `this` / undeclared-assignment checks), bare
        // globals still resolve through `__scope`, and inner strict `var`/`function`
        // declarations hoist cleanly onto `__win` without recursing into `__scope`.
        body.push_str("with (__scope) { (function() {\n");
        body.push_str(code_str);
        body.push_str("\n;");
        for name in &fns {
            if reserved(name) {
                continue;
            }
            body.push_str("try{if(typeof ");
            body.push_str(name);
            body.push_str("==='function')__win.");
            body.push_str(name);
            body.push('=');
            body.push_str(name);
            body.push_str(";}catch(_){}");
        }
        for name in &vars {
            if reserved(name) || fns.iter().any(|f| f == name) {
                continue;
            }
            body.push_str("try{if(!Object.prototype.hasOwnProperty.call(__win,'");
            body.push_str(name);
            body.push_str("')){Object.defineProperty(__win,'");
            body.push_str(name);
            body.push_str("',{configurable:true,enumerable:true,get:function(){return ");
            body.push_str(name);
            body.push_str(";},set:function(v){");
            body.push_str(name);
            body.push_str("=v;}});}}catch(_){}");
        }
        body.push_str("\n}).call(this); }");
    } else {
        body.push_str("with (__scope) {\n");
        body.push_str(code_str);
        body.push_str("\n}\n;");
        // Hoist OUTSIDE `with (__scope) { ... }` so identifiers resolve directly to
        // the function's local variable environment and never recurse through `__scope`.
        for name in &fns {
            if reserved(name) {
                continue;
            }
            body.push_str("try{if(typeof ");
            body.push_str(name);
            body.push_str("==='function')__win.");
            body.push_str(name);
            body.push('=');
            body.push_str(name);
            body.push_str(";}catch(_){}");
        }
    }
    let params: [Local<v8::Value>; 13] = [
        v8_str(scope, "window").into(),
        v8_str(scope, "document").into(),
        v8_str(scope, "self").into(),
        v8_str(scope, "location").into(),
        v8_str(scope, "frames").into(),
        v8_str(scope, "parent").into(),
        v8_str(scope, "top").into(),
        v8_str(scope, "frameElement").into(),
        v8_str(scope, "globalThis").into(),
        v8_str(scope, "history").into(),
        v8_str(scope, "__scope").into(),
        v8_str(scope, "__win").into(),
        v8_str(scope, &body).into(),
    ];
    let compiled = crate::vm::with_internal_codegen_allowed(scope, |s| {
        fc.new_instance(s, &params)
            .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
    })?;
    let scope_arg: Local<v8::Value> = get_or_create_iframe_scope_proxy(scope, global, w)
        .map(Into::into)
        .unwrap_or_else(|| w.into());
    let d = get_prop(scope, w, "document").unwrap_or_else(|| v8::undefined(scope).into());
    let loc = get_prop(scope, w, "location").unwrap_or_else(|| v8::undefined(scope).into());
    let par = get_prop(scope, w, "parent")
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| global.into());
    let fe = get_prop(scope, w, "frameElement").unwrap_or_else(|| v8::null(scope).into());
    let hist = get_prop(scope, w, "history")
        .filter(|v| v.boolean_value(scope))
        .or_else(|| get_prop(scope, global, "history"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let win_view = event_target_for_iframe_win(scope, global, w);
    let argv = [
        win_view.into(),
        d,
        win_view.into(),
        loc,
        win_view.into(),
        par,
        global.into(),
        fe,
        win_view.into(),
        hist,
        scope_arg,
        w.into(),
    ];
    compiled.call(scope, win_view.into(), &argv)
}

pub(super) fn is_iframe_win_live(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> bool {
    if get_prop(scope, win, "closed").is_some_and(|v| v.boolean_value(scope)) {
        return false;
    }
    let Some(fe) = get_prop(scope, win, "frameElement")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return true;
    };
    if get_prop(scope, fe, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return true;
    }
    let mut cur = get_prop(scope, fe, "parentNode");
    for _ in 0..512 {
        let Some(cv) = cur.filter(|v| v.is_object() && !v.is_null()) else {
            break;
        };
        let Ok(co) = Local::<v8::Object>::try_from(cv) else {
            break;
        };
        if get_prop(scope, co, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope)) {
            return true;
        }
        cur = get_prop(scope, co, "parentNode");
    }
    false
}
