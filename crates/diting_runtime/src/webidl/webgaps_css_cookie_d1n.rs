//! Phase D1n-3b: Native `Highlight`, `HighlightRegistry`, `CSS.highlights`,
//! `CSS.paintWorklet`, `CSSStyleValue.prototype.toString`, and `CookieStore`
//! (`web_api_gaps.js` part 3), plus top-level `install_web_api_gaps`.

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::webgaps_core_d1n::install_webgaps_core;
use super::webgaps_rtc_d1n::install_webgaps_rtc;
use super::webrtc_media_d1n::{lift_slot, mk_op, read_op_arr};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn webgaps_css_cookie_external_refs() -> [RawCb; 8] {
    [
        cb_hl_ctor,
        cb_hl_member,
        cb_reg_member,
        cb_css_style_val_tostr,
        cb_cookie_method,
        cb_cookie_onchange,
        cb_hl_foreach_step,
        cb_reg_foreach_step,
    ]
}

fn throw_type_err(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let s = v8_str(scope, msg);
    let e = v8::Exception::type_error(scope, s);
    scope.throw_exception(e);
}

fn new_weak_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ctor =
        get_prop(scope, global, "WeakSet").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    ctor.new_instance(scope, &[])
}

fn ws_has(
    scope: &mut v8::PinScope<'_, '_>,
    ws: Local<'_, v8::Object>,
    v: Local<'_, v8::Value>,
) -> bool {
    if v.is_null_or_undefined() || (!v.is_object() && !v.is_function()) {
        return false;
    }
    call_method(scope, ws, "has", &[v]).is_some_and(|r| r.boolean_value(scope))
}

fn is_abstract_range(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'_, v8::Value>,
) -> bool {
    let Ok(vo) = Local::<v8::Object>::try_from(v) else {
        return false;
    };
    let Some(abs) = get_prop(scope, global, "AbstractRange")
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    else {
        return false;
    };
    vo.instance_of(scope, abs).unwrap_or(false)
}

fn is_highlight(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'_, v8::Value>,
) -> bool {
    let Ok(vo) = Local::<v8::Object>::try_from(v) else {
        return false;
    };
    let Some(hc) =
        get_prop(scope, global, "Highlight").and_then(|x| Local::<v8::Object>::try_from(x).ok())
    else {
        return false;
    };
    vo.instance_of(scope, hc).unwrap_or(false)
}

fn hset<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hls_wm: Local<'_, v8::Object>,
    obj: Local<'_, v8::Value>,
) -> Local<'s, v8::Set> {
    if let Some(s) = wm_get(scope, hls_wm, obj).and_then(|v| Local::<v8::Set>::try_from(v).ok()) {
        return s;
    }
    let s = v8::Set::new(scope);
    wm_set(scope, hls_wm, obj, s.into());
    s
}

fn rmap<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    reg_wm: Local<'_, v8::Object>,
    obj: Local<'_, v8::Value>,
) -> Local<'s, v8::Map> {
    if let Some(m) = wm_get(scope, reg_wm, obj).and_then(|v| Local::<v8::Map>::try_from(v).ok()) {
        return m;
    }
    let m = v8::Map::new(scope);
    wm_set(scope, reg_wm, obj, m.into());
    m
}

// st layout: [0]=RBRAND(WeakSet), [1]=HBRAND(WeakSet), [2]=REGM(WeakMap), [3]=HLS(WeakMap), [4]=HPRIO(WeakMap)

unsafe extern "C" fn cb_hl_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.new_target().is_undefined() {
        throw_type_err(
            scope,
            "Failed to construct 'Highlight': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let Some(st) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    for i in 0..args.length() {
        if !is_abstract_range(scope, global, args.get(i)) {
            throw_type_err(
                scope,
                &format!(
                    "Failed to construct 'Highlight': parameter {} is not of type 'AbstractRange'.",
                    i + 1
                ),
            );
            return;
        }
    }
    let (Some(refl), Some(obj_ctor), Some(hbrand), Some(hls_wm)) = (
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, global, "Object"),
        st.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        st.get_index(scope, 3)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let empty_a = v8::Array::new(scope, 0);
    let Some(o) = call_method(
        scope,
        refl,
        "construct",
        &[obj_ctor, empty_a.into(), args.new_target()],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
        return;
    };
    let _ = call_method(scope, hbrand, "add", &[o.into()]);
    let s = hset(scope, hls_wm, o.into());
    for i in 0..args.length() {
        let _ = s.add(scope, args.get(i));
    }
    rv.set(o.into());
}

