//! Service Worker lifecycle tasks (`install` / `activate`) and `FetchEvent`
//! interception (`respondWith`, network fallthrough, and `op_sw_state_flags`
//! bypass) paired with [`super::service_worker_d2`].

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::domcore_node_d2::ops_obj;
use super::event_hooks_d1j::is_instance_of_ctor;
use super::finalize_window::{make_native_fn, RawCb};
use super::navigator_subs_d1m::{new_dom_exception, promise_reject, promise_resolve};
use super::service_worker_d2::{
    clear_inflight_register, create_reg_and_sw_objects, def_own_val, dispatch_wself_event,
    ensure_sw_state, make_extendable_event, peek_sw_state, set_sw_state_prop,
    settle_ready_waiters_if_possible, sync_sw_from_host, RE_REG_OBJ, RE_SW_OBJ, RE_UNREGISTERED,
    RE_WSELF, ST_CONTROLLER, ST_INFLIGHT, ST_INTERNAL_DEPTH, ST_REGS,
};

pub(crate) fn service_worker_fetch_d2_external_refs() -> [RawCb; 10] {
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
        cb_sw_mgr_method,
    ]
}

const MAX_SW_SCRIPT_BYTES: usize = 4 * 1024 * 1024;
const MAX_SW_REGISTRATIONS: usize = 64;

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
    let existing_entry = st
        .get_index(scope, ST_REGS)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .and_then(|regs| {
            let sv = v8_str(scope, scope_str);
            regs.get(scope, sv.into())
        })
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .filter(|e| {
            !e.get_index(scope, RE_UNREGISTERED)
                .is_some_and(|v| v.boolean_value(scope))
        });
    if code.len() > MAX_SW_SCRIPT_BYTES {
        settle_ready_waiters_if_possible(scope, global, st);
        throw_type_error(
            scope,
            "Failed to register a ServiceWorker: script exceeds maximum size limit.",
        );
        return None;
    }
    if existing_entry.is_none() {
        let reg_count = st
            .get_index(scope, ST_REGS)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
            .map(|m| m.size())
            .unwrap_or(0);
        if reg_count >= MAX_SW_REGISTRATIONS {
            settle_ready_waiters_if_possible(scope, global, st);
            throw_type_error(
                scope,
                "Failed to register a ServiceWorker: registration quota exceeded.",
            );
            return None;
        }
    }
    let reuse_reg = existing_entry.and_then(|e| {
        e.get_index(scope, RE_REG_OBJ)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    });
    let old_sw = existing_entry.and_then(|e| e.get_index(scope, RE_SW_OBJ));
    let entry = match create_reg_and_sw_objects(
        scope, global, scope_str, script_url, code, false, reuse_reg,
    ) {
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
    if let Some(osw) = old_sw {
        entry.set_index(scope, 9, osw);
    }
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
    if let Some(reg_obj) = entry
        .get_index(scope, RE_REG_OBJ)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if reuse_reg.is_some() {
            if let Some(ev_ctor) = get_prop(scope, global, "Event")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let ty = v8_str(scope, "updatefound");
                if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into()]) {
                    v8::tc_scope!(let tc, scope);
                    if let Some(on_uf) = get_prop(tc, reg_obj, "onupdatefound")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let _ = on_uf.call(tc, reg_obj.into(), &[ev.into()]);
                    }
                    let _ = call_method(tc, reg_obj, "dispatchEvent", &[ev.into()]);
                }
            }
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

    if let Some(old_sw) = entry
        .get_index(scope, 9)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_sw_state_prop(scope, global, old_sw, "redundant");
        entry.set_index(scope, 9, nv.into());
    }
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
        let mark_redirected = fctx
            .get_index(scope, 4)
            .is_some_and(|v| v.boolean_value(scope));
        if mark_redirected {
            let tv = v8::Boolean::new(scope, true);
            def_own_val(scope, ro, "redirected", tv.into(), true);
            if get_prop(scope, ro, "type")
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "default")
            {
                let bv = v8_str(scope, "basic");
                def_own_val(scope, ro, "type", bv.into(), true);
            }
            rv.set(ro.into());
            return;
        }
        let status_num = get_prop(scope, ro, "status")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(200);
        let redir_mode = fctx
            .get_index(scope, 3)
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "follow".to_string());
        if matches!(status_num, 301 | 302 | 303 | 307 | 308) && redir_mode == "follow" {
            let loc = get_prop(scope, ro, "headers")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|h| {
                    let lk = v8_str(scope, "location");
                    call_method(scope, h, "get", &[lk.into()])
                })
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty());
            if let Some(loc_s) = loc {
                const MAX_SW_REDIRECTS: i32 = 20;
                let redir_pk = super::v8_util::priv_key(scope, "diting:sw_redir_count");
                let cur_hops = fctx
                    .get_index(scope, 6)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .filter(|o| o.has_private(scope, redir_pk) == Some(true))
                    .and_then(|o| o.get_private(scope, redir_pk))
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if cur_hops >= MAX_SW_REDIRECTS {
                    throw_type_error(scope, "Failed to fetch");
                    return;
                }
                let req_url = fctx
                    .get_index(scope, 1)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let parsed_req = url::Url::parse(&req_url).ok();
                let parsed_next = parsed_req
                    .as_ref()
                    .and_then(|b| b.join(&loc_s).ok())
                    .or_else(|| url::Url::parse(&loc_s).ok());
                let Some(next_parsed) =
                    parsed_next.filter(|u| matches!(u.scheme(), "http" | "https"))
                else {
                    throw_type_error(scope, "Failed to fetch");
                    return;
                };
                let cross_origin_redir = parsed_req
                    .as_ref()
                    .is_some_and(|r| r.origin() != next_parsed.origin());
                let next_url = next_parsed.to_string();
                let nuv = v8_str(scope, &next_url);
                let orig_method = fctx
                    .get_index(scope, 5)
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| "GET".to_string());
                let downgrade = status_num == 303
                    || (matches!(status_num, 301 | 302)
                        && orig_method.eq_ignore_ascii_case("POST"));
                let follow_init = v8::Object::new(scope);
                let next_hops_v = v8::Integer::new(scope, cur_hops + 1);
                let _ = follow_init.set_private(scope, redir_pk, next_hops_v.into());
                let next_method = if downgrade {
                    "GET"
                } else {
                    orig_method.as_str()
                };
                let nm_v = v8_str(scope, next_method);
                set_prop(scope, follow_init, "method", nm_v.into());
                if let Some(orig_init) = fctx
                    .get_index(scope, 6)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    for k in [
                        "mode",
                        "credentials",
                        "cache",
                        "redirect",
                        "referrer",
                        "referrerPolicy",
                    ] {
                        if let Some(v) = get_prop(scope, orig_init, k).filter(|x| !x.is_undefined())
                        {
                            set_prop(scope, follow_init, k, v);
                        }
                    }
                    if !downgrade {
                        if let Some(bv) =
                            get_prop(scope, orig_init, "body").filter(|x| !x.is_null_or_undefined())
                        {
                            set_prop(scope, follow_init, "body", bv);
                        }
                        if let Some(hv) =
                            get_prop(scope, orig_init, "headers").filter(|x| !x.is_undefined())
                        {
                            if cross_origin_redir {
                                if let Some(hctor) = get_prop(scope, global, "Headers")
                                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                                {
                                    v8::tc_scope!(let tc, scope);
                                    if let Some(cloned_h) = hctor.new_instance(tc, &[hv]) {
                                        for sens in
                                            ["authorization", "proxy-authorization", "cookie"]
                                        {
                                            let sk = v8_str(tc, sens);
                                            let _ =
                                                call_method(tc, cloned_h, "delete", &[sk.into()]);
                                        }
                                        set_prop(tc, follow_init, "headers", cloned_h.into());
                                    }
                                    if tc.has_caught() {
                                        tc.reset();
                                    }
                                }
                            } else {
                                set_prop(scope, follow_init, "headers", hv);
                            }
                        }
                    }
                    super::v8_util::copy_fetch_internal_privs(scope, orig_init, follow_init);
                }
                let sw_hop_obj = v8::Object::new(scope);
                let ru_v = v8_str(scope, &req_url);
                let st_v = v8::Integer::new(scope, status_num);
                let lc_v = v8_str(scope, &loc_s);
                let om_v = v8_str(scope, &orig_method);
                set_prop(scope, sw_hop_obj, "url", ru_v.into());
                set_prop(scope, sw_hop_obj, "status", st_v.into());
                set_prop(scope, sw_hop_obj, "location", lc_v.into());
                set_prop(scope, sw_hop_obj, "method", om_v.into());
                if let Some(sh_v) = v8::json::stringify(scope, sw_hop_obj.into()) {
                    super::v8_util::set_priv_val(
                        scope,
                        follow_init,
                        super::v8_util::PRIV_FETCH_SW_HOP,
                        sh_v.into(),
                    );
                }
                if let Some(follow_p) =
                    call_global(scope, global, "fetch", &[nuv.into(), follow_init.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let mctx = v8::Array::new(scope, 7);
                    if let Some(v) = fctx.get_index(scope, 0) {
                        mctx.set_index(scope, 0, v);
                    }
                    mctx.set_index(scope, 1, nuv.into());
                    if let Some(v) = fctx.get_index(scope, 2) {
                        mctx.set_index(scope, 2, v);
                    }
                    let rm_v = v8_str(scope, &redir_mode);
                    let tr_v = v8::Boolean::new(scope, true);
                    mctx.set_index(scope, 3, rm_v.into());
                    mctx.set_index(scope, 4, tr_v.into());
                    mctx.set_index(scope, 5, nm_v.into());
                    mctx.set_index(scope, 6, follow_init.into());
                    if let Some(on_ok) =
                        make_native_fn(scope, cb_sw_fetch_ok, "", 1, Some(mctx.into()))
                    {
                        if let Some(chained) = call_method(scope, follow_p, "then", &[on_ok.into()])
                        {
                            rv.set(chained);
                            return;
                        }
                    }
                }
            }
        }
        if get_prop(scope, ro, "type").is_some_and(|v| v.to_rust_string_lossy(scope) == "default") {
            let bv = v8_str(scope, "basic");
            def_own_val(scope, ro, "type", bv.into(), true);
        }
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
    let sw_only = get_prop(scope, init, "__diting_sw_only").is_some_and(|v| v.boolean_value(scope));
    let sw_miss = |scope: &mut v8::PinScope<'s, '_>| -> Option<Local<'s, v8::Value>> {
        if sw_only {
            let nv: Local<v8::Value> = v8::null(scope).into();
            promise_resolve(scope, global, nv)
        } else {
            None
        }
    };
    let is_http = url
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || url
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if !is_http {
        return sw_miss(scope);
    }
    if let Some(st) = peek_sw_state(scope, global) {
        if st
            .get_index(scope, ST_INTERNAL_DEPTH)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            > 0
        {
            return sw_miss(scope);
        }
    }
    let flags = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_sw_state_flags", &[]))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if (flags & 1) != 0 {
        return sw_miss(scope);
    }
    if (flags & 2) != 0 {
        sync_sw_from_host(scope, global);
    }
    let Some(st) = peek_sw_state(scope, global) else {
        return sw_miss(scope);
    };
    let Some(ctrl) = st
        .get_index(scope, ST_CONTROLLER)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return sw_miss(scope);
    };
    let Some(wself) = ctrl
        .get_index(scope, RE_WSELF)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return sw_miss(scope);
    };

    let Some(req_ctor) =
        get_prop(scope, global, "Request").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return sw_miss(scope);
    };
    let uv = v8_str(scope, url);
    let Some(sw_req): Option<Local<v8::Value>> = ({
        v8::tc_scope!(let tc, scope);
        let built = if is_req {
            // Clone `input` rather than calling `new Request(input, init)`,
            // which consumes `input`'s body and breaks network fallback
            // (`__diting_reqTake(input)`) whenever a ServiceWorker fetch
            // listener lets a POST/FormData request pass through unhandled.
            Local::<v8::Object>::try_from(input)
                .ok()
                .and_then(|ro| call_method(tc, ro, "clone", &[]))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .or_else(|| req_ctor.new_instance(tc, &[input, init.into()]))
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
    }) else {
        return sw_miss(scope);
    };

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
    let Some(rw_fn) = make_native_fn(
        scope,
        cb_sw_respond_with,
        "respondWith",
        1,
        Some(rbox.into()),
    ) else {
        return sw_miss(scope);
    };
    def_own_val(scope, fev, "respondWith", rw_fn.into(), true);

    dispatch_wself_event(scope, global, wself, "fetch", fev);

    if !rbox
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return sw_miss(scope);
    }

    let resp_arg = rbox.get_index(scope, 1).unwrap_or(u.into());
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let resolved = call_method(scope, pctor, "resolve", &[resp_arg])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;

    let fctx = v8::Array::new(scope, 7);
    let t0_v = v8::Number::new(scope, rt_t0);
    let init_v = v8_str(scope, rt_init);
    let redir_v = get_prop(scope, init, "redirect")
        .filter(|v| v.is_string())
        .or_else(|| {
            Local::<v8::Object>::try_from(sw_req)
                .ok()
                .and_then(|r| get_prop(scope, r, "redirect"))
                .filter(|v| v.is_string())
        })
        .unwrap_or_else(|| v8_str(scope, "follow").into());
    let fl_v = v8::Boolean::new(scope, false);
    let om_v = v8_str(scope, method);
    fctx.set_index(scope, 0, t0_v.into());
    fctx.set_index(scope, 1, uv.into());
    fctx.set_index(scope, 2, init_v.into());
    fctx.set_index(scope, 3, redir_v);
    fctx.set_index(scope, 4, fl_v.into());
    fctx.set_index(scope, 5, om_v.into());
    fctx.set_index(scope, 6, init.into());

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

