//! structuredClone and SharedWorker.
//!
//! Replaces `structured_clone.js` and `sharedworker.js`.

use crate::webidl::core::v8_helpers::rv_opt;
use v8::{self, Local};

use super::clone_helpers::cb_structured_clone;
use crate::webidl::dom::dom_wrap_sel::{mk_ctor, mk_fn};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};

pub use super::clone_helpers::install_structured_clone;
pub(crate) use super::clone_helpers::{
    structured_clone_value, structured_clone_with_transfer_ports,
};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_structured_clone, cb_sw_ctor, cb_sw_then_preload, cb_sw_then_return_code, cb_sw_then_run,
    cb_sw_scope_add, cb_sw_scope_remove, cb_sw_scope_close,
);

// ============================================================================
// 2. sharedworker.js
// ============================================================================

pub(crate) use super::worker_core::{context_partition_key, parse_worker_options};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, prop_arr, prop_bool, prop_fn, prop_map, prop_obj, prop_str,
    prop_str_lossy, set_prop_bool, webidl_cb,
};

webidl_cb!(fn cb_sw_scope_add(scope, args) {
    if let Some(et) = as_obj(args.data()) {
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
});

webidl_cb!(fn cb_sw_scope_remove(scope, args) {
    if let Some(et) = as_obj(args.data()) {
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
});

webidl_cb!(fn cb_sw_scope_close(scope, args) -> Option<()> {
    let inst = as_obj(args.data())?;
    let main_ctx = inst
        .get_creation_context(scope)
        .unwrap_or_else(|| scope.get_current_context());
    v8::scope!(let hs, scope);
    let scope = &mut v8::ContextScope::new(hs, main_ctx);
    let global = main_ctx.global(scope);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, inst, "closed", tr.into());
    if let Some(shim) = prop_obj(scope, inst, "shim") {
        set_prop(scope, shim, "_closed", tr.into());
        super::worker_net::terminate_child_workers(scope, shim);
    }
    super::worker_module_v8::dispose_for_owner(scope, inst);
    if let (Some(map), Some(key_v)) = (
        prop_map(scope, global, "__sharedWorkerInstances"),
        get_prop(scope, inst, "mapKey"),
    ) {
        let _ = map.delete(scope, key_v);
    }
    for arr_key in ["connectedPorts", "pendingPorts"] {
        if let Some(ports) = prop_arr(scope, inst, arr_key) {
            for i in 0..ports.length() {
                if let Some(p) = idx_obj(scope, ports, i) {
                    crate::webidl::streams::message_port::close_port_internal(scope, global, p);
                }
            }
        }
    }
});

fn sw_make_scope<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    inst: Local<'s, v8::Object>,
    shim: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let is_mod = get_prop(scope, inst, "workerType")
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "module");
    let imp = if is_mod {
        super::worker_core::make_module_reject_import_scripts(scope)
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
    .and_then(as_obj)?;
    let wid_s = prop_str(scope, inst, "wid").unwrap_or_default();
    if url_v
        .to_rust_string_lossy(scope)
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("data:")
    {
        let part_arr = v8::Array::new(scope, 2);
        let ov = v8_str(scope, "null");
        let pv = v8_str(scope, &format!("opaque:sw:{wid_s}"));
        part_arr.set_index(scope, 0, ov.into());
        part_arr.set_index(scope, 1, pv.into());
        crate::webidl::core::v8_util::priv_set(
            scope,
            wscope,
            b"diting:worker_part_key",
            part_arr.into(),
        );
    }
    super::worker_net::attach_worker_network_wrappers(scope, global, wscope, &wid_s, Some(shim));
    let null_v = v8::null(scope);
    set_prop(scope, wscope, "onconnect", null_v.into());
    set_prop(scope, wscope, "onerror", null_v.into());
    let nm_v = get_prop(scope, inst, "workerName").unwrap_or_else(|| v8_str(scope, "").into());
    set_prop(scope, wscope, "name", nm_v);
    let et = prop_fn(scope, global, "EventTarget")
        .and_then(|c| c.new_instance(scope, &[]))
        .unwrap_or_else(|| v8::Object::new(scope));
    set_prop(scope, inst, "_et", et.into());
    super::worker_csp::install_worker_csp_checker(scope, global, wscope, inst, Some(et));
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
    if let Some(dis_fn) = prop_obj(scope, et, "dispatchEvent") {
        if let Some(bound) = call_method(scope, dis_fn, "bind", &[et.into()]) {
            set_prop(scope, wscope, "dispatchEvent", bound);
        }
    }
    set_prop(scope, wscope, "close", f_close.into());
    super::worker_classic::define_readonly_self(scope, wscope, wscope);
    set_prop(scope, wscope, "globalThis", wscope.into());
    set_prop(scope, shim, "_workerSelf", wscope.into());
    set_prop(scope, shim, "_workerRaw", wscope.into());
    set_prop(scope, inst, "wself", wscope.into());
    super::worker_classic::attach_worker_timers(scope, global, wscope, shim, et, None, -1);
    Some(wscope)
}