unsafe extern "C" fn cb_hl_foreach_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(cb), Some(ta), Some(reg)) = (
        cfg.get_index(scope, 0)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        cfg.get_index(scope, 1),
        cfg.get_index(scope, 2),
    ) else {
        return;
    };
    let v = args.get(0);
    let _ = cb.call(scope, ta, &[v, v, reg]);
}

unsafe extern "C" fn cb_hl_member(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some((st, op)) = read_op_arr(scope, args.data()) else {
        return;
    };
    let (Some(hbrand), Some(hls_wm), Some(hprio_wm)) = (
        st.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        st.get_index(scope, 3)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        st.get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let this_v: Local<v8::Value> = args.this().into();
    if !ws_has(scope, hbrand, this_v) {
        throw_type_err(scope, "Illegal invocation");
        return;
    }
    let global = scope.get_current_context().global(scope);
    let req_arg = |sc: &mut v8::PinScope<'_, '_>, m: &str| -> bool {
        if args.length() < 1 {
            throw_type_err(
                sc,
                &format!(
                    "Failed to execute '{m}' on 'Highlight': 1 argument required, but only 0 present."
                ),
            );
            return false;
        }
        true
    };
    match op {
        0 => {
            if !req_arg(scope, "add") {
                return;
            }
            if !is_abstract_range(scope, global, args.get(0)) {
                throw_type_err(
                    scope,
                    "Failed to execute 'add' on 'Highlight': parameter 1 is not of type 'AbstractRange'.",
                );
                return;
            }
            let s = hset(scope, hls_wm, this_v);
            let _ = s.add(scope, args.get(0));
            rv.set(this_v);
        }
        1 => {
            if !req_arg(scope, "has") {
                return;
            }
            if !is_abstract_range(scope, global, args.get(0)) {
                throw_type_err(
                    scope,
                    "Failed to execute 'has' on 'Highlight': parameter 1 is not of type 'AbstractRange'.",
                );
                return;
            }
            let s = hset(scope, hls_wm, this_v);
            let has = s.has(scope, args.get(0)).unwrap_or(false);
            rv.set(v8::Boolean::new(scope, has).into());
        }
        2 => {
            if !req_arg(scope, "delete") {
                return;
            }
            if !is_abstract_range(scope, global, args.get(0)) {
                throw_type_err(
                    scope,
                    "Failed to execute 'delete' on 'Highlight': parameter 1 is not of type 'AbstractRange'.",
                );
                return;
            }
            let s = hset(scope, hls_wm, this_v);
            let del = s.delete(scope, args.get(0)).unwrap_or(false);
            rv.set(v8::Boolean::new(scope, del).into());
        }
        3 => {
            hset(scope, hls_wm, this_v).clear();
        }
        4..=6 => {
            let s = hset(scope, hls_wm, this_v);
            let mname = match op {
                4 => "keys",
                5 => "values",
                _ => "entries",
            };
            if let Some(it) = call_method(scope, s.into(), mname, &[]) {
                rv.set(it);
            }
        }
        7 => {
            if !req_arg(scope, "forEach") {
                return;
            }
            let s = hset(scope, hls_wm, this_v);
            let cfg = v8::Array::new(scope, 3);
            cfg.set_index(scope, 0, args.get(0));
            cfg.set_index(scope, 1, args.get(1));
            cfg.set_index(scope, 2, this_v);
            if let Some(step) = make_native_fn(scope, cb_hl_foreach_step, "", 1, Some(cfg.into())) {
                let _ = call_method(scope, s.into(), "forEach", &[step.into()]);
            }
        }
        8 => {
            let sz = hset(scope, hls_wm, this_v).size() as u32;
            rv.set(v8::Integer::new_from_unsigned(scope, sz).into());
        }
        9 => {
            let p = wm_get(scope, hprio_wm, this_v)
                .filter(|v| !v.is_null_or_undefined())
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            rv.set(p);
        }
        10 => {
            let Some(i) = args.get(0).int32_value(scope) else {
                return;
            };
            let iv = v8::Integer::new(scope, i);
            wm_set(scope, hprio_wm, this_v, iv.into());
        }
        11 => rv.set(v8_str(scope, "highlight").into()),
        12 => {} // type setter no-op
        _ => {}
    }
}

unsafe extern "C" fn cb_reg_foreach_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(cb), Some(ta), Some(reg)) = (
        cfg.get_index(scope, 0)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        cfg.get_index(scope, 1),
        cfg.get_index(scope, 2),
    ) else {
        return;
    };
    let _ = cb.call(scope, ta, &[args.get(0), args.get(1), reg]);
}