fn iface_proto_or_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iface: &str,
) -> Local<'s, v8::Value> {
    get_prop(scope, global, iface)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .filter(|v| v.is_object())
        .or_else(|| {
            get_prop(scope, global, "Object")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
        })
        .unwrap_or_else(|| v8::null(scope).into())
}

fn mk_mgr_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
    arity: i32,
    kind: i32,
    state: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Function>> {
    let ctx = v8::Array::new(scope, 2);
    let kv = v8::Integer::new(scope, kind);
    ctx.set_index(scope, 0, kv.into());
    ctx.set_index(scope, 1, state);
    make_native_fn(scope, cb_sw_mgr_method, name, arity, Some(ctx.into()))
}

fn reject_type_err<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    msg: &str,
) -> Option<Local<'s, v8::Value>> {
    let mv = v8_str(scope, msg);
    let err: Local<v8::Value> = get_prop(scope, global, "TypeError")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| c.new_instance(scope, &[mv.into()]))
        .map(Into::into)
        .unwrap_or_else(|| v8::Exception::type_error(scope, mv));
    promise_reject(scope, global, err)
}

fn read_notif_perm<'s>(scope: &mut v8::PinScope<'s, '_>, global: Local<'s, v8::Object>) -> String {
    get_prop(scope, global, "Notification")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|n| get_prop(scope, n, "permission"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "default".to_string())
}

