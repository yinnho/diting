//! Sub-object methods and async callbacks for `navigator_persona_d1m.rs` (Phase D1m-2).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::finalize_window::make_native_fn;
use super::navigator_persona_d1m::mk_fn;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub(super) fn promise_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let p_ctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let res =
        get_prop(scope, p_ctor, "resolve").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    res.call(scope, p_ctor.into(), &[val])
}

pub(super) fn promise_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    err: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let p_ctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let rej =
        get_prop(scope, p_ctor, "reject").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    rej.call(scope, p_ctor.into(), &[err])
}

pub(super) fn new_dom_exception<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    msg: &str,
    name: Option<&str>,
) -> Local<'s, v8::Value> {
    if let Some(ctor) = get_prop(scope, global, "DOMException")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let m = v8_str(scope, msg);
        let inst = if let Some(n) = name {
            let nv = v8_str(scope, n);
            ctor.new_instance(scope, &[m.into(), nv.into()])
        } else {
            ctor.new_instance(scope, &[m.into()])
        };
        if let Some(o) = inst {
            return o.into();
        }
    }
    let m = v8_str(scope, msg);
    v8::Exception::error(scope, m)
}

pub(super) fn new_type_error<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    msg: &str,
) -> Local<'s, v8::Value> {
    let m = v8_str(scope, msg);
    v8::Exception::type_error(scope, m)
}

pub(super) fn fp_rand(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    seed: i32,
) -> f64 {
    let sv = v8::Integer::new(scope, seed);
    call_global(scope, global, "_fpRand", &[sv.into()])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.5)
}

pub(super) fn dir_scope(url: &str) -> String {
    match url.rfind('/') {
        Some(i) => url[..=i].to_string(),
        None => url.to_string(),
    }
}

pub(super) fn is_js_mime(ct: &str) -> bool {
    let base = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "application/javascript"
            | "application/x-javascript"
            | "application/ecmascript"
            | "application/x-ecmascript"
            | "text/javascript"
            | "text/x-javascript"
            | "text/ecmascript"
            | "text/x-ecmascript"
    )
}

pub(super) fn make_sw_registration<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    scope_url: &str,
) -> Local<'s, v8::Object> {
    let obj = v8::Object::new(scope);
    let sv = v8_str(scope, scope_url);
    let imp = v8_str(scope, "imports");
    let null_v = v8::null(scope);
    set_prop(scope, obj, "scope", sv.into());
    set_prop(scope, obj, "updateViaCache", imp.into());
    set_prop(scope, obj, "active", null_v.into());
    set_prop(scope, obj, "installing", null_v.into());
    set_prop(scope, obj, "waiting", null_v.into());
    let f_upd = mk_fn(scope, cb_sub_method, "update", 0, 1);
    let f_unr = mk_fn(scope, cb_sub_method, "unregister", 0, 2);
    let f_add = mk_fn(scope, cb_sub_method, "addEventListener", 0, 0);
    let f_rem = mk_fn(scope, cb_sub_method, "removeEventListener", 0, 0);
    let f_dis = mk_fn(scope, cb_sub_method, "dispatchEvent", 0, 3);
    set_prop(scope, obj, "update", f_upd.into());
    set_prop(scope, obj, "unregister", f_unr.into());
    set_prop(scope, obj, "addEventListener", f_add.into());
    set_prop(scope, obj, "removeEventListener", f_rem.into());
    set_prop(scope, obj, "dispatchEvent", f_dis.into());
    let global = scope.get_current_context().global(scope);
    super::service_worker_fetch_d2::attach_sw_reg_managers(scope, global, obj);
    obj
}

