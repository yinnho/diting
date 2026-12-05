//! Service Worker lifecycle tasks (`install` / `activate`) and `FetchEvent`
//! interception (`respondWith`, network fallthrough, and `op_sw_state_flags`
//! bypass) paired with [`super::service_worker_d2`].

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::domcore_node_d2::ops_obj;
use super::event_hooks_d1j::is_instance_of_ctor;
use super::finalize_window::{make_native_fn, RawCb};
use super::navigator_subs_d1m::new_dom_exception;
use super::service_worker_d2::{
    clear_inflight_register, create_reg_and_sw_objects, def_own_val, dispatch_wself_event,
    ensure_sw_state, make_extendable_event, peek_sw_state, set_sw_state_prop,
    settle_ready_waiters_if_possible, sync_sw_from_host, RE_REG_OBJ, RE_SW_OBJ, RE_UNREGISTERED,
    RE_WSELF, ST_CONTROLLER, ST_INFLIGHT, ST_INTERNAL_DEPTH, ST_REGS,
};

pub(crate) fn service_worker_fetch_d2_external_refs() -> [RawCb; 9] {
    [
        cb_sw_body_ok,
        cb_sw_body_err,
        cb_sw_install_task,
        cb_sw_installed_ok,
        cb_sw_installed_err,
        cb_sw_activated_ok,
        cb_sw_respond_with,
        cb_sw_fetch_ok,
        cb_sw_fetch_err,
    ]
}

fn finish_sw_register<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    scope_str: &str,
    script_url: &str,
    code: &str,
) -> Option<Local<'s, v8::Value>> {
    let st = ensure_sw_state(scope, global);
    if let Some(inf) = st
        .get_index(scope, ST_INFLIGHT)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let sv = v8_str(scope, scope_str);
        let _ = inf.delete(scope, sv.into());
    }
    let entry = match create_reg_and_sw_objects(scope, global, scope_str, script_url, code, false) {
        Ok(e) => e,
        Err(ex) => {
            settle_ready_waiters_if_possible(scope, global, st);
            throw_type_error(
                scope,
                &format!(
                    "Failed to register a ServiceWorker for scope ('{scope_str}') with script ('{script_url}'): ServiceWorker script evaluation failed."
                ),
            );
            let _ = ex;
            return None;
        }
    };
    if let Some(regs) = st
        .get_index(scope, ST_REGS)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let sv = v8_str(scope, scope_str);
        let _ = regs.set(scope, sv.into(), entry.into());
    }
    if !code.is_empty() {
        if let Some(ops) = ops_obj(scope, global) {
            let sc_v = v8_str(scope, scope_str);
            let su_v = v8_str(scope, script_url);
            let cd_v = v8_str(scope, code);
            let _ = call_method(
                scope,
                ops,
                "op_sw_store_reg",
                &[sc_v.into(), su_v.into(), cd_v.into()],
            );
        }
    }
    if let Some(task_fn) = make_native_fn(scope, cb_sw_install_task, "", 0, Some(entry.into())) {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(
            scope,
            global,
            "_scheduleAfter",
            &[z.into(), z.into(), task_fn.into()],
        );
    }
    entry.get_index(scope, RE_REG_OBJ)
}

unsafe extern "C" fn cb_sw_install_task(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(entry) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    if entry
        .get_index(scope, RE_UNREGISTERED)
        .is_some_and(|v| v.boolean_value(scope))
    {
        if let Some(sw_obj) = entry
            .get_index(scope, RE_SW_OBJ)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            set_sw_state_prop(scope, global, sw_obj, "redundant");
        }
        return;
    }
    let Some(wself) = entry
        .get_index(scope, RE_WSELF)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let (ev, wait_arr) = make_extendable_event(scope, global, "install");
    dispatch_wself_event(scope, global, wself, "install", ev);

    let Some(pctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(all_p) = call_method(scope, pctor, "all", &[wait_arr.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let (Some(on_ok), Some(on_err)) = (
        make_native_fn(scope, cb_sw_installed_ok, "", 1, Some(entry.into())),
        make_native_fn(scope, cb_sw_installed_err, "", 1, Some(entry.into())),
    ) {
        let _ = call_method(scope, all_p, "then", &[on_ok.into(), on_err.into()]);
    }
}

unsafe extern "C" fn cb_sw_installed_err(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(entry) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let nv = v8::null(scope);
    if let Some(reg_obj) = entry
        .get_index(scope, RE_REG_OBJ)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        def_own_val(scope, reg_obj, "installing", nv.into(), true);
    }
    if let Some(sw_obj) = entry
        .get_index(scope, RE_SW_OBJ)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_sw_state_prop(scope, global, sw_obj, "redundant");
    }
}

