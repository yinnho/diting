//! Phase D1h: structuredClone and SharedWorker.
//!
//! Replaces `structured_clone.js` and `sharedworker.js`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::clone_helpers_d1h::cb_structured_clone;
use super::dom_wrap_sel_d1h::{mk_ctor, mk_fn};
use super::finalize_window::RawCb;

pub use super::clone_helpers_d1h::install_structured_clone;
pub(crate) use super::clone_helpers_d1h::{
    structured_clone_value, structured_clone_with_transfer_ports,
};

pub(crate) fn clone_worker_d1h_external_refs() -> [RawCb; 8] {
    [
        cb_structured_clone,
        cb_sw_ctor,
        cb_sw_then_preload,
        cb_sw_then_return_code,
        cb_sw_then_run,
        cb_sw_scope_add,
        cb_sw_scope_remove,
        cb_sw_scope_close,
    ]
}

// ============================================================================
// 2. sharedworker.js
// ============================================================================

pub(super) use super::worker_d1m::{context_partition_key, parse_worker_options};

unsafe extern "C" fn cb_sw_scope_add(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(et) = Local::<v8::Object>::try_from(args.data()) {
        let main_ctx = et
            .get_creation_context(scope)
            .unwrap_or_else(|| scope.get_current_context());
        v8::scope!(let hs, scope);
        let scope = &mut v8::ContextScope::new(hs, main_ctx);
        let mut fwd = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            fwd.push(args.get(i));
        }
        let _ = call_method(scope, et, "addEventListener", &fwd);
    }
}

unsafe extern "C" fn cb_sw_scope_remove(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(et) = Local::<v8::Object>::try_from(args.data()) {
        let main_ctx = et
            .get_creation_context(scope)
            .unwrap_or_else(|| scope.get_current_context());
        v8::scope!(let hs, scope);
        let scope = &mut v8::ContextScope::new(hs, main_ctx);
        let mut fwd = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            fwd.push(args.get(i));
        }
        let _ = call_method(scope, et, "removeEventListener", &fwd);
    }
}

unsafe extern "C" fn cb_sw_scope_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(inst) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let main_ctx = inst
        .get_creation_context(scope)
        .unwrap_or_else(|| scope.get_current_context());
    v8::scope!(let hs, scope);
    let scope = &mut v8::ContextScope::new(hs, main_ctx);
    let global = main_ctx.global(scope);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, inst, "closed", tr.into());
    if let Some(shim) =
        get_prop(scope, inst, "shim").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_prop(scope, shim, "_closed", tr.into());
        super::worker_net_d1m::terminate_child_workers(scope, shim);
    }
    if let (Some(map), Some(key_v)) = (
        get_prop(scope, global, "__sharedWorkerInstances")
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        get_prop(scope, inst, "mapKey"),
    ) {
        let _ = map.delete(scope, key_v);
    }
    for arr_key in ["connectedPorts", "pendingPorts"] {
        if let Some(ports) =
            get_prop(scope, inst, arr_key).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            for i in 0..ports.length() {
                if let Some(p) = ports
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    super::message_port_d1k::close_port_internal(scope, global, p);
                }
            }
        }
    }
}