unsafe extern "C" fn cb_reg_member(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some((st, op)) = read_op_arr(scope, args.data()) else {
        return;
    };
    let (Some(rbrand), Some(reg_wm)) = (
        st.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        st.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let this_v: Local<v8::Value> = args.this().into();
    // Note: in `web_api_gaps.js:560`, `rEntries` doesn't check RBRAND before calling rmap(this).entries(),
    // while `rmeth` and `rSize` DO check RBRAND! Match exact semantics:
    if op != 9 && !ws_has(scope, rbrand, this_v) {
        throw_type_err(scope, "Illegal invocation");
        return;
    }
    let global = scope.get_current_context().global(scope);
    let req_n = |sc: &mut v8::PinScope<'_, '_>, m: &str, nreq: i32| -> bool {
        if args.length() < nreq {
            let s = if nreq > 1 { "s" } else { "" };
            throw_type_err(
                sc,
                &format!(
                    "Failed to execute '{m}' on 'HighlightRegistry': {nreq} argument{s} required, but only {} present.",
                    args.length()
                ),
            );
            return false;
        }
        true
    };
    match op {
        0 => {
            // set(k, v)
            if !req_n(scope, "set", 2) {
                return;
            }
            if !is_highlight(scope, global, args.get(1)) {
                throw_type_err(
                    scope,
                    "Failed to execute 'set' on 'HighlightRegistry': parameter 2 is not of type 'Highlight'.",
                );
                return;
            }
            let ks = args.get(0).to_rust_string_lossy(scope);
            let kv = v8_str(scope, &ks);
            let m = rmap(scope, reg_wm, this_v);
            let _ = m.set(scope, kv.into(), args.get(1));
            rv.set(this_v);
        }
        1 => {
            if !req_n(scope, "get", 1) {
                return;
            }
            let ks = args.get(0).to_rust_string_lossy(scope);
            let kv = v8_str(scope, &ks);
            let m = rmap(scope, reg_wm, this_v);
            if let Some(v) = m.get(scope, kv.into()) {
                rv.set(v);
            }
        }
        2 => {
            if !req_n(scope, "has", 1) {
                return;
            }
            let ks = args.get(0).to_rust_string_lossy(scope);
            let kv = v8_str(scope, &ks);
            let m = rmap(scope, reg_wm, this_v);
            let has = m.has(scope, kv.into()).unwrap_or(false);
            rv.set(v8::Boolean::new(scope, has).into());
        }
        3 => {
            if !req_n(scope, "delete", 1) {
                return;
            }
            let ks = args.get(0).to_rust_string_lossy(scope);
            let kv = v8_str(scope, &ks);
            let m = rmap(scope, reg_wm, this_v);
            let del = m.delete(scope, kv.into()).unwrap_or(false);
            rv.set(v8::Boolean::new(scope, del).into());
        }
        4 => {
            rmap(scope, reg_wm, this_v).clear();
        }
        5 | 6 | 9 => {
            let m = rmap(scope, reg_wm, this_v);
            let mname = match op {
                5 => "keys",
                6 => "values",
                _ => "entries",
            };
            if let Some(it) = call_method(scope, m.into(), mname, &[]) {
                rv.set(it);
            }
        }
        7 => {
            if !req_n(scope, "forEach", 1) {
                return;
            }
            let m = rmap(scope, reg_wm, this_v);
            let cfg = v8::Array::new(scope, 3);
            cfg.set_index(scope, 0, args.get(0));
            cfg.set_index(scope, 1, args.get(1));
            cfg.set_index(scope, 2, this_v);
            if let Some(step) = make_native_fn(scope, cb_reg_foreach_step, "", 2, Some(cfg.into()))
            {
                let _ = call_method(scope, m.into(), "forEach", &[step.into()]);
            }
        }
        8 => {
            if !req_n(scope, "highlightsFromPoint", 2) {
                return;
            }
            rv.set(v8::Array::new(scope, 0).into());
        }
        10 => {
            let sz = rmap(scope, reg_wm, this_v).size() as u32;
            rv.set(v8::Integer::new_from_unsigned(scope, sz).into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_css_style_val_tostr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if let (Some(u), Some(v)) = (
        get_prop(scope, this, "_u").filter(|x| !x.is_undefined()),
        get_prop(scope, this, "_v").filter(|x| !x.is_undefined()),
    ) {
        let us = u.to_rust_string_lossy(scope);
        let vs = v.to_rust_string_lossy(scope);
        let out = if us == "number" {
            vs
        } else if us == "percent" {
            format!("{vs}%")
        } else {
            format!("{vs}{us}")
        };
        rv.set(v8_str(scope, &out).into());
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(ts) = get_prop(scope, global, "Object")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| get_prop(scope, p, "toString"))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(r) = ts.call(scope, this.into(), &[]) {
            rv.set(r);
        }
    }
}

// ---- CookieStore ----

fn promise_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let p =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, p, "resolve", &[val])
}

fn promise_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let p =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, p, "reject", &[err])
}