unsafe extern "C" fn cb_sw_installed_ok(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(entry) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    if entry
        .get_index(scope, RE_UNREGISTERED)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let (Some(reg_obj), Some(sw_obj), Some(wself)) = (
        entry
            .get_index(scope, RE_REG_OBJ)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        entry
            .get_index(scope, RE_SW_OBJ)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        entry
            .get_index(scope, RE_WSELF)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let nv = v8::null(scope);
    def_own_val(scope, reg_obj, "installing", nv.into(), true);
    set_sw_state_prop(scope, global, sw_obj, "installed");

    def_own_val(scope, reg_obj, "active", sw_obj.into(), true);
    set_sw_state_prop(scope, global, sw_obj, "activating");

    let (ev, wait_arr) = make_extendable_event(scope, global, "activate");
    dispatch_wself_event(scope, global, wself, "activate", ev);

    let Some(pctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(all_p) = call_method(scope, pctor, "all", &[wait_arr.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(on_done) = make_native_fn(scope, cb_sw_activated_ok, "", 1, Some(entry.into())) {
        let _ = call_method(scope, all_p, "then", &[on_done.into(), on_done.into()]);
    }
}

unsafe extern "C" fn cb_sw_activated_ok(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(entry) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    if entry
        .get_index(scope, RE_UNREGISTERED)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    if let Some(sw_obj) = entry
        .get_index(scope, RE_SW_OBJ)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_sw_state_prop(scope, global, sw_obj, "activated");
    }
    if let Some(st) = peek_sw_state(scope, global) {
        settle_ready_waiters_if_possible(scope, global, st);
    }
}

unsafe extern "C" fn cb_sw_body_ok(info: *const FunctionCallbackInfo) {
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
    let code = args.get(0).to_rust_string_lossy(scope);
    if let Some(reg_v) = finish_sw_register(scope, global, &scope_str, &su_href, &code) {
        rv.set(reg_v);
    }
}

unsafe extern "C" fn cb_sw_body_err(info: *const FunctionCallbackInfo) {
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
    clear_inflight_register(scope, global, &scope_str);
    throw_type_error(
        scope,
        &format!(
            "Failed to register a ServiceWorker for scope ('{scope_str}') with script ('{su_href}'): Registration failed - the worker script fetch failed."
        ),
    );
}

pub(crate) fn complete_sw_register_from_response<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ctx: Local<'s, v8::Array>,
    scope_str: &str,
    su_href: &str,
    resp: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(text_fn) =
        get_prop(scope, resp, "text").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(tp) = text_fn
            .call(scope, resp.into(), &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let (Some(on_ok), Some(on_err)) = (
                make_native_fn(scope, cb_sw_body_ok, "", 1, Some(ctx.into())),
                make_native_fn(scope, cb_sw_body_err, "", 1, Some(ctx.into())),
            ) {
                return call_method(scope, tp, "then", &[on_ok.into(), on_err.into()]);
            }
        }
    }
    finish_sw_register(scope, global, scope_str, su_href, "")
}

unsafe extern "C" fn cb_sw_respond_with(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(rbox) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    if rbox
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope))
    {
        let err = new_dom_exception(
            scope,
            global,
            "Failed to execute 'respondWith' on 'FetchEvent': The event has already been responded to.",
            Some("InvalidStateError"),
        );
        scope.throw_exception(err);
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    rbox.set_index(scope, 0, tv.into());
    rbox.set_index(scope, 1, args.get(0));
}

unsafe extern "C" fn cb_sw_fetch_ok(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let val = args.get(0);
    let is_resp = get_prop(scope, global, "Response")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, val, c));
    if !is_resp {
        throw_type_error(scope, "Failed to fetch");
        return;
    }
    if let (Ok(fctx), Ok(ro)) = (
        Local::<v8::Array>::try_from(args.data()),
        Local::<v8::Object>::try_from(val),
    ) {
        if let (Some(t0), Some(uv), Some(iv)) = (
            fctx.get_index(scope, 0),
            fctx.get_index(scope, 1),
            fctx.get_index(scope, 2),
        ) {
            let st_o = v8::Object::new(scope);
            let status = get_prop(scope, ro, "status")
                .unwrap_or_else(|| v8::Integer::new(scope, 200).into());
            set_prop(scope, st_o, "status", status);
            let sz_o = v8::Object::new(scope);
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, sz_o, "encodedBodySize", z.into());
            set_prop(scope, sz_o, "decodedBodySize", z.into());
            set_prop(scope, sz_o, "transferSize", z.into());
            let _ = call_global(
                scope,
                global,
                "__recordFetchTiming",
                &[t0, uv, iv, st_o.into(), sz_o.into()],
            );
        }
    }
    rv.set(val);
}