fn sw_make_scope<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    inst: Local<'s, v8::Object>,
    shim: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let is_mod = get_prop(scope, inst, "workerType")
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "module");
    let imp = if is_mod {
        super::worker_d1m::make_module_reject_import_scripts(scope)
    } else {
        call_global(scope, global, "_workerImportScripts", &[shim.into()])?
    };
    let kind_s = v8_str(scope, "shared");
    let url_v = get_prop(scope, shim, "_url").unwrap_or_else(|| v8_str(scope, "").into());
    let wscope = call_global(
        scope,
        global,
        "_workerSurfaceCommon",
        &[imp, kind_s.into(), url_v],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let wid_s = get_prop(scope, inst, "wid")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    super::worker_net_d1m::attach_worker_network_wrappers(
        scope,
        global,
        wscope,
        &wid_s,
        Some(shim),
    );
    let null_v = v8::null(scope);
    set_prop(scope, wscope, "onconnect", null_v.into());
    set_prop(scope, wscope, "onerror", null_v.into());
    let nm_v = get_prop(scope, inst, "workerName").unwrap_or_else(|| v8_str(scope, "").into());
    set_prop(scope, wscope, "name", nm_v);
    let et = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| c.new_instance(scope, &[]))
        .unwrap_or_else(|| v8::Object::new(scope));
    set_prop(scope, inst, "_et", et.into());
    super::worker_csp_d1m::install_worker_csp_checker(scope, global, wscope, inst, Some(et));
    let f_add = mk_fn(scope, cb_sw_scope_add, "addEventListener", 2, et.into());
    let f_rem = mk_fn(
        scope,
        cb_sw_scope_remove,
        "removeEventListener",
        2,
        et.into(),
    );
    let f_close = mk_fn(scope, cb_sw_scope_close, "close", 0, inst.into());
    set_prop(scope, wscope, "addEventListener", f_add.into());
    set_prop(scope, wscope, "removeEventListener", f_rem.into());
    if let Some(dis_fn) =
        get_prop(scope, et, "dispatchEvent").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(bound) = call_method(scope, dis_fn, "bind", &[et.into()]) {
            set_prop(scope, wscope, "dispatchEvent", bound);
        }
    }
    set_prop(scope, wscope, "close", f_close.into());
    let wself = super::worker_scope_d1m::worker_self_proxy(scope, wscope);
    let scope_chain = super::worker_scope_d1m::worker_scope_chain(scope, wscope);
    super::worker_classic_d1m::define_readonly_self(scope, wscope, wself);
    set_prop(scope, wscope, "globalThis", wself.into());
    set_prop(scope, shim, "_workerSelf", wself.into());
    set_prop(scope, shim, "_workerRaw", wscope.into());
    set_prop(scope, shim, "_workerScopeChain", scope_chain);
    set_prop(scope, inst, "wself", wself.into());
    set_prop(scope, inst, "scopeChain", scope_chain);
    super::worker_classic_d1m::attach_worker_timers(scope, global, wscope, shim, et, None, -1);
    Some(wscope)
}

fn sw_log_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'_, v8::Value>,
) {
    let Some(cons) =
        get_prop(scope, global, "console").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let pfx = v8_str(scope, "SharedWorker error:");
    let err_obj = Local::<v8::Object>::try_from(err).ok();
    let msg = err_obj
        .and_then(|o| get_prop(scope, o, "message"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let stk = err_obj
        .and_then(|o| get_prop(scope, o, "stack"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let _ = call_method(scope, cons, "error", &[pfx.into(), msg, stk]);
}

pub(super) fn sw_drain_pending_ports(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    inst: Local<'_, v8::Object>,
) {
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, inst, "ready", tr.into());
    let pending =
        get_prop(scope, inst, "pendingPorts").and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let empty_arr = v8::Array::new(scope, 0);
    set_prop(scope, inst, "pendingPorts", empty_arr.into());
    if let Some(ports) = pending {
        for i in 0..ports.length() {
            if let Some(p) = ports.get_index(scope, i) {
                sw_connect_port(scope, global, inst, p);
            }
        }
    }
}

pub(super) fn sw_fire_clients_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    inst: Local<'_, v8::Object>,
) {
    if let (Some(map), Some(key_v)) = (
        get_prop(scope, global, "__sharedWorkerInstances")
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        get_prop(scope, inst, "mapKey"),
    ) {
        let _ = map.delete(scope, key_v);
    }
    let Some(clients) =
        get_prop(scope, inst, "clients").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let ty = v8_str(scope, "error");
    let tr = v8::Boolean::new(scope, true);
    for i in 0..clients.length() {
        if let Some(client) = clients
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into()]) {
                if let Some(st) = crate::native::event::state_of(scope, ev) {
                    st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
                }
                let _ = call_method(scope, client, "dispatchEvent", &[ev.into()]);
            }
        }
    }
}