fn sw_log_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'_, v8::Value>,
) {
    let Some(cons) = prop_obj(scope, global, "console") else {
        return;
    };
    let pfx = v8_str(scope, "SharedWorker error:");
    let err_obj = as_obj(err);
    let msg = err_obj
        .and_then(|o| get_prop(scope, o, "message"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let stk = err_obj
        .and_then(|o| get_prop(scope, o, "stack"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let _ = call_method(scope, cons, "error", &[pfx.into(), msg, stk]);
}

pub(crate) fn sw_drain_pending_ports(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    inst: Local<'_, v8::Object>,
) {
    set_prop_bool(scope, inst, "ready", true);
    let pending = prop_arr(scope, inst, "pendingPorts");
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

pub(crate) fn sw_fire_clients_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    inst: Local<'_, v8::Object>,
) {
    if let (Some(map), Some(key_v)) = (
        prop_map(scope, global, "__sharedWorkerInstances"),
        get_prop(scope, inst, "mapKey"),
    ) {
        let _ = map.delete(scope, key_v);
    }
    let Some(clients) = prop_arr(scope, inst, "clients") else {
        return;
    };
    let Some(ev_ctor) = prop_fn(scope, global, "Event") else {
        return;
    };
    let ty = v8_str(scope, "error");
    let tr = v8::Boolean::new(scope, true);
    for i in 0..clients.length() {
        if let Some(client) = idx_obj(scope, clients, i) {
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
    if prop_bool(scope, inst, "closed") {
        if let Some(po) = as_obj(worker_end) {
            crate::webidl::streams::message_port::close_port_internal(scope, global, po);
        }
        return;
    }
    if let Some(cp) = prop_arr(scope, inst, "connectedPorts") {
        let clen = cp.length();
        cp.set_index(scope, clen, worker_end);
    }
    let Some(wscope) = prop_obj(scope, inst, "scope") else {
        return;
    };
    let wself = prop_obj(scope, inst, "wself").unwrap_or(wscope);
    let et = prop_obj(scope, inst, "_et");
    if let Some(po) = as_obj(worker_end) {
        crate::webidl::dom::dom_shims_core::install_hidden_val(
            scope,
            po,
            "__diting_swInst",
            inst.into(),
        );
    }
    let ty = v8_str(scope, "connect");
    let ports = v8::Array::new(scope, 1);
    ports.set_index(scope, 0, worker_end);
    let evt = if let Some(me_ctor) = prop_fn(scope, global, "MessageEvent") {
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

    let prev_self = super::worker_core::swap_win_slot_self(scope, global, wself.into());
    let sw_url = prop_obj(scope, inst, "shim")
        .and_then(|s| get_prop(scope, s, "_url"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let caught: Option<Local<v8::Value>> = {
        v8::tc_scope!(let tc, scope);
        let handler = prop_fn(tc, wscope, "onconnect");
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
                super::worker_classic::stamp_err_loc(tc, e, msg, Some(&sw_url));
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
    if let Some(ex) = caught {
        sw_log_error(scope, global, ex);
        super::worker_classic::report_worker_exception(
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

webidl_cb!(fn cb_sw_then_return_code(scope, args, mut rv) {
    rv.set(args.data());
});

webidl_cb!(fn cb_sw_then_preload(scope, global, args, mut rv) -> Option<()> {
    let inst = as_obj(args.data())?;
    let res = as_obj(args.get(0))?;
    super::worker_csp::copy_response_policy_meta(scope, res, inst);
    let shim = prop_obj(scope, inst, "shim")?;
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
    let ct = prop_str(scope, res, "contentType");
    if let Some(ct_s) = ct.filter(|s| !s.is_empty()) {
        if !super::worker_loader::is_worker_js_mime(&ct_s) {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            rv.set(undef);
            return None;
        }
    }
    let code = get_prop(scope, res, "code").unwrap_or_else(|| v8::undefined(scope).into());
    if is_mod {
        rv_opt(&mut rv, super::worker_core::promise_resolve(scope, global, code));
        return None;
    }
    let preload_p = call_global(scope, global, "_preloadWorkerImports", &[shim.into(), code]);
    if let Some(p) = preload_p.and_then(as_obj) {
        let cb = mk_fn(scope, cb_sw_then_return_code, "", 0, code);
        rv_opt(&mut rv, call_method(scope, p, "then", &[cb.into()]));
    }
});

webidl_cb!(fn cb_sw_then_run(scope, global, args) -> Option<()> {
    let inst = as_obj(args.data())?;
    let code = args.get(0);
    set_prop(scope, inst, "code", code);
    if !code.is_string() {
        sw_fire_clients_error(scope, global, inst);
        return None;
    }
    let is_mod = get_prop(scope, inst, "workerType")
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "module");
    let code_str = code.to_rust_string_lossy(scope);
    if is_mod {
        if let Some(shim) = prop_obj(scope, inst, "shim") {
            if let Some(wscope) = sw_make_scope(scope, global, inst, shim) {
                set_prop(scope, inst, "scope", wscope.into());
                super::worker_core::run_shared_module_worker(
                    scope, global, inst, shim, wscope, &code_str,
                );
                return None;
            }
        }
        sw_fire_clients_error(scope, global, inst);
        return None;
    }

    if let Some(shim) = prop_obj(scope, inst, "shim") {
        let sw_url = prop_str(scope, shim, "_url").unwrap_or_default();
        if let Some(wscope_tpl) = sw_make_scope(scope, global, inst, shim) {
            let Some(wglobal) = super::worker_module_v8::register_worker_classic_context(
                scope,
                global,
                super::worker_module_v8::WorkerModKind::Shared,
                inst,
                shim,
                wscope_tpl,
                &sw_url,
            ) else {
                sw_fire_clients_error(scope, global, inst);
                return None;
            };
            let et = prop_obj(scope, inst, "_et");
            match super::worker_module_eval::eval_script_in_worker_context(
                scope,
                global,
                wglobal,
                &code_str,
                Some(&sw_url),
                false,
            ) {
                Some(super::worker_classic::ClassicEvalResult::ParseError(ex_opt)) => {
                    if let Some(ex) = ex_opt {
                        sw_log_error(scope, global, ex);
                    }
                    sw_fire_clients_error(scope, global, inst);
                    return None;
                }
                Some(super::worker_classic::ClassicEvalResult::RuntimeError(Some(ex))) => {
                    sw_log_error(scope, global, ex);
                    set_prop(scope, inst, "error", ex);
                    super::worker_classic::report_worker_exception(
                        scope,
                        global,
                        Some(wglobal),
                        Some(wglobal),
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
});

fn schedule_async_error_on(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) {
    let Some(ev_ctor) = prop_fn(scope, global, "Event") else {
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
    let Some(dis_fn) = prop_obj(scope, target, "dispatchEvent") else {
        return;
    };
    if let Some(bound) = call_method(scope, dis_fn, "bind", &[target.into(), ev.into()]) {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[bound, z.into()]);
    }
}

webidl_cb!(fn cb_sw_ctor(scope, args) -> Option<()> {
    if !args.is_construct_call() {
        crate::webidl::core::convert::throw_type_error(
            scope,
            "Failed to construct 'SharedWorker': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    if args.length() < 1 {
        crate::webidl::core::convert::throw_type_error(
            scope,
            "Failed to construct 'SharedWorker': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let url_js = args.get(0).to_string(scope)?;
    let opt_arg = (args.length() >= 2).then(|| args.get(1));
    let opts = parse_worker_options(scope, opt_arg, true, "SharedWorker")?;
    let raw_url = url_js.to_rust_string_lossy(scope);
    let abs_url = super::worker_core::resolve_worker_ctor_url(scope, global, &raw_url, "SharedWorker")?;

    let this = args.this();
    let null_v = v8::null(scope);
    set_prop(scope, this, "onerror", null_v.into());
    let abs_v = v8_str(scope, &abs_url);
    let nm_v = v8_str(scope, &opts.name);
    crate::webidl::dom::dom_shims_core::install_hidden_val(scope, this, "_url", abs_v.into());
    crate::webidl::dom::dom_shims_core::install_hidden_val(scope, this, "_name", nm_v.into());
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);

    let sw_controlled =
        super::service_worker_fetch::sw_entry_for_element_or_incumbent(scope, global, None)
            .is_some();
    if !sw_controlled
        && super::worker_isolate_shared::try_construct_threaded_shared_worker(
            scope, global, this, &abs_url, &opts,
        )
    {
        return None;
    }

    let (_, part_key) = context_partition_key(scope, global);
    let key = format!("{part_key}\0{abs_url}\0{}", opts.name);
    let key_v = v8_str(scope, &key);

    let map = prop_map(scope, global, "__sharedWorkerInstances")?;

    let pair = call_global(scope, global, "_newPortPair", &[]).and_then(as_arr)?;
    let page_end = pair
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let worker_end = pair
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(slot) =
        Some(crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this))
    {
        set_prop(scope, slot, "port", page_end);
    }

    let inst = if let Some(existing) = map.get(scope, key_v.into()).and_then(as_obj) {
        // HTML §10.2.6.4 step 11.4: option mismatch (type, credentials, or
        // extendedLifetime) fires an async error event on the new SharedWorker
        // handle without connecting.
        let ex_type =
            prop_str_lossy(scope, existing, "workerType").unwrap_or_else(|| "classic".to_string());
        let ex_creds = prop_str_lossy(scope, existing, "credentials")
            .unwrap_or_else(|| "same-origin".to_string());
        let ex_ext_lt = prop_bool(scope, existing, "extendedLifetime");
        if ex_type != opts.worker_type
            || ex_creds != opts.credentials
            || ex_ext_lt != opts.extended_lifetime
        {
            schedule_async_error_on(scope, global, this);
            return None;
        }
        if let Some(w_id) = get_prop(scope, existing, "wid") {
            crate::webidl::dom::dom_shims_core::install_hidden_val(scope, this, "__diting_wid", w_id);
        }
        if let Some(clients) = prop_arr(scope, existing, "clients") {
            let clen = clients.length();
            clients.set_index(scope, clen, this.into());
        }
        existing
    } else {
        let inst = v8::Object::new(scope);
        let wid_s = super::worker_core::next_worker_wid("sw");
        let wid_v = v8_str(scope, &wid_s);
        set_prop(scope, inst, "wid", wid_v.into());
        crate::webidl::dom::dom_shims_core::install_hidden_val(scope, this, "__diting_wid", wid_v.into());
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
        set_prop_bool(scope, inst, "extendedLifetime", opts.extended_lifetime);
        let _ = map.set(scope, key_v.into(), inst.into());

        let src_opts = v8::Object::new(scope);
        let st_v = v8::Boolean::new(scope, true);
        set_prop(scope, src_opts, "workerType", ty_v.into());
        set_prop(scope, src_opts, "credentials", cr_v.into());
        set_prop(scope, src_opts, "skipTiming", st_v.into());
        crate::webidl::core::v8_util::set_prop_str(scope, src_opts, "destination", "sharedworker");
        if let Some(p1) = call_global(
            scope,
            global,
            "_workerSourceFor",
            &[abs_v.into(), src_opts.into()],
        )
        .and_then(as_obj)
        {
            let f1 = mk_fn(scope, cb_sw_then_preload, "", 1, inst.into());
            if let Some(p2) = call_method(scope, p1, "then", &[f1.into()]).and_then(as_obj) {
                let f2 = mk_fn(scope, cb_sw_then_run, "", 1, inst.into());
                let _ = call_method(scope, p2, "then", &[f2.into()]);
            }
        }
        inst
    };
    crate::webidl::dom::dom_shims_core::install_hidden_val(scope, this, "_inst", inst.into());

    let ready = prop_bool(scope, inst, "ready");
    let has_scope = prop_bool(scope, inst, "scope");
    if ready && has_scope {
        sw_connect_port(scope, global, inst, worker_end);
    } else if let Some(pending) = prop_arr(scope, inst, "pendingPorts") {
        let idx = pending.length();
        pending.set_index(scope, idx, worker_end);
    }
});

pub fn install_sharedworker(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(existing) = get_prop(scope, global, "SharedWorker") {
        if !existing.is_undefined() {
            return;
        }
    }
    let has_map = prop_bool(scope, global, "__sharedWorkerInstances");
    if !has_map {
        let m = v8::Map::new(scope);
        set_prop(scope, global, "__sharedWorkerInstances", m.into());
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let ctor = mk_ctor(scope, cb_sw_ctor, "SharedWorker", 1, undef);
    if let Some(et) = prop_obj(scope, global, "EventTarget") {
        if let (Some(et_proto), Some(sw_proto)) = (
            get_prop(scope, et, "prototype"),
            prop_obj(scope, ctor.into(), "prototype"),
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
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markNative",
        &[ctor.into()],
    );
}