unsafe extern "C" fn cb_sw_fetch_err(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    throw_type_error(scope, "Failed to fetch");
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn try_dispatch_sw_fetch<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    input: Local<'s, v8::Value>,
    init: Local<'s, v8::Object>,
    is_req: bool,
    url: &str,
    method: &str,
    signal: Option<Local<'s, v8::Value>>,
    rt_t0: f64,
    rt_init: &str,
) -> Option<Local<'s, v8::Value>> {
    let is_http = url
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || url
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if !is_http {
        return None;
    }
    if let Some(st) = peek_sw_state(scope, global) {
        if st
            .get_index(scope, ST_INTERNAL_DEPTH)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            > 0
        {
            return None;
        }
    }
    let flags = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_sw_state_flags", &[]))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if (flags & 1) != 0 {
        return None;
    }
    if (flags & 2) != 0 {
        sync_sw_from_host(scope, global);
    }
    let st = peek_sw_state(scope, global)?;
    let ctrl = st
        .get_index(scope, ST_CONTROLLER)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    if ctrl
        .get_index(scope, RE_UNREGISTERED)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return None;
    }
    let wself = ctrl
        .get_index(scope, RE_WSELF)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;

    let req_ctor =
        get_prop(scope, global, "Request").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let uv = v8_str(scope, url);
    let sw_req: Local<v8::Value> = {
        v8::tc_scope!(let tc, scope);
        let built = if is_req {
            req_ctor.new_instance(tc, &[input, init.into()])
        } else {
            let rinit = v8::Object::new(tc);
            let mv = v8_str(tc, method);
            set_prop(tc, rinit, "method", mv.into());
            for k in [
                "headers",
                "body",
                "mode",
                "credentials",
                "cache",
                "redirect",
                "referrer",
                "referrerPolicy",
            ] {
                if let Some(v) = get_prop(tc, init, k).filter(|x| !x.is_undefined()) {
                    set_prop(tc, rinit, k, v);
                }
            }
            req_ctor.new_instance(tc, &[uv.into(), rinit.into()])
        };
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            built.map(Into::into)
        }
    }?;

    let (fev, _wait_arr) = make_extendable_event(scope, global, "fetch");
    let cid = v8_str(scope, "client-document-1");
    let empty_s = v8_str(scope, "");
    def_own_val(scope, fev, "request", sw_req, true);
    def_own_val(scope, fev, "clientId", cid.into(), true);
    def_own_val(scope, fev, "resultingClientId", empty_s.into(), true);

    let rbox = v8::Array::new(scope, 2);
    let fv = v8::Boolean::new(scope, false);
    let u = v8::undefined(scope);
    rbox.set_index(scope, 0, fv.into());
    rbox.set_index(scope, 1, u.into());
    let rw_fn = make_native_fn(
        scope,
        cb_sw_respond_with,
        "respondWith",
        1,
        Some(rbox.into()),
    )?;
    def_own_val(scope, fev, "respondWith", rw_fn.into(), true);

    dispatch_wself_event(scope, global, wself, "fetch", fev);

    if !rbox
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return None;
    }

    let resp_arg = rbox.get_index(scope, 1).unwrap_or(u.into());
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let resolved = call_method(scope, pctor, "resolve", &[resp_arg])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;

    let fctx = v8::Array::new(scope, 3);
    let t0_v = v8::Number::new(scope, rt_t0);
    let init_v = v8_str(scope, rt_init);
    fctx.set_index(scope, 0, t0_v.into());
    fctx.set_index(scope, 1, uv.into());
    fctx.set_index(scope, 2, init_v.into());

    let on_ok = make_native_fn(scope, cb_sw_fetch_ok, "", 1, Some(fctx.into()))?;
    let on_err = make_native_fn(scope, cb_sw_fetch_err, "", 1, None)?;
    let chained = call_method(scope, resolved, "then", &[on_ok.into(), on_err.into()])?;

    if let Some(sig) = signal.filter(|v| v.boolean_value(scope)) {
        if let Some(raced) = call_global(scope, global, "_raceAbortSignal", &[sig, chained]) {
            return Some(raced);
        }
    }
    Some(chained)
}