fn sw_connect_port(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    inst: Local<'_, v8::Object>,
    worker_end: Local<'_, v8::Value>,
) {
    if get_prop(scope, inst, "closed").is_some_and(|v| v.boolean_value(scope)) {
        if let Ok(po) = Local::<v8::Object>::try_from(worker_end) {
            super::message_port_d1k::close_port_internal(scope, global, po);
        }
        return;
    }
    if let Some(cp) =
        get_prop(scope, inst, "connectedPorts").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let clen = cp.length();
        cp.set_index(scope, clen, worker_end);
    }
    let Some(wscope) =
        get_prop(scope, inst, "scope").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let wself = get_prop(scope, inst, "wself")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or(wscope);
    let et = get_prop(scope, inst, "_et").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Ok(po) = Local::<v8::Object>::try_from(worker_end) {
        super::dom_shims_d1c::install_hidden_val(scope, po, "__diting_swInst", inst.into());
    }
    let ty = v8_str(scope, "connect");
    let ports = v8::Array::new(scope, 1);
    ports.set_index(scope, 0, worker_end);
    let evt = if let Some(me_ctor) = get_prop(scope, global, "MessageEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let init = v8::Object::new(scope);
        let empty_s = v8_str(scope, "");
        set_prop(scope, init, "data", empty_s.into());
        set_prop(scope, init, "origin", empty_s.into());
        set_prop(scope, init, "lastEventId", empty_s.into());
        set_prop(scope, init, "source", worker_end);
        set_prop(scope, init, "ports", ports.into());
        me_ctor
            .new_instance(scope, &[ty.into(), init.into()])
            .inspect(|&ev| {
                if let Some(st) = crate::native::event::state_of(scope, ev) {
                    let tr = v8::Boolean::new(scope, true);
                    st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
                }
            })
            .unwrap_or_else(|| {
                let o = v8::Object::new(scope);
                set_prop(scope, o, "type", ty.into());
                set_prop(scope, o, "ports", ports.into());
                o
            })
    } else {
        let o = v8::Object::new(scope);
        set_prop(scope, o, "type", ty.into());
        set_prop(scope, o, "ports", ports.into());
        o
    };

    let restore = call_global(scope, global, "_maskMainThreadGlobals", &[])
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let prev_self = super::worker_d1m::swap_win_slot_self(scope, global, wself.into());
    let sw_url = get_prop(scope, inst, "shim")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|s| get_prop(scope, s, "_url"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let caught: Option<Local<v8::Value>> = {
        v8::tc_scope!(let tc, scope);
        let handler =
            get_prop(tc, wscope, "onconnect").and_then(|v| Local::<v8::Function>::try_from(v).ok());
        if let Some(h) = handler {
            let _ = h.call(tc, wself.into(), &[evt.into()]);
        }
        if !tc.has_caught() {
            if let Some(et_obj) = et {
                let _ = call_method(tc, et_obj, "dispatchEvent", &[evt.into()]);
            }
        }
        if tc.has_caught() {
            let ex = tc.exception();
            let msg = tc.message();
            if let Some(e) = ex {
                super::worker_classic_d1m::stamp_err_loc(tc, e, msg, Some(&sw_url));
            }
            tc.reset();
            ex
        } else {
            None
        }
    };
    if let Some((ws, prev)) = prev_self {
        set_prop(scope, ws, "self", prev);
    }
    if let Some(r) = restore {
        let _ = r.call(scope, global.into(), &[]);
    }
    if let Some(ex) = caught {
        sw_log_error(scope, global, ex);
        super::worker_classic_d1m::report_worker_exception(
            scope,
            global,
            Some(wscope),
            Some(wself),
            et,
            None,
            ex,
            &sw_url,
        );
    }
}

unsafe extern "C" fn cb_sw_then_return_code(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    ReturnValue::from_function_callback_info(info).set(args.data());
}

unsafe extern "C" fn cb_sw_then_preload(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(inst) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let Ok(res) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    super::worker_csp_d1m::copy_response_policy_meta(scope, res, inst);
    let Some(shim) =
        get_prop(scope, inst, "shim").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(fu) = get_prop(scope, res, "fetchUrl") {
        if fu.boolean_value(scope) {
            set_prop(scope, shim, "_url", fu);
        }
    }
    if let Some(err) = get_prop(scope, res, "error") {
        if err.boolean_value(scope) {
            set_prop(scope, inst, "fetchError", err);
        }
    }
    let is_mod = get_prop(scope, inst, "workerType")
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "module");
    let ct = get_prop(scope, res, "contentType")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    if let Some(ct_s) = ct.filter(|s| !s.is_empty()) {
        if !super::worker_loader_d1m::is_worker_js_mime(&ct_s) {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            ReturnValue::from_function_callback_info(info).set(undef);
            return;
        }
    }
    let code = get_prop(scope, res, "code").unwrap_or_else(|| v8::undefined(scope).into());
    if is_mod {
        if let Some(p) = super::worker_d1m::promise_resolve(scope, global, code) {
            ReturnValue::from_function_callback_info(info).set(p);
        }
        return;
    }
    let preload_p = call_global(scope, global, "_preloadWorkerImports", &[shim.into(), code]);
    if let Some(p) = preload_p.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
        let cb = mk_fn(scope, cb_sw_then_return_code, "", 0, code);
        if let Some(chained) = call_method(scope, p, "then", &[cb.into()]) {
            ReturnValue::from_function_callback_info(info).set(chained);
        }
    }
}