unsafe extern "C" fn cb_sw_mgr_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let state = ctx
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());

    let out = match kind {
        // PushManager.prototype.getSubscription()
        0 => {
            let nv = v8::null(scope);
            promise_resolve(scope, global, nv.into())
        }
        // PushManager.prototype.permissionState(options?)
        1 => {
            let st_s = match read_notif_perm(scope, global).as_str() {
                "granted" => "granted",
                "denied" => "denied",
                _ => "prompt",
            };
            let sv = v8_str(scope, st_s);
            promise_resolve(scope, global, sv.into())
        }
        // PushManager.prototype.subscribe(options?)
        2 => {
            let err = new_dom_exception(
                scope,
                global,
                "Registration failed - permission denied",
                Some("NotAllowedError"),
            );
            promise_reject(scope, global, err)
        }
        // NavigationPreloadManager.prototype.enable() / disable()
        3 | 4 => {
            if let Ok(arr) = Local::<v8::Array>::try_from(state) {
                let bv = v8::Boolean::new(scope, kind == 3);
                arr.set_index(scope, 0, bv.into());
            }
            let u = v8::undefined(scope);
            promise_resolve(scope, global, u.into())
        }
        // NavigationPreloadManager.prototype.setHeaderValue(value)
        5 => {
            if args.length() < 1 {
                reject_type_err(
                    scope,
                    global,
                    "Failed to execute 'setHeaderValue' on 'NavigationPreloadManager': 1 argument required, but only 0 present.",
                )
            } else {
                let val = args.get(0).to_rust_string_lossy(scope);
                if val.len() > 8192
                    || val.contains('\r')
                    || val.contains('\n')
                    || val.contains('\0')
                {
                    reject_type_err(
                        scope,
                        global,
                        "Failed to execute 'setHeaderValue' on 'NavigationPreloadManager': Invalid header value.",
                    )
                } else {
                    if let Ok(arr) = Local::<v8::Array>::try_from(state) {
                        let sv = v8_str(scope, &val);
                        arr.set_index(scope, 1, sv.into());
                    }
                    let u = v8::undefined(scope);
                    promise_resolve(scope, global, u.into())
                }
            }
        }
        // NavigationPreloadManager.prototype.getState()
        6 => {
            let res = v8::Object::new(scope);
            let (en, hv) = match Local::<v8::Array>::try_from(state) {
                Ok(arr) => {
                    let en = arr
                        .get_index(scope, 0)
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                    let hv = arr
                        .get_index(scope, 1)
                        .filter(|v| v.is_string())
                        .unwrap_or_else(|| v8_str(scope, "true").into());
                    (en, hv)
                }
                Err(_) => (false, v8_str(scope, "true").into()),
            };
            let bv = v8::Boolean::new(scope, en);
            set_prop(scope, res, "enabled", bv.into());
            set_prop(scope, res, "headerValue", hv);
            promise_resolve(scope, global, res.into())
        }
        // SyncManager.register(tag) / PeriodicSyncManager.register(tag, options?)
        7 => {
            if args.length() < 1 {
                reject_type_err(
                    scope,
                    global,
                    "Failed to execute 'register': 1 argument required, but only 0 present.",
                )
            } else {
                let tag = args.get(0).to_rust_string_lossy(scope);
                if tag.len() > 4096 {
                    reject_type_err(
                        scope,
                        global,
                        "Failed to execute 'register': Sync tag exceeds maximum length.",
                    )
                } else {
                    if let Ok(set) = Local::<v8::Set>::try_from(state) {
                        let tv = v8_str(scope, &tag);
                        if set.has(scope, tv.into()).unwrap_or(false) || set.size() < 256 {
                            let _ = set.add(scope, tv.into());
                        }
                    }
                    let u = v8::undefined(scope);
                    promise_resolve(scope, global, u.into())
                }
            }
        }
        // SyncManager.getTags() / PeriodicSyncManager.getTags()
        8 => {
            let arr = match Local::<v8::Set>::try_from(state) {
                Ok(set) => set.as_array(scope),
                Err(_) => v8::Array::new(scope, 0),
            };
            promise_resolve(scope, global, arr.into())
        }
        // PeriodicSyncManager.unregister(tag)
        9 => {
            if args.length() < 1 {
                reject_type_err(
                    scope,
                    global,
                    "Failed to execute 'unregister' on 'PeriodicSyncManager': 1 argument required, but only 0 present.",
                )
            } else {
                let tag = args.get(0).to_rust_string_lossy(scope);
                if let Ok(set) = Local::<v8::Set>::try_from(state) {
                    let tv = v8_str(scope, &tag);
                    let _ = set.delete(scope, tv.into());
                }
                let u = v8::undefined(scope);
                promise_resolve(scope, global, u.into())
            }
        }
        // ServiceWorkerRegistration.prototype.getNotifications(filter?)
        10 => {
            let arr = v8::Array::new(scope, 0);
            promise_resolve(scope, global, arr.into())
        }
        // ServiceWorkerRegistration.prototype.showNotification(title, options?)
        11 => {
            if args.length() < 1 {
                reject_type_err(
                    scope,
                    global,
                    "Failed to execute 'showNotification' on 'ServiceWorkerRegistration': 1 argument required, but only 0 present.",
                )
            } else if read_notif_perm(scope, global) == "granted" {
                let u = v8::undefined(scope);
                promise_resolve(scope, global, u.into())
            } else {
                reject_type_err(
                    scope,
                    global,
                    "Failed to execute 'showNotification' on 'ServiceWorkerRegistration': No notification permission has been granted for this origin.",
                )
            }
        }
        _ => None,
    };
    if let Some(p) = out {
        rv.set(p);
    }
}