pub(super) unsafe extern "C" fn cb_sub_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);

    match kind {
        0 => {}
        1 => {
            let u = v8::undefined(scope);
            if let Some(p) = promise_resolve(scope, global, u.into()) {
                rv.set(p);
            }
        }
        2 => {
            let t = v8::Boolean::new(scope, true);
            if let Some(p) = promise_resolve(scope, global, t.into()) {
                rv.set(p);
            }
        }
        3 => rv.set(v8::Boolean::new(scope, false).into()),
        4 => {
            let f = v8::Boolean::new(scope, false);
            if let Some(p) = promise_resolve(scope, global, f.into()) {
                rv.set(p);
            }
        }
        5 => {
            let n = v8::null(scope);
            if let Some(p) = promise_resolve(scope, global, n.into()) {
                rv.set(p);
            }
        }
        6 => {
            let s = v8_str(scope, "");
            if let Some(p) = promise_resolve(scope, global, s.into()) {
                rv.set(p);
            }
        }
        7 => {
            let o = v8::Object::new(scope);
            if let Some(p) = promise_resolve(scope, global, o.into()) {
                rv.set(p);
            }
        }
        8 => {
            let a = v8::Array::new(scope, 0);
            if let Some(p) = promise_resolve(scope, global, a.into()) {
                rv.set(p);
            }
        }
        9 => {
            let err =
                new_dom_exception(scope, global, "Permission denied.", Some("NotAllowedError"));
            if let Some(p) = promise_reject(scope, global, err) {
                rv.set(p);
            }
        }
        10 => {
            let err = new_dom_exception(scope, global, "NotAllowedError", None);
            if let Some(p) = promise_reject(scope, global, err) {
                rv.set(p);
            }
        }
        11 => {
            let lat = 50.1109 + (fp_rand(scope, global, 500) - 0.5) * 0.1;
            let lon = 8.6821 + (fp_rand(scope, global, 501) - 0.5) * 0.1;
            let acc = 10.0 + fp_rand(scope, global, 502) * 40.0;
            let a0 = v8::Number::new(scope, lat).into();
            let a1 = v8::Number::new(scope, lon).into();
            let a2 = v8::Number::new(scope, acc).into();
            let pos = call_global(
                scope,
                global,
                "__diting_makeGeolocationPosition",
                &[a0, a1, a2],
            )
            .unwrap_or_else(|| v8::undefined(scope).into());
            if let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) {
                let _ = cb.call(scope, global.into(), &[pos]);
            }
        }
        12 => {
            if let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) {
                let lat = 50.1109 + (fp_rand(scope, global, 503) - 0.5) * 0.1;
                let lon = 8.6821 + (fp_rand(scope, global, 504) - 0.5) * 0.1;
                let acc = 10.0 + fp_rand(scope, global, 505) * 40.0;
                let a0 = v8::Number::new(scope, lat).into();
                let a1 = v8::Number::new(scope, lon).into();
                let a2 = v8::Number::new(scope, acc).into();
                let pos = call_global(
                    scope,
                    global,
                    "__diting_makeGeolocationPosition",
                    &[a0, a1, a2],
                )
                .unwrap_or_else(|| v8::undefined(scope).into());
                let _ = cb.call(scope, global.into(), &[pos]);
            }
            rv.set(v8::Integer::new(scope, 0).into());
        }
        13 => {
            if let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) {
                let a0 = v8::Number::new(scope, 0.0).into();
                let a1 = v8::Number::new(scope, 5_000_000_000.0).into();
                let _ = cb.call(scope, global.into(), &[a0, a1]);
            }
        }
        14 => {
            let devs = [
                ("default", "audioinput", "", "default"),
                ("comms", "audioinput", "", "comms"),
                ("default", "audiooutput", "", "default"),
                ("", "videoinput", "", ""),
            ];
            let arr = v8::Array::new(scope, devs.len() as i32);
            for (i, (id, kind_s, label, gid)) in devs.iter().enumerate() {
                let o = v8::Object::new(scope);
                let v0 = v8_str(scope, id);
                let v1 = v8_str(scope, kind_s);
                let v2 = v8_str(scope, label);
                let v3 = v8_str(scope, gid);
                set_prop(scope, o, "deviceId", v0.into());
                set_prop(scope, o, "kind", v1.into());
                set_prop(scope, o, "label", v2.into());
                set_prop(scope, o, "groupId", v3.into());
                arr.set_index(scope, i as u32, o.into());
            }
            if let Some(p) = promise_resolve(scope, global, arr.into()) {
                rv.set(p);
            }
        }
        15 => {
            let loc = get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let loc_href = loc
                .and_then(|l| get_prop(scope, l, "href"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let loc_origin = loc
                .and_then(|l| get_prop(scope, l, "origin"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let su_res = {
                v8::tc_scope!(let tc, scope);
                let lh = v8_str(tc, &loc_href);
                get_prop(tc, global, "URL")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|u| u.new_instance(tc, &[args.get(0), lh.into()]))
                    .map(|u| {
                        let href = get_prop(tc, u, "href")
                            .map(|v| v.to_rust_string_lossy(tc))
                            .unwrap_or_default();
                        let origin = get_prop(tc, u, "origin")
                            .map(|v| v.to_rust_string_lossy(tc))
                            .unwrap_or_default();
                        (href, origin)
                    })
            };
            let Some((su_href, su_origin)) = su_res else {
                let err = new_type_error(
                    scope,
                    "Failed to register a ServiceWorker: The URL is not valid.",
                );
                if let Some(p) = promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            };
            let mut scope_str = dir_scope(&su_href);
            if let Ok(opts) = Local::<v8::Object>::try_from(args.get(1)) {
                if let Some(sc_v) = get_prop(scope, opts, "scope") {
                    if sc_v.boolean_value(scope) {
                        let parsed = {
                            v8::tc_scope!(let tc, scope);
                            let lh = v8_str(tc, &loc_href);
                            get_prop(tc, global, "URL")
                                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                                .and_then(|u| u.new_instance(tc, &[sc_v, lh.into()]))
                                .and_then(|u| get_prop(tc, u, "href"))
                                .map(|v| v.to_rust_string_lossy(tc))
                        };
                        scope_str = parsed.unwrap_or_else(|| dir_scope(&loc_href));
                    }
                }
            }
            if su_origin != loc_origin {
                let err = new_dom_exception(
                    scope,
                    global,
                    &format!(
                        "Failed to register a ServiceWorker: The origin of the provided scriptURL ('{su_origin}') does not match the current origin ('{loc_origin}')."
                    ),
                    Some("SecurityError"),
                );
                if let Some(p) = promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            }
            let ctx = v8::Array::new(scope, 2);
            let sc_v = v8_str(scope, &scope_str);
            let hu_v = v8_str(scope, &su_href);
            ctx.set_index(scope, 0, sc_v.into());
            ctx.set_index(scope, 1, hu_v.into());
            super::service_worker_d2::note_inflight_register(scope, global, &scope_str);
            super::service_worker_d2::enter_internal_sw_fetch(scope, global);
            let fp = call_global(scope, global, "fetch", &[hu_v.into()]);
            super::service_worker_d2::exit_internal_sw_fetch(scope, global);
            if let Some(fp) = fp {
                if let Ok(po) = Local::<v8::Object>::try_from(fp) {
                    if let Some(then_f) = get_prop(scope, po, "then")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        if let (Some(on_ok), Some(on_err)) = (
                            make_native_fn(scope, cb_sw_reg_then, "", 1, Some(ctx.into())),
                            make_native_fn(scope, cb_sw_reg_catch, "", 1, Some(ctx.into())),
                        ) {
                            if let Some(res) =
                                then_f.call(scope, po.into(), &[on_ok.into(), on_err.into()])
                            {
                                rv.set(res);
                                return;
                            }
                        }
                    }
                }
            }
            super::service_worker_d2::clear_inflight_register(scope, global, &scope_str);
        }
        16 => {
            let a1 = args.get(1);
            let (cb_v, opts_v) = if a1.is_function() {
                (a1, v8::Object::new(scope).into())
            } else {
                (
                    args.get(2),
                    if a1.boolean_value(scope) {
                        a1
                    } else {
                        v8::Object::new(scope).into()
                    },
                )
            };
            if !cb_v.is_function() {
                let err = new_type_error(
                    scope,
                    "Failed to execute 'request' on 'LockManager': parameter is not of type 'LockGrantedCallback'.",
                );
                if let Some(p) = promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            }
            let mode = Local::<v8::Object>::try_from(opts_v)
                .ok()
                .and_then(|o| get_prop(scope, o, "mode"))
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| s == "shared")
                .unwrap_or_else(|| "exclusive".to_string());
            let lock = v8::Object::new(scope);
            let name_raw = args.get(0).to_rust_string_lossy(scope);
            let nv = v8_str(scope, &name_raw);
            let mv = v8_str(scope, &mode);
            set_prop(scope, lock, "name", nv.into());
            set_prop(scope, lock, "mode", mv.into());
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, cb_v);
            pair.set_index(scope, 1, lock.into());
            let u = v8::undefined(scope);
            if let Some(p) = promise_resolve(scope, global, u.into()) {
                if let Ok(po) = Local::<v8::Object>::try_from(p) {
                    if let Some(tf) = get_prop(scope, po, "then")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        if let Some(f) =
                            make_native_fn(scope, cb_locks_then, "", 0, Some(pair.into()))
                        {
                            if let Some(res) = tf.call(scope, po.into(), &[f.into()]) {
                                rv.set(res);
                            }
                        }
                    }
                }
            }
        }
        17 => {
            let o = v8::Object::new(scope);
            let h = v8::Array::new(scope, 0);
            let p = v8::Array::new(scope, 0);
            set_prop(scope, o, "held", h.into());
            set_prop(scope, o, "pending", p.into());
            if let Some(pr) = promise_resolve(scope, global, o.into()) {
                rv.set(pr);
            }
        }
        18 => {
            let usage = (fp_rand(scope, global, 640) * 100_000_000.0).floor();
            let o = v8::Object::new(scope);
            let qv = v8::Number::new(scope, 5_000_000_000.0);
            let uv = v8::Number::new(scope, usage);
            set_prop(scope, o, "quota", qv.into());
            set_prop(scope, o, "usage", uv.into());
            if let Some(pr) = promise_resolve(scope, global, o.into()) {
                rv.set(pr);
            }
        }
        19 => rv.set(v8_str(scope, "bgra8unorm").into()),
        20 => {
            let o = v8::Object::new(scope);
            let t = v8::Boolean::new(scope, true);
            set_prop(scope, o, "supported", t.into());
            set_prop(scope, o, "smooth", t.into());
            set_prop(scope, o, "powerEfficient", t.into());
            if let Some(pr) = promise_resolve(scope, global, o.into()) {
                rv.set(pr);
            }
        }
        21 => {
            let name = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|o| get_prop(scope, o, "name"))
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let state = if name == "notifications" {
                "prompt"
            } else {
                "granted"
            };
            let proto = get_prop(scope, global, "PermissionStatus")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
                .or_else(|| {
                    get_prop(scope, global, "EventTarget")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|c| get_prop(scope, c, "prototype"))
                })
                .unwrap_or_else(|| v8::null(scope).into());
            let status = v8::Object::with_prototype_and_properties(scope, proto, &[], &[]);
            let nk = v8_str(scope, "name");
            let nv = v8_str(scope, &name);
            let mut d1 = v8::PropertyDescriptor::new_from_value_writable(nv.into(), false);
            d1.set_enumerable(true);
            d1.set_configurable(true);
            let _ = status.define_property(scope, nk.into(), &d1);
            let sk = v8_str(scope, "state");
            let sv = v8_str(scope, state);
            let mut d2 = v8::PropertyDescriptor::new_from_value_writable(sv.into(), false);
            d2.set_enumerable(true);
            d2.set_configurable(true);
            let _ = status.define_property(scope, sk.into(), &d2);
            let ok_k = v8_str(scope, "onchange");
            let null_v = v8::null(scope);
            let mut d3 = v8::PropertyDescriptor::new_from_value_writable(null_v.into(), true);
            d3.set_enumerable(true);
            d3.set_configurable(true);
            let _ = status.define_property(scope, ok_k.into(), &d3);
            if let Some(pr) = promise_resolve(scope, global, status.into()) {
                rv.set(pr);
            }
        }
        22 => {
            if let Some(p) =
                super::service_worker_d2::sw_get_registration(scope, global, args.get(0))
            {
                rv.set(p);
            }
        }
        23 => {
            if let Some(p) = super::service_worker_d2::sw_get_registrations(scope, global) {
                rv.set(p);
            }
        }
        _ => {}
    }
}