unsafe extern "C" fn cb_sw_then_run(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(inst) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let code = args.get(0);
    set_prop(scope, inst, "code", code);
    if !code.is_string() {
        sw_fire_clients_error(scope, global, inst);
        return;
    }
    let is_mod = get_prop(scope, inst, "workerType")
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "module");
    let code_str = code.to_rust_string_lossy(scope);
    if is_mod {
        if let Some(shim) =
            get_prop(scope, inst, "shim").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(wscope) = sw_make_scope(scope, global, inst, shim) {
                set_prop(scope, inst, "scope", wscope.into());
                super::worker_d1m::run_shared_module_worker(
                    scope, global, inst, shim, wscope, &code_str,
                );
                return;
            }
        }
        sw_fire_clients_error(scope, global, inst);
        return;
    }

    if let Some(shim) =
        get_prop(scope, inst, "shim").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let sw_url = get_prop(scope, shim, "_url")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if let Some(wscope) = sw_make_scope(scope, global, inst, shim) {
            set_prop(scope, inst, "scope", wscope.into());
            let wself = get_prop(scope, inst, "wself")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .unwrap_or(wscope);
            let chain = get_prop(scope, inst, "scopeChain").unwrap_or_else(|| wscope.into());
            let et =
                get_prop(scope, inst, "_et").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            match super::worker_classic_d1m::eval_classic_worker_script(
                scope,
                global,
                -1,
                wself,
                wscope,
                chain,
                &code_str,
                Some(&sw_url),
                false,
            ) {
                super::worker_classic_d1m::ClassicEvalResult::ParseError(ex_opt) => {
                    if let Some(ex) = ex_opt {
                        sw_log_error(scope, global, ex);
                    }
                    sw_fire_clients_error(scope, global, inst);
                    return;
                }
                super::worker_classic_d1m::ClassicEvalResult::RuntimeError(Some(ex)) => {
                    sw_log_error(scope, global, ex);
                    set_prop(scope, inst, "error", ex);
                    super::worker_classic_d1m::report_worker_exception(
                        scope,
                        global,
                        Some(wscope),
                        Some(wself),
                        et,
                        None,
                        ex,
                        &sw_url,
                    );
                }
                _ => {}
            }
        }
    }
    sw_drain_pending_ports(scope, global, inst);
}

fn schedule_async_error_on(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) {
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let ty = v8_str(scope, "error");
    let Some(ev) = ev_ctor.new_instance(scope, &[ty.into()]) else {
        return;
    };
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        let tr = v8::Boolean::new(scope, true);
        st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
    }
    let Some(dis_fn) = get_prop(scope, target, "dispatchEvent")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(bound) = call_method(scope, dis_fn, "bind", &[target.into(), ev.into()]) {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[bound, z.into()]);
    }
}