/// Wire standard W3C sub-managers (`pushManager`, `navigationPreload`, `sync`,
/// `periodicSync`) and notification methods (`getNotifications`,
/// `showNotification`) onto a `ServiceWorkerRegistration` instance so Push/FCM/
/// Workbox/CleverTap/OneSignal SDKs never crash on `undefined` stub getters.
pub(super) fn attach_sw_reg_managers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    reg_obj: Local<'s, v8::Object>,
) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    let pm_proto = iface_proto_or_obj(scope, global, "PushManager");
    let pm = v8::Object::with_prototype_and_properties(scope, pm_proto, &[], &[]);
    for (name, arity, kind) in [
        ("getSubscription", 0, 0),
        ("permissionState", 0, 1),
        ("subscribe", 0, 2),
    ] {
        if let Some(f) = mk_mgr_fn(scope, name, arity, kind, undef) {
            def_own_val(scope, pm, name, f.into(), true);
        }
    }
    def_own_val(scope, reg_obj, "pushManager", pm.into(), true);

    let np_state = v8::Array::new(scope, 2);
    let fv = v8::Boolean::new(scope, false);
    let tv = v8_str(scope, "true");
    np_state.set_index(scope, 0, fv.into());
    np_state.set_index(scope, 1, tv.into());
    let np_proto = iface_proto_or_obj(scope, global, "NavigationPreloadManager");
    let np = v8::Object::with_prototype_and_properties(scope, np_proto, &[], &[]);
    for (name, arity, kind) in [
        ("enable", 0, 3),
        ("disable", 0, 4),
        ("setHeaderValue", 1, 5),
        ("getState", 0, 6),
    ] {
        if let Some(f) = mk_mgr_fn(scope, name, arity, kind, np_state.into()) {
            def_own_val(scope, np, name, f.into(), true);
        }
    }
    def_own_val(scope, reg_obj, "navigationPreload", np.into(), true);

    let sync_set = v8::Set::new(scope);
    let sync_proto = iface_proto_or_obj(scope, global, "SyncManager");
    let sync_obj = v8::Object::with_prototype_and_properties(scope, sync_proto, &[], &[]);
    for (name, arity, kind) in [("register", 1, 7), ("getTags", 0, 8)] {
        if let Some(f) = mk_mgr_fn(scope, name, arity, kind, sync_set.into()) {
            def_own_val(scope, sync_obj, name, f.into(), true);
        }
    }
    def_own_val(scope, reg_obj, "sync", sync_obj.into(), true);

    let psync_set = v8::Set::new(scope);
    let psync_proto = iface_proto_or_obj(scope, global, "PeriodicSyncManager");
    let psync_obj = v8::Object::with_prototype_and_properties(scope, psync_proto, &[], &[]);
    for (name, arity, kind) in [("register", 1, 7), ("getTags", 0, 8), ("unregister", 1, 9)] {
        if let Some(f) = mk_mgr_fn(scope, name, arity, kind, psync_set.into()) {
            def_own_val(scope, psync_obj, name, f.into(), true);
        }
    }
    def_own_val(scope, reg_obj, "periodicSync", psync_obj.into(), true);

    if let Some(f) = mk_mgr_fn(scope, "getNotifications", 0, 10, undef) {
        def_own_val(scope, reg_obj, "getNotifications", f.into(), true);
    }
    if let Some(f) = mk_mgr_fn(scope, "showNotification", 1, 11, undef) {
        def_own_val(scope, reg_obj, "showNotification", f.into(), true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Vm;

    #[test]
    fn sw_registration_and_manager_caps_enforced() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let reg = v8::Object::new(scope);
            attach_sw_reg_managers(scope, global, reg);
            set_prop(scope, global, "__reg", reg.into());

            // 1. NavigationPreloadManager.setHeaderValue > 8 KiB rejects, valid header resolves.
            let np_res = vm_eval(
                scope,
                r#"
                (async () => {
                    let ok = false, rej = false;
                    await __reg.navigationPreload.setHeaderValue('ok');
                    ok = (await __reg.navigationPreload.getState()).headerValue === 'ok';
                    try {
                        await __reg.navigationPreload.setHeaderValue('a'.repeat(8193));
                    } catch (e) {
                        rej = e instanceof TypeError;
                    }
                    return ok && rej;
                })()
                "#,
            );
            assert_eq!(np_res, Some(true));

            // 2. SyncManager.register > 4 KiB tag rejects, and tag count caps at 256.
            let sync_res = vm_eval(
                scope,
                r#"
                (async () => {
                    let rej = false;
                    try {
                        await __reg.sync.register('t'.repeat(4097));
                    } catch (e) {
                        rej = e instanceof TypeError;
                    }
                    for (let i = 0; i < 300; i++) {
                        await __reg.sync.register('tag-' + i);
                    }
                    const tags = await __reg.sync.getTags();
                    return rej && tags.length === 256;
                })()
                "#,
            );
            assert_eq!(sync_res, Some(true));

            // 3. finish_sw_register rejects scripts > MAX_SW_SCRIPT_BYTES and > MAX_SW_REGISTRATIONS.
            let st = ensure_sw_state(scope, global);
            let regs = st
                .get_index(scope, ST_REGS)
                .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                .expect("SW state map initialized");
            let oversized = "x".repeat(MAX_SW_SCRIPT_BYTES + 1);
            {
                v8::tc_scope!(let tc, scope);
                assert!(finish_sw_register(
                    tc,
                    global,
                    "https://example.com/",
                    "https://example.com/sw.js",
                    &oversized,
                )
                .is_none());
                assert!(tc.has_caught());
                tc.reset();
            }
            for i in 0..MAX_SW_REGISTRATIONS {
                let k = v8_str(scope, &format!("https://example.com/s{i}/"));
                let v = v8::Array::new(scope, 1);
                let _ = regs.set(scope, k.into(), v.into());
            }
            {
                v8::tc_scope!(let tc, scope);
                assert!(finish_sw_register(
                    tc,
                    global,
                    "https://example.com/overflow/",
                    "https://example.com/sw.js",
                    "",
                )
                .is_none());
                assert!(tc.has_caught());
                tc.reset();
            }
        });
    }

    fn vm_eval(scope: &mut v8::PinScope<'_, '_>, code: &str) -> Option<bool> {
        let src = v8_str(scope, code);
        let script = v8::Script::compile(scope, src, None)?;
        let val = script.run(scope)?;
        crate::vm::perform_current_microtask_checkpoint(scope);
        let prom = Local::<v8::Promise>::try_from(val).ok()?;
        (prom.state() == v8::PromiseState::Fulfilled)
            .then(|| prom.result(scope).boolean_value(scope))
    }
}