fn match_cookies<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    let raw = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "cookie"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let want: Option<String> = if arg.is_null_or_undefined() {
        None
    } else if arg.is_string() {
        Some(arg.to_rust_string_lossy(scope))
    } else if let Ok(ao) = Local::<v8::Object>::try_from(arg) {
        let mut caught = None;
        let w = {
            v8::tc_scope!(let tc, scope);
            let nv = get_prop(tc, ao, "name");
            if let Some(ex) = tc.exception() {
                caught = Some(ex);
                tc.reset();
                None
            } else if let Some(nv) = nv.filter(|v| !v.is_undefined()) {
                let s = nv.to_string(tc);
                if let Some(ex) = tc.exception() {
                    caught = Some(ex);
                    tc.reset();
                    None
                } else {
                    s.map(|x| x.to_rust_string_lossy(tc))
                }
            } else {
                None
            }
        };
        if let Some(ex) = caught {
            scope.throw_exception(ex);
            return None;
        }
        w
    } else {
        Some(arg.to_rust_string_lossy(scope))
    };

    let out = v8::Array::new(scope, 0);
    if raw.is_empty() {
        return Some(out);
    }
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let f = v8::Boolean::new(scope, false);
    let slash = v8_str(scope, "/");
    let lax = v8_str(scope, "lax");
    let mut oi = 0u32;
    for part in raw.split(';') {
        let s = part.trim();
        if s.is_empty() {
            continue;
        }
        let (name, value) = match s.find('=') {
            Some(eq) => (s[..eq].trim(), s[eq + 1..].trim()),
            None => ("", s),
        };
        if want.as_deref().is_some_and(|w| w != name) {
            continue;
        }
        let c = v8::Object::new(scope);
        let nv = v8_str(scope, name);
        let vv = v8_str(scope, value);
        set_prop(scope, c, "domain", null_v);
        set_prop(scope, c, "expires", null_v);
        set_prop(scope, c, "name", nv.into());
        set_prop(scope, c, "partitioned", f.into());
        set_prop(scope, c, "path", slash.into());
        set_prop(scope, c, "sameSite", lax.into());
        set_prop(scope, c, "value", vv.into());
        out.set_index(scope, oi, c.into());
        oi += 1;
    }
    Some(out)
}