pub(super) unsafe extern "C" fn cb_sw_reg_then(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let scope_str = ctx
        .get_index(scope, 0)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let su_href = ctx
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Ok(r) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let ok = get_prop(scope, r, "ok")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !ok {
        super::service_worker_d2::clear_inflight_register(scope, global, &scope_str);
        let status = get_prop(scope, r, "status")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        throw_type_error(
            scope,
            &format!(
                "Failed to register a ServiceWorker for scope ('{scope_str}') with script ('{su_href}'): A bad HTTP response code ({status}) was received when fetching the script."
            ),
        );
        return;
    }
    let ct = get_prop(scope, r, "headers")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|h| {
            let gf =
                get_prop(scope, h, "get").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let k = v8_str(scope, "content-type");
            gf.call(scope, h.into(), &[k.into()])
        })
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let ct_base = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !is_js_mime(&ct_base) {
        super::service_worker_d2::clear_inflight_register(scope, global, &scope_str);
        let err = new_dom_exception(
            scope,
            global,
            &format!(
                "Failed to register a ServiceWorker for scope ('{scope_str}') with script ('{su_href}'): The script has an unsupported MIME type ('{ct_base}')."
            ),
            Some("SecurityError"),
        );
        scope.throw_exception(err);
        return;
    }
    if let Some(reg_v) = super::service_worker_fetch_d2::complete_sw_register_from_response(
        scope, global, ctx, &scope_str, &su_href, r,
    ) {
        rv.set(reg_v);
    }
}

pub(super) unsafe extern "C" fn cb_sw_reg_catch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let scope_str = ctx
        .get_index(scope, 0)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let su_href = ctx
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    super::service_worker_d2::clear_inflight_register(scope, global, &scope_str);
    throw_type_error(
        scope,
        &format!(
            "Failed to register a ServiceWorker for scope ('{scope_str}') with script ('{su_href}'): Registration failed - the worker script fetch failed."
        ),
    );
}

pub(super) unsafe extern "C" fn cb_locks_then(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(cb) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let lock = pair
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(res) = cb.call(scope, global.into(), &[lock]) {
        rv.set(res);
    }
}