unsafe extern "C" fn cb_sw_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        super::convert::throw_type_error(
            scope,
            "Failed to construct 'SharedWorker': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() < 1 {
        super::convert::throw_type_error(
            scope,
            "Failed to construct 'SharedWorker': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(url_js) = args.get(0).to_string(scope) else {
        return;
    };
    let opt_arg = (args.length() >= 2).then(|| args.get(1));
    let Some(opts) = parse_worker_options(scope, opt_arg, true, "SharedWorker") else {
        return;
    };
    let raw_url = url_js.to_rust_string_lossy(scope);
    let Some(abs_url) =
        super::worker_d1m::resolve_worker_ctor_url(scope, global, &raw_url, "SharedWorker")
    else {
        return;
    };

    let this = args.this();
    let null_v = v8::null(scope);
    set_prop(scope, this, "onerror", null_v.into());
    let abs_v = v8_str(scope, &abs_url);
    let nm_v = v8_str(scope, &opts.name);
    super::dom_shims_d1c::install_hidden_val(scope, this, "_url", abs_v.into());
    super::dom_shims_d1c::install_hidden_val(scope, this, "_name", nm_v.into());
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);

    let (_, part_key) = context_partition_key(scope, global);
    let key = format!("{part_key}\0{abs_url}\0{}", opts.name);
    let key_v = v8_str(scope, &key);

    let Some(map) = get_prop(scope, global, "__sharedWorkerInstances")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };

    let Some(pair) = call_global(scope, global, "_newPortPair", &[])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let page_end = pair
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let worker_end = pair
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(slot) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_prop(scope, slot, "port", page_end);
    }

    let inst = if let Some(existing) = map
        .get(scope, key_v.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        // HTML §10.2.6.4 step 11.4: option mismatch (type or credentials) fires an
        // async error event on the new SharedWorker handle without connecting.
        let ex_type = get_prop(scope, existing, "workerType")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "classic".to_string());
        let ex_creds = get_prop(scope, existing, "credentials")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "same-origin".to_string());
        if ex_type != opts.worker_type || ex_creds != opts.credentials {
            schedule_async_error_on(scope, global, this);
            return;
        }
        if let Some(w_id) = get_prop(scope, existing, "wid") {
            super::dom_shims_d1c::install_hidden_val(scope, this, "__diting_wid", w_id);
        }
        if let Some(clients) =
            get_prop(scope, existing, "clients").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let clen = clients.length();
            clients.set_index(scope, clen, this.into());
        }
        existing
    } else {
        let inst = v8::Object::new(scope);
        let wid_s = super::worker_d1m::next_worker_wid("sw");
        let wid_v = v8_str(scope, &wid_s);
        set_prop(scope, inst, "wid", wid_v.into());
        super::dom_shims_d1c::install_hidden_val(scope, this, "__diting_wid", wid_v.into());
        let fl = v8::Boolean::new(scope, false);
        let shim = v8::Object::new(scope);
        let imported = v8::Object::new(scope);
        let ty_v = v8_str(scope, &opts.worker_type);
        let cr_v = v8_str(scope, &opts.credentials);
        set_prop(scope, shim, "_url", abs_v.into());
        set_prop(scope, shim, "_imported", imported.into());
        let pending = v8::Array::new(scope, 0);
        let connected = v8::Array::new(scope, 0);
        let clients = v8::Array::new(scope, 1);
        clients.set_index(scope, 0, this.into());
        set_prop(scope, inst, "code", null_v.into());
        set_prop(scope, inst, "scope", null_v.into());
        set_prop(scope, inst, "ready", fl.into());
        set_prop(scope, inst, "closed", fl.into());
        set_prop(scope, inst, "mapKey", key_v.into());
        set_prop(scope, inst, "onerror", null_v.into());
        set_prop(scope, inst, "shim", shim.into());
        set_prop(scope, inst, "pendingPorts", pending.into());
        set_prop(scope, inst, "connectedPorts", connected.into());
        set_prop(scope, inst, "clients", clients.into());
        set_prop(scope, inst, "workerName", nm_v.into());
        set_prop(scope, inst, "workerType", ty_v.into());
        set_prop(scope, inst, "credentials", cr_v.into());
        let _ = map.set(scope, key_v.into(), inst.into());

        let src_opts = v8::Object::new(scope);
        let st_v = v8::Boolean::new(scope, true);
        set_prop(scope, src_opts, "workerType", ty_v.into());
        set_prop(scope, src_opts, "credentials", cr_v.into());
        set_prop(scope, src_opts, "skipTiming", st_v.into());
        if let Some(p1) = call_global(
            scope,
            global,
            "_workerSourceFor",
            &[abs_v.into(), src_opts.into()],
        )
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let f1 = mk_fn(scope, cb_sw_then_preload, "", 1, inst.into());
            if let Some(p2) = call_method(scope, p1, "then", &[f1.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let f2 = mk_fn(scope, cb_sw_then_run, "", 1, inst.into());
                let _ = call_method(scope, p2, "then", &[f2.into()]);
            }
        }
        inst
    };
    super::dom_shims_d1c::install_hidden_val(scope, this, "_inst", inst.into());

    let ready = get_prop(scope, inst, "ready")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let has_scope = get_prop(scope, inst, "scope")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if ready && has_scope {
        sw_connect_port(scope, global, inst, worker_end);
    } else if let Some(pending) =
        get_prop(scope, inst, "pendingPorts").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let idx = pending.length();
        pending.set_index(scope, idx, worker_end);
    }
}

pub fn install_sharedworker(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(existing) = get_prop(scope, global, "SharedWorker") {
        if !existing.is_undefined() {
            return;
        }
    }
    let has_map = get_prop(scope, global, "__sharedWorkerInstances")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !has_map {
        let m = v8::Map::new(scope);
        set_prop(scope, global, "__sharedWorkerInstances", m.into());
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let ctor = mk_ctor(scope, cb_sw_ctor, "SharedWorker", 1, undef);
    if let Some(et) =
        get_prop(scope, global, "EventTarget").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let (Some(et_proto), Some(sw_proto)) = (
            get_prop(scope, et, "prototype"),
            get_prop(scope, ctor.into(), "prototype")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) {
            let _ = sw_proto.set_prototype(scope, et_proto);
            let _ = ctor.set_prototype(scope, et.into());
        }
    }
    set_prop(scope, global, "SharedWorker", ctor.into());
    let acc_arr = v8::Array::new(scope, 1);
    let s_err = v8_str(scope, "onerror");
    acc_arr.set_index(scope, 0, s_err.into());
    let _ = call_global(scope, global, "__acc", &[ctor.into(), acc_arr.into()]);
    let _ = call_global(scope, global, "__diting_markNative", &[ctor.into()]);
}