unsafe extern "C" fn cb_cookie_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let op = args.data().int32_value(scope).unwrap_or(-1);
    match op {
        0 => {
            // delete(name)
            if args.length() < 1 {
                let m = v8_str(
                    scope,
                    "Failed to execute 'delete' on 'CookieStore': 1 argument required, but only 0 present.",
                );
                let err = v8::Exception::type_error(scope, m);
                if let Some(p) = promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            }
            let mut caught: Option<Local<v8::Value>> = None;
            {
                v8::tc_scope!(let tc, scope);
                let a0 = args.get(0);
                let (n, path, domain) = if !a0.is_null() && a0.is_object() {
                    if let Ok(ao) = Local::<v8::Object>::try_from(a0) {
                        let n = get_prop(tc, ao, "name")
                            .filter(|v| !v.is_null_or_undefined())
                            .and_then(|v| v.to_string(tc))
                            .map(|s| s.to_rust_string_lossy(tc))
                            .unwrap_or_default();
                        let p = get_prop(tc, ao, "path")
                            .filter(|v| v.boolean_value(tc))
                            .and_then(|v| v.to_string(tc))
                            .map(|s| s.to_rust_string_lossy(tc))
                            .unwrap_or_else(|| "/".to_string());
                        let d = get_prop(tc, ao, "domain")
                            .filter(|v| v.boolean_value(tc))
                            .and_then(|v| v.to_string(tc))
                            .map(|s| format!("; domain={}", s.to_rust_string_lossy(tc)))
                            .unwrap_or_default();
                        (n, p, d)
                    } else {
                        (String::new(), "/".to_string(), String::new())
                    }
                } else {
                    let n = a0
                        .to_string(tc)
                        .map(|s| s.to_rust_string_lossy(tc))
                        .unwrap_or_default();
                    (n, "/".to_string(), String::new())
                };
                if let Some(ex) = tc.exception() {
                    caught = Some(ex);
                    tc.reset();
                } else if let Some(doc) = get_prop(tc, global, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let line =
                        format!("{n}=; expires=Thu, 01 Jan 1970 00:00:00 GMT; path={path}{domain}");
                    let lv = v8_str(tc, &line);
                    set_prop(tc, doc, "cookie", lv.into());
                    if let Some(ex) = tc.exception() {
                        caught = Some(ex);
                        tc.reset();
                    }
                }
            }
            if let Some(e) = caught {
                if let Some(p) = promise_reject(scope, global, e) {
                    rv.set(p);
                }
            } else {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                if let Some(p) = promise_resolve(scope, global, undef) {
                    rv.set(p);
                }
            }
        }
        1 | 2 => {
            // get(name) / getAll(name)
            let mut caught: Option<Local<v8::Value>> = None;
            let hits = {
                v8::tc_scope!(let tc, scope);
                let h = match_cookies(tc, global, args.get(0));
                if let Some(ex) = tc.exception() {
                    caught = Some(ex);
                    tc.reset();
                    None
                } else {
                    h
                }
            };
            if let Some(e) = caught {
                if let Some(p) = promise_reject(scope, global, e) {
                    rv.set(p);
                }
            } else if let Some(arr) = hits {
                let val: Local<v8::Value> = if op == 1 {
                    if arr.length() > 0 {
                        arr.get_index(scope, 0)
                            .unwrap_or_else(|| v8::null(scope).into())
                    } else {
                        v8::null(scope).into()
                    }
                } else {
                    arr.into()
                };
                if let Some(p) = promise_resolve(scope, global, val) {
                    rv.set(p);
                }
            }
        }
        3 => {
            // set(name, value)
            if args.length() < 1 {
                let m = v8_str(
                    scope,
                    "Failed to execute 'set' on 'CookieStore': 1 argument required, but only 0 present.",
                );
                let err = v8::Exception::type_error(scope, m);
                if let Some(p) = promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            }
            let a0 = args.get(0);
            let is_obj = !a0.is_null() && a0.is_object();
            if !is_obj && args.length() < 2 {
                let m = v8_str(
                    scope,
                    "Failed to execute 'set' on 'CookieStore': 2 arguments required, but only 1 present.",
                );
                let err = v8::Exception::type_error(scope, m);
                if let Some(p) = promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            }
            let mut caught: Option<Local<v8::Value>> = None;
            {
                v8::tc_scope!(let tc, scope);
                let mut pair = if is_obj {
                    if let Ok(ao) = Local::<v8::Object>::try_from(a0) {
                        let n = get_prop(tc, ao, "name")
                            .filter(|v| !v.is_null_or_undefined())
                            .and_then(|v| v.to_string(tc))
                            .map(|s| s.to_rust_string_lossy(tc))
                            .unwrap_or_default();
                        let val = get_prop(tc, ao, "value")
                            .filter(|v| !v.is_null_or_undefined())
                            .and_then(|v| v.to_string(tc))
                            .map(|s| s.to_rust_string_lossy(tc))
                            .unwrap_or_default();
                        let mut p = format!("{n}={val}");
                        if let Some(exp) =
                            get_prop(tc, ao, "expires").filter(|v| !v.is_null_or_undefined())
                        {
                            if let Some(en) = exp.number_value(tc).filter(|x| !x.is_nan()) {
                                if let Some(dc) = get_prop(tc, global, "Date")
                                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                                {
                                    let env = v8::Number::new(tc, en);
                                    if let Some(d_obj) = dc.new_instance(tc, &[env.into()]) {
                                        if call_method(tc, d_obj, "getTime", &[])
                                            .and_then(|v| v.number_value(tc))
                                            .is_some_and(|t| !t.is_nan())
                                        {
                                            if let Some(utc) =
                                                call_method(tc, d_obj, "toUTCString", &[])
                                            {
                                                p.push_str("; expires=");
                                                p.push_str(&utc.to_rust_string_lossy(tc));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        let path = get_prop(tc, ao, "path")
                            .filter(|v| v.boolean_value(tc))
                            .and_then(|v| v.to_string(tc))
                            .map(|s| s.to_rust_string_lossy(tc))
                            .unwrap_or_else(|| "/".to_string());
                        p.push_str("; path=");
                        p.push_str(&path);
                        if let Some(dom) = get_prop(tc, ao, "domain")
                            .filter(|v| v.boolean_value(tc))
                            .and_then(|v| v.to_string(tc))
                        {
                            p.push_str("; domain=");
                            p.push_str(&dom.to_rust_string_lossy(tc));
                        }
                        if let Some(ss) = get_prop(tc, ao, "sameSite")
                            .filter(|v| v.boolean_value(tc))
                            .and_then(|v| v.to_string(tc))
                        {
                            p.push_str("; samesite=");
                            p.push_str(&ss.to_rust_string_lossy(tc));
                        }
                        p
                    } else {
                        String::new()
                    }
                } else {
                    let n = a0
                        .to_string(tc)
                        .map(|s| s.to_rust_string_lossy(tc))
                        .unwrap_or_default();
                    let v = args
                        .get(1)
                        .to_string(tc)
                        .map(|s| s.to_rust_string_lossy(tc))
                        .unwrap_or_default();
                    format!("{n}={v}; path=/")
                };
                if let Some(ex) = tc.exception() {
                    caught = Some(ex);
                    tc.reset();
                } else if let Some(doc) = get_prop(tc, global, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let pv = v8_str(tc, &pair);
                    let _ = &mut pair;
                    set_prop(tc, doc, "cookie", pv.into());
                    if let Some(ex) = tc.exception() {
                        caught = Some(ex);
                        tc.reset();
                    }
                }
            }
            if let Some(e) = caught {
                if let Some(p) = promise_reject(scope, global, e) {
                    rv.set(p);
                }
            } else {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                if let Some(p) = promise_resolve(scope, global, undef) {
                    rv.set(p);
                }
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_cookie_onchange(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(ps) = lift_slot(scope, global, this) else {
        return;
    };
    if args.data().int32_value(scope).unwrap_or(0) == 0 {
        let v = get_prop(scope, ps, "_onchange")
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::null(scope).into());
        rv.set(v);
    } else {
        let v = args.get(0);
        let fn_val: Local<v8::Value> = if v.is_function() {
            v
        } else {
            v8::null(scope).into()
        };
        let ch_s = v8_str(scope, "change");
        if let Some(old) = get_prop(scope, ps, "_onchange").filter(|x| x.boolean_value(scope)) {
            if get_prop(scope, this, "removeEventListener").is_some_and(|x| x.is_function()) {
                let _ = call_method(scope, this, "removeEventListener", &[ch_s.into(), old]);
            }
        }
        set_prop(scope, ps, "_onchange", fn_val);
        if fn_val.is_function()
            && get_prop(scope, this, "addEventListener").is_some_and(|x| x.is_function())
        {
            let _ = call_method(scope, this, "addEventListener", &[ch_s.into(), fn_val]);
        }
    }
}

fn install_css_highlights_and_cookiestore(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if get_prop(scope, global, "CSS").is_some_and(|v| v.boolean_value(scope)) {
        if let (
            Some(rbrand),
            Some(hbrand),
            Some(regm),
            Some(hls),
            Some(hprio),
            Some(orig_h),
            Some(oc),
            Some(refl),
        ) = (
            new_weak_set(scope, global),
            new_weak_set(scope, global),
            new_weak_map(scope, global),
            new_weak_map(scope, global),
            new_weak_map(scope, global),
            get_prop(scope, global, "Highlight")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) {
            let st = v8::Array::new(scope, 5);
            st.set_index(scope, 0, rbrand.into());
            st.set_index(scope, 1, hbrand.into());
            st.set_index(scope, 2, regm.into());
            st.set_index(scope, 3, hls.into());
            st.set_index(scope, 4, hprio.into());
            let slot = alloc_patch_slot(scope, global, st.into());

            if let (Some(hp), Some(w_ctor)) = (
                get_prop(scope, orig_h, "prototype")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                v8::Function::builder_raw(cb_hl_ctor)
                    .data(slot)
                    .length(0)
                    .build(scope),
            ) {
                let nk = v8_str(scope, "name");
                let nv = v8_str(scope, "Highlight");
                let _ = w_ctor.define_own_property(
                    scope,
                    nk.into(),
                    nv.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
                let pk = v8_str(scope, "prototype");
                let _ = w_ctor.define_own_property(
                    scope,
                    pk.into(),
                    hp.into(),
                    PropertyAttribute::READ_ONLY
                        | PropertyAttribute::DONT_ENUM
                        | PropertyAttribute::DONT_DELETE,
                );
                if let Some(own_keys) = call_method(scope, refl, "ownKeys", &[orig_h.into()])
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    for i in 0..own_keys.length() {
                        if let Some(k) = own_keys.get_index(scope, i) {
                            if k.is_string() {
                                let ks = k.to_rust_string_lossy(scope);
                                if ks == "length" || ks == "name" || ks == "prototype" {
                                    continue;
                                }
                            }
                            if let Some(ds) = call_method(
                                scope,
                                oc,
                                "getOwnPropertyDescriptor",
                                &[orig_h.into(), k],
                            ) {
                                v8::tc_scope!(let tc, scope);
                                let _ =
                                    call_method(tc, oc, "defineProperty", &[w_ctor.into(), k, ds]);
                            }
                        }
                    }
                }
                if let Some(op) = call_method(scope, oc, "getPrototypeOf", &[orig_h.into()]) {
                    let _ = call_method(scope, oc, "setPrototypeOf", &[w_ctor.into(), op]);
                }
                let ck = v8_str(scope, "constructor");
                let _ = hp.define_own_property(
                    scope,
                    ck.into(),
                    w_ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                let _ = call_global(scope, global, "_markNative", &[w_ctor.into()]);
                let hgk = v8_str(scope, "Highlight");
                let _ = global.define_own_property(
                    scope,
                    hgk.into(),
                    w_ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );

                for (name, nreq, op) in [
                    ("add", 1, 0),
                    ("has", 1, 1),
                    ("delete", 1, 2),
                    ("clear", 0, 3),
                    ("keys", 0, 4),
                    ("values", 0, 5),
                    ("entries", 0, 6),
                    ("forEach", 1, 7),
                ] {
                    let os = mk_op(scope, global, slot, op);
                    if let Some(f) = make_native_fn(scope, cb_hl_member, name, nreq, Some(os)) {
                        let _ = call_global(scope, global, "_markNative", &[f.into()]);
                        set_prop(scope, hp, name, f.into());
                    }
                }
                for (name, gop, sop) in [
                    ("size", 8, None),
                    ("priority", 9, Some(10)),
                    ("type", 11, Some(12)),
                ] {
                    let gos = mk_op(scope, global, slot, gop);
                    if let Some(gf) = make_native_fn(scope, cb_hl_member, name, 0, Some(gos)) {
                        let _ = call_global(scope, global, "_markNative", &[gf.into()]);
                        let sf = sop.and_then(|so| {
                            let sos = mk_op(scope, global, slot, so);
                            let f = make_native_fn(scope, cb_hl_member, name, 1, Some(sos))?;
                            let _ = call_global(scope, global, "_markNative", &[f.into()]);
                            Some(f)
                        });
                        def_acc_on(scope, global, hp, name, gf, sf);
                    }
                }
                if let Some(vals) = get_prop(scope, hp, "values") {
                    let it_sym = v8::Symbol::get_iterator(scope);
                    let _ = hp.define_own_property(
                        scope,
                        it_sym.into(),
                        vals,
                        PropertyAttribute::DONT_ENUM,
                    );
                }
            }

            // HighlightRegistry
            if let Some(rp) = get_prop(scope, global, "HighlightRegistry")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                for (name, nreq, op) in [
                    ("set", 2, 0),
                    ("get", 1, 1),
                    ("has", 1, 2),
                    ("delete", 1, 3),
                    ("clear", 0, 4),
                    ("keys", 0, 5),
                    ("values", 0, 6),
                    ("forEach", 1, 7),
                    ("highlightsFromPoint", 2, 8),
                ] {
                    let os = mk_op(scope, global, slot, op);
                    if let Some(f) = make_native_fn(scope, cb_reg_member, name, nreq, Some(os)) {
                        let _ = call_global(scope, global, "_markNative", &[f.into()]);
                        set_prop(scope, rp, name, f.into());
                    }
                }
                let eos = mk_op(scope, global, slot, 9);
                if let Some(ef) = make_native_fn(scope, cb_reg_member, "entries", 0, Some(eos)) {
                    let _ = call_global(scope, global, "_markNative", &[ef.into()]);
                    set_prop(scope, rp, "entries", ef.into());
                    let it_sym = v8::Symbol::get_iterator(scope);
                    let _ = rp.define_own_property(
                        scope,
                        it_sym.into(),
                        ef.into(),
                        PropertyAttribute::DONT_ENUM,
                    );
                }
                let sos = mk_op(scope, global, slot, 10);
                if let Some(gf) = make_native_fn(scope, cb_reg_member, "size", 0, Some(sos)) {
                    let _ = call_global(scope, global, "_markNative", &[gf.into()]);
                    def_acc_on(scope, global, rp, "size", gf, None);
                }

                if let (Some(css), Some(reg_inst)) = (
                    get_prop(scope, global, "CSS")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    call_method(scope, oc, "create", &[rp.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ) {
                    let _ = call_method(scope, rbrand, "add", &[reg_inst.into()]);
                    let _ = rmap(scope, regm, reg_inst.into());
                    set_prop(scope, css, "highlights", reg_inst.into());
                    if let Some(wp) = get_prop(scope, global, "Worklet")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|c| get_prop(scope, c, "prototype"))
                    {
                        if let Some(pw) = call_method(scope, oc, "create", &[wp]) {
                            set_prop(scope, css, "paintWorklet", pw);
                        }
                    }
                }
            }
            if let Some(csvp) = get_prop(scope, global, "CSSStyleValue")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(tf) = make_native_fn(scope, cb_css_style_val_tostr, "toString", 0, None)
                {
                    set_prop(scope, csvp, "toString", tf.into());
                }
            }
        }
    }

    // CookieStore
    if let Some(cs_ctor) =
        get_prop(scope, global, "CookieStore").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(p) = get_prop(scope, cs_ctor, "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(keys) = p.get_own_property_names(
                scope,
                v8::GetPropertyNamesArgs {
                    property_filter: v8::PropertyFilter::ALL_PROPERTIES,
                    ..Default::default()
                },
            ) {
                for i in 0..keys.length() {
                    if let Some(k) = keys.get_index(scope, i) {
                        v8::tc_scope!(let tc, scope);
                        p.delete(tc, k);
                    }
                }
            }
            for (name, len, op) in [
                ("delete", 1, 0),
                ("get", 0, 1),
                ("getAll", 0, 2),
                ("set", 1, 3),
            ] {
                let ov = v8::Integer::new(scope, op);
                if let Some(f) = make_native_fn(scope, cb_cookie_method, name, len, Some(ov.into()))
                {
                    let _ = call_global(scope, global, "_markNative", &[f.into()]);
                    set_prop(scope, p, name, f.into());
                }
            }
            let ck = v8_str(scope, "constructor");
            let _ = p.define_own_property(
                scope,
                ck.into(),
                cs_ctor.into(),
                PropertyAttribute::DONT_ENUM,
            );
            let z = v8::Integer::new(scope, 0);
            let one = v8::Integer::new(scope, 1);
            if let (Some(gf), Some(sf)) = (
                make_native_fn(scope, cb_cookie_onchange, "get onchange", 0, Some(z.into())),
                make_native_fn(
                    scope,
                    cb_cookie_onchange,
                    "set onchange",
                    1,
                    Some(one.into()),
                ),
            ) {
                let _ = call_global(scope, global, "_markNative", &[gf.into()]);
                let _ = call_global(scope, global, "_markNative", &[sf.into()]);
                def_acc_on(scope, global, p, "onchange", gf, Some(sf));
            }
        }
    }
}

pub fn install_web_api_gaps(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    install_webgaps_core(scope, global);
    install_webgaps_rtc(scope, global);
    install_css_highlights_and_cookiestore(scope, global);
}
