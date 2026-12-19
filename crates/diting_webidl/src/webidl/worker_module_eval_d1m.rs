//! Async continuation callbacks and module evaluation helpers for
//! `worker_module_v8_d1m.rs` (native V8 ES Module Workers).

use v8::Local;

use diting_runtime::modules::RequestedModuleType;

use super::blob_form_d1e::{get_prop, v8_str};
use super::crypto_keys_d1p::b64_decode_std;
use super::csp_report_d2::flush_csp_violations;
use super::v8_util::{
    as_arr, as_obj, idx_bool, idx_f64, idx_i32, idx_obj, idx_str_lossy, prop_bool, prop_obj,
    prop_str, prop_str_lossy, set_prop_bool, webidl_cb,
};
use super::worker_classic_d1m::{report_worker_exception, stamp_err_loc};
use super::worker_d1m::{
    call_method, drain_worker_pending_messages, fire_worker_bootstrap_error, fire_worker_error,
    log_console_error, mk_step_fn, unpack_step_data,
};
use super::worker_module_d1m::is_worker_js_mime;
use super::worker_module_v8_d1m::{
    apply_redirect_fragment, compile_and_register_module, is_json_mime, load_children_promise_opts,
    mod_type_from_code, realm_id_for_global, registry_from_scope, worker_module_resolve_callback,
    WorkerModKind, WorkerModuleSlot,
};

pub(super) fn fire_bootstrap_fail(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    kind: WorkerModKind,
    owner: Local<'_, v8::Object>,
) {
    match kind {
        WorkerModKind::Dedicated => {
            set_prop_bool(scope, owner, "_moduleReady", true);
            fire_worker_bootstrap_error(scope, global, owner);
        }
        WorkerModKind::Shared => {
            super::clone_worker_d1h::sw_fire_clients_error(scope, global, owner);
        }
    }
}

fn settle_dyn_resolver(
    scope: &mut v8::PinScope<'_, '_>,
    reg: &WorkerModuleSlot,
    realm_id: u64,
    resolver_id: u64,
    ok: bool,
    val: Local<'_, v8::Value>,
) {
    let entry = {
        let mut borrow = reg.borrow_mut();
        borrow.realms.get_mut(&realm_id).and_then(|r| {
            let wctx = r.context.clone();
            r.pending_resolvers
                .remove(&resolver_id)
                .map(|res| (wctx, res))
        })
    };
    let Some((wctx_g, res_g)) = entry else {
        return;
    };
    v8::scope!(let hs, scope);
    let wctx = Local::new(hs, wctx_g);
    let wscope = &mut v8::ContextScope::new(hs, wctx);
    let res = Local::new(wscope, res_g);
    if ok {
        let _ = res.resolve(wscope, val);
    } else {
        // Ensure rejections created in the main realm (TypeError / SyntaxError)
        // are materialized as errors from the worker realm's own intrinsics.
        let mut rej_val = val;
        if let Some(err_obj) = as_obj(val) {
            let wglobal = wctx.global(wscope);
            let is_worker_err = prop_obj(wscope, wglobal, "Error")
                .and_then(|e| err_obj.instance_of(wscope, e))
                .unwrap_or(false);
            if !is_worker_err {
                let ename = prop_str(wscope, err_obj, "name").unwrap_or_default();
                let emsg = prop_str(wscope, err_obj, "message").unwrap_or_default();
                if ename == "SyntaxError" {
                    let ms = v8_str(wscope, &emsg);
                    rej_val = v8::Exception::syntax_error(wscope, ms);
                } else if ename == "TypeError" {
                    let ms = v8_str(wscope, &emsg);
                    rej_val = v8::Exception::type_error(wscope, ms);
                }
            }
        }
        let _ = res.reject(wscope, rej_val);
    }
}

fn handle_root_eval_ok<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    kind: WorkerModKind,
    bctx: Local<'_, v8::Array>,
    owner: Local<'s, v8::Object>,
) {
    match kind {
        WorkerModKind::Dedicated => {
            let slot = idx_i32(scope, bctx, 2).unwrap_or(0);
            set_prop_bool(scope, owner, "_moduleReady", true);
            drain_worker_pending_messages(scope, global, slot, owner);
        }
        WorkerModKind::Shared => {
            super::clone_worker_d1h::sw_drain_pending_ports(scope, global, owner);
        }
    }
}

fn handle_root_eval_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    kind: WorkerModKind,
    owner: Local<'_, v8::Object>,
    mod_url: &str,
    exc: Local<'_, v8::Value>,
) {
    match kind {
        WorkerModKind::Dedicated => {
            set_prop_bool(scope, owner, "_moduleReady", true);
            log_console_error(scope, global, exc);
            fire_worker_error(scope, global, owner, exc);
        }
        WorkerModKind::Shared => {
            let wscope = prop_obj(scope, owner, "scope");
            let wself = prop_obj(scope, owner, "wself");
            let et = prop_obj(scope, owner, "_et");
            report_worker_exception(scope, global, wscope, wself, et, None, exc, mod_url);
            super::clone_worker_d1h::sw_drain_pending_ports(scope, global, owner);
        }
    }
}

/// Evaluates a string `setTimeout`/`setInterval` callback inside a module worker's
/// isolated `v8::Context`.
pub(super) fn try_eval_string_in_worker_mod_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wself_raw: Local<'_, v8::Object>,
    code: &str,
    script_url: &str,
) -> Option<Result<(), Local<'s, v8::Value>>> {
    let realm_id = realm_id_for_global(scope, wself_raw)?;
    let reg = registry_from_scope(scope)?;
    let wctx_g = {
        let borrow = reg.borrow();
        borrow.realms.get(&realm_id)?.context.clone()
    };
    let exc_g = {
        v8::scope!(let hs, scope);
        let wctx = Local::new(hs, wctx_g);
        let wscope = &mut v8::ContextScope::new(hs, wctx);
        let src_s = v8_str(wscope, code);
        let url_s = v8_str(wscope, script_url);
        let origin = v8::ScriptOrigin::new(
            wscope,
            url_s.into(),
            0,
            0,
            false,
            0,
            None,
            false,
            false,
            false,
            None,
        );
        v8::tc_scope!(let tc, wscope);
        let compiled =
            diting_runtime::vm::code_cache::compile_classic_cached(tc, code, src_s, Some(&origin));
        if tc.has_caught() || compiled.is_none() {
            let ex = tc.exception();
            let msg = tc.message();
            if let Some(e) = ex {
                stamp_err_loc(tc, e, msg, Some(script_url));
            }
            let out = ex.map(|e| v8::Global::new(tc, e));
            tc.reset();
            out
        } else {
            let _ = compiled.and_then(|sc| sc.run(tc));
            if tc.has_caught() {
                let ex = tc.exception();
                let msg = tc.message();
                if let Some(e) = ex {
                    stamp_err_loc(tc, e, msg, Some(script_url));
                }
                let out = ex.map(|e| v8::Global::new(tc, e));
                tc.reset();
                out
            } else {
                None
            }
        }
    };
    match exc_g {
        Some(eg) => Some(Err(Local::new(scope, eg))),
        None => Some(Ok(())),
    }
}

webidl_cb!(
    /// Async continuation callback for native V8 worker module graph loading & evaluation.
    /// Ops:
    ///  1: fetch Response check (ok, MIME, redirect fragment) -> r.text()
    ///  2: fetch text -> compile & load children
    /// 10: root static graph ready -> instantiate & evaluate
    /// 11: root static graph load/compile error -> bootstrap Event("error")
    /// 12: root module evaluation fulfilled -> drain pending messages/ports
    /// 13: root module evaluation rejected -> runtime ErrorEvent
    /// 20: dynamic import graph ready -> instantiate & evaluate -> settle resolver
    /// 21: dynamic import graph failed -> reject resolver
    /// 22: dynamic import eval fulfilled -> resolve with namespace
    /// 23: dynamic import eval rejected -> reject resolver
    pub(super) fn cb_worker_mod_step(scope, args, mut rv) {
        let Some((op, payload)) = unpack_step_data(scope, args.data()) else {
            return;
        };
        let global = scope.get_current_context().global(scope);
        let Some(reg) = registry_from_scope(scope) else {
            return;
        };

        match op {
            1 => {
                let Some(fbox) = as_arr(payload) else {
                    return;
                };
                let Some(r) = as_obj(args.get(0)) else {
                    return;
                };
                let realm_id = idx_f64(scope, fbox, 0).unwrap_or(0.0) as u64;
                let req_url = idx_str_lossy(scope, fbox, 1).unwrap_or_default();
                let mod_type = idx_i32(scope, fbox, 2)
                    .map(mod_type_from_code)
                    .unwrap_or(RequestedModuleType::JavaScript);
                if !prop_bool(scope, r, "ok") {
                    if let Some(realm) = reg.borrow_mut().realms.get_mut(&realm_id) {
                        realm.in_flight.remove(&(req_url.clone(), mod_type));
                    }
                    let msg = v8_str(
                        scope,
                        &format!("Failed to fetch dynamically imported module: {req_url}"),
                    );
                    scope.throw_exception(v8::Exception::type_error(scope, msg));
                    return;
                }
                let ct = prop_obj(scope, r, "headers")
                    .and_then(|h| {
                        let k = v8_str(scope, "content-type");
                        call_method(scope, h, "get", &[k.into()])
                    })
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let mime_ok = match mod_type {
                    RequestedModuleType::JavaScript => !ct.trim().is_empty() && is_worker_js_mime(&ct),
                    RequestedModuleType::Json => !ct.trim().is_empty() && is_json_mime(&ct),
                    RequestedModuleType::Css => false,
                    RequestedModuleType::Text => true,
                };
                if !mime_ok {
                    if let Some(realm) = reg.borrow_mut().realms.get_mut(&realm_id) {
                        realm.in_flight.remove(&(req_url.clone(), mod_type));
                    }
                    let msg = v8_str(
                        scope,
                        &format!("Failed to load module script: unsupported MIME type \"{ct}\"."),
                    );
                    scope.throw_exception(v8::Exception::type_error(scope, msg));
                    return;
                }
                let resp_url = get_prop(scope, r, "__diting_raw_url")
                    .filter(|v| v.is_string())
                    .or_else(|| get_prop(scope, r, "url").filter(|v| v.is_string()))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let eff_url = apply_redirect_fragment(&req_url, &resp_url);
                if eff_url != req_url {
                    let owner_g = reg
                        .borrow()
                        .realms
                        .get(&realm_id)
                        .map(|realm| realm.owner.clone());
                    if let Some(og) = owner_g {
                        let owner_obj = Local::new(scope, og);
                        let csp_k = if mod_type == RequestedModuleType::Json {
                            "connect"
                        } else {
                            "script-elem"
                        };
                        if !super::worker_csp_d1m::check_worker_csp_rust(
                            scope, owner_obj, csp_k, &eff_url,
                        ) {
                            if let Some(realm) = reg.borrow_mut().realms.get_mut(&realm_id) {
                                realm.in_flight.remove(&(req_url.clone(), mod_type));
                            }
                            let msg = v8_str(
                                scope,
                                &format!("Refused to load module '{eff_url}' because it violates Content Security Policy."),
                            );
                            scope.throw_exception(v8::Exception::type_error(scope, msg));
                            return;
                        }
                    }
                }
                let eff_v = v8_str(scope, &eff_url);
                fbox.set_index(scope, 3, eff_v.into());
                if let Some(abp) = call_method(scope, r, "arrayBuffer", &[]) {
                    rv.set(abp);
                }
            }
            2 => {
                let Some(fbox) = as_arr(payload) else {
                    return;
                };
                let realm_id = idx_f64(scope, fbox, 0).unwrap_or(0.0) as u64;
                let req_url = idx_str_lossy(scope, fbox, 1).unwrap_or_default();
                let mod_type = idx_i32(scope, fbox, 2)
                    .map(mod_type_from_code)
                    .unwrap_or(RequestedModuleType::JavaScript);
                let eff_url = idx_str_lossy(scope, fbox, 3).unwrap_or_else(|| req_url.clone());
                let is_dynamic = idx_bool(scope, fbox, 4);
                if let Some(realm) = reg.borrow_mut().realms.get_mut(&realm_id) {
                    realm.in_flight.remove(&(req_url.clone(), mod_type));
                }
                let raw_arg = args.get(0);
                let code = if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(raw_arg) {
                    let bs = ab.get_backing_store();
                    let mut bytes = vec![0u8; bs.byte_length()];
                    for (dst, src) in bytes.iter_mut().zip(bs.iter()) {
                        *dst = src.get();
                    }
                    diting_runtime::modules::decode_utf8_bom_only(&bytes)
                } else {
                    raw_arg.to_rust_string_lossy(scope)
                };
                match compile_and_register_module(
                    scope, &reg, realm_id, &req_url, &eff_url, mod_type, &code,
                ) {
                    Ok((_, reqs)) => {
                        if let Some(p) =
                            load_children_promise_opts(scope, global, &reg, realm_id, &reqs, is_dynamic)
                        {
                            rv.set(p);
                        }
                    }
                    Err((ex_g, _)) => {
                        let ex = Local::new(scope, ex_g);
                        scope.throw_exception(ex);
                    }
                }
            }
            3 => {
                flush_csp_violations(scope, global);
                if let Some(fbox) = as_arr(payload) {
                    let realm_id = idx_f64(scope, fbox, 0).unwrap_or(0.0) as u64;
                    let req_url = idx_str_lossy(scope, fbox, 1).unwrap_or_default();
                    let mod_type = idx_i32(scope, fbox, 2)
                        .map(mod_type_from_code)
                        .unwrap_or(RequestedModuleType::JavaScript);
                    if let Some(realm) = reg.borrow_mut().realms.get_mut(&realm_id) {
                        realm.in_flight.remove(&(req_url, mod_type));
                    }
                }
                scope.throw_exception(args.get(0));
            }
            4 => {
                flush_csp_violations(scope, global);
                let Some(fbox) = as_arr(payload) else {
                    return;
                };
                let realm_id = idx_f64(scope, fbox, 0).unwrap_or(0.0) as u64;
                let req_url = idx_str_lossy(scope, fbox, 1).unwrap_or_default();
                let mod_type = idx_i32(scope, fbox, 2)
                    .map(mod_type_from_code)
                    .unwrap_or(RequestedModuleType::JavaScript);
                if let Some(realm) = reg.borrow_mut().realms.get_mut(&realm_id) {
                    realm.in_flight.remove(&(req_url.clone(), mod_type));
                }
                let raw_s = args.get(0).to_rust_string_lossy(scope);
                let parsed_obj = {
                    v8::tc_scope!(let tc, scope);
                    let sv = v8_str(tc, &raw_s);
                    let p = v8::json::parse(tc, sv).and_then(as_obj);
                    if tc.has_caught() {
                        tc.reset();
                    }
                    p
                };
                let Some(res) = parsed_obj else {
                    let msg = v8_str(scope, &format!("Failed to fetch module script: {req_url}"));
                    scope.throw_exception(v8::Exception::type_error(scope, msg));
                    return;
                };
                let ok = prop_bool(scope, res, "ok");
                let csp_blocked = prop_bool(scope, res, "cspBlocked");
                if !ok || csp_blocked {
                    let msg = v8_str(scope, &format!("Failed to fetch module script: {req_url}"));
                    scope.throw_exception(v8::Exception::type_error(scope, msg));
                    return;
                }
                let ct = prop_str_lossy(scope, res, "contentType").unwrap_or_default();
                let mime_ok = match mod_type {
                    RequestedModuleType::JavaScript => !ct.trim().is_empty() && is_worker_js_mime(&ct),
                    RequestedModuleType::Json => !ct.trim().is_empty() && is_json_mime(&ct),
                    RequestedModuleType::Css => false,
                    RequestedModuleType::Text => true,
                };
                if !mime_ok {
                    let msg = v8_str(
                        scope,
                        &format!("Failed to load module script: unsupported MIME type \"{ct}\"."),
                    );
                    scope.throw_exception(v8::Exception::type_error(scope, msg));
                    return;
                }
                let resp_url = prop_str_lossy(scope, res, "url").unwrap_or_default();
                let eff_url = apply_redirect_fragment(&req_url, &resp_url);
                let b64 = prop_str_lossy(scope, res, "bodyBase64").unwrap_or_default();
                let Some(bytes) = b64_decode_std(&b64) else {
                    let msg = v8_str(scope, &format!("Failed to decode module script: {req_url}"));
                    scope.throw_exception(v8::Exception::type_error(scope, msg));
                    return;
                };
                let code = diting_runtime::modules::decode_utf8_bom_only(&bytes);
                match compile_and_register_module(
                    scope, &reg, realm_id, &req_url, &eff_url, mod_type, &code,
                ) {
                    Ok((_, reqs)) => {
                        if let Some(p) =
                            load_children_promise_opts(scope, global, &reg, realm_id, &reqs, false)
                        {
                            rv.set(p);
                        }
                    }
                    Err((ex_g, _)) => {
                        let ex = Local::new(scope, ex_g);
                        scope.throw_exception(ex);
                    }
                }
            }
            10 => {
                let Some(bctx) = as_arr(payload) else {
                    return;
                };
                let realm_id = idx_f64(scope, bctx, 0).unwrap_or(0.0) as u64;
                let kind = if idx_i32(scope, bctx, 1).unwrap_or(0) == 1 {
                    WorkerModKind::Shared
                } else {
                    WorkerModKind::Dedicated
                };
                let Some(owner) = idx_obj(scope, bctx, 3) else {
                    return;
                };
                let mod_url = idx_str_lossy(scope, bctx, 4).unwrap_or_default();

                let (wctx_g, root_g) = {
                    let borrow = reg.borrow();
                    let Some(realm) = borrow.realms.get(&realm_id) else {
                        return;
                    };
                    let Some(&idx) = realm
                        .by_key
                        .get(&(mod_url.clone(), RequestedModuleType::JavaScript))
                    else {
                        fire_bootstrap_fail(scope, global, kind, owner);
                        return;
                    };
                    (realm.context.clone(), realm.modules[idx].handle.clone())
                };

                let eval_res = {
                    v8::scope!(let hs, scope);
                    let wctx = Local::new(hs, wctx_g);
                    let wscope = &mut v8::ContextScope::new(hs, wctx);
                    let root = Local::new(wscope, root_g);
                    v8::tc_scope!(let tc, wscope);
                    if root.get_status() == v8::ModuleStatus::Uninstantiated {
                        let inst = root.instantiate_module(tc, worker_module_resolve_callback);
                        if inst.is_none() || tc.has_caught() {
                            let ex = tc.exception().map(|e| v8::Global::new(tc, e));
                            tc.reset();
                            Err((true, ex))
                        } else {
                            Ok(())
                        }
                    } else {
                        Ok(())
                    }
                    .and_then(|()| {
                        let ev = root.evaluate(tc);
                        if tc.has_caught() || ev.is_none() {
                            let ex = tc.exception();
                            let msg = tc.message();
                            if let Some(e) = ex {
                                stamp_err_loc(tc, e, msg, Some(&mod_url));
                            }
                            let eg = ex.map(|e| v8::Global::new(tc, e));
                            tc.reset();
                            Err((false, eg))
                        } else {
                            match ev {
                                Some(v) => Ok(v8::Global::new(tc, v)),
                                None => Err((false, None)),
                            }
                        }
                    })
                };

                match eval_res {
                    Err((true, ex_g)) => {
                        if let Some(eg) = ex_g {
                            let ex = Local::new(scope, eg);
                            log_console_error(scope, global, ex);
                        }
                        fire_bootstrap_fail(scope, global, kind, owner);
                    }
                    Err((false, ex_g)) => {
                        let ex: Local<v8::Value> = ex_g
                            .map(|eg| Local::new(scope, eg))
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        handle_root_eval_error(scope, global, kind, owner, &mod_url, ex);
                    }
                    Ok(ev_g) => {
                        let ev_val = Local::new(scope, ev_g);
                        if let Some(po) = as_obj(ev_val) {
                            let f_ok = mk_step_fn(scope, cb_worker_mod_step, "", 1, 12, bctx.into());
                            let f_er = mk_step_fn(scope, cb_worker_mod_step, "", 1, 13, bctx.into());
                            let _ = call_method(scope, po, "then", &[f_ok.into(), f_er.into()]);
                        } else {
                            handle_root_eval_ok(scope, global, kind, bctx, owner);
                        }
                    }
                }
            }
            11 => {
                let Some(bctx) = as_arr(payload) else {
                    return;
                };
                let kind = if idx_i32(scope, bctx, 1).unwrap_or(0) == 1 {
                    WorkerModKind::Shared
                } else {
                    WorkerModKind::Dedicated
                };
                if let Some(owner) = idx_obj(scope, bctx, 3) {
                    log_console_error(scope, global, args.get(0));
                    fire_bootstrap_fail(scope, global, kind, owner);
                }
            }
            12 => {
                let Some(bctx) = as_arr(payload) else {
                    return;
                };
                let kind = if idx_i32(scope, bctx, 1).unwrap_or(0) == 1 {
                    WorkerModKind::Shared
                } else {
                    WorkerModKind::Dedicated
                };
                if let Some(owner) = idx_obj(scope, bctx, 3) {
                    handle_root_eval_ok(scope, global, kind, bctx, owner);
                }
            }
            13 => {
                let Some(bctx) = as_arr(payload) else {
                    return;
                };
                let kind = if idx_i32(scope, bctx, 1).unwrap_or(0) == 1 {
                    WorkerModKind::Shared
                } else {
                    WorkerModKind::Dedicated
                };
                let mod_url = idx_str_lossy(scope, bctx, 4).unwrap_or_default();
                if let Some(owner) = idx_obj(scope, bctx, 3) {
                    handle_root_eval_error(scope, global, kind, owner, &mod_url, args.get(0));
                }
            }
            20 => {
                let Some(dctx) = as_arr(payload) else {
                    return;
                };
                let realm_id = idx_f64(scope, dctx, 0).unwrap_or(0.0) as u64;
                let resolver_id = idx_f64(scope, dctx, 1).unwrap_or(0.0) as u64;
                let url = idx_str_lossy(scope, dctx, 2).unwrap_or_default();
                let mod_type = idx_i32(scope, dctx, 3)
                    .map(mod_type_from_code)
                    .unwrap_or(RequestedModuleType::JavaScript);

                let entry_opt = {
                    let borrow = reg.borrow();
                    borrow.realms.get(&realm_id).and_then(|r| {
                        let &idx = r.by_key.get(&(url.clone(), mod_type))?;
                        Some((r.context.clone(), r.modules[idx].handle.clone()))
                    })
                };
                let Some((wctx_g, mod_g)) = entry_opt else {
                    let m = v8_str(scope, &format!("Failed to load module: {url}"));
                    let err = v8::Exception::type_error(scope, m);
                    settle_dyn_resolver(scope, &reg, realm_id, resolver_id, false, err);
                    return;
                };

                enum DynStep {
                    Done(v8::Global<v8::Value>),
                    Err(v8::Global<v8::Value>),
                    Pending(v8::Global<v8::Object>),
                }

                let step = {
                    v8::scope!(let hs, scope);
                    let wctx = Local::new(hs, wctx_g);
                    let wscope = &mut v8::ContextScope::new(hs, wctx);
                    let m = Local::new(wscope, mod_g);
                    v8::tc_scope!(let tc, wscope);
                    match m.get_status() {
                        v8::ModuleStatus::Evaluated => {
                            DynStep::Done(v8::Global::new(tc, m.get_module_namespace()))
                        }
                        v8::ModuleStatus::Errored => {
                            DynStep::Err(v8::Global::new(tc, m.get_exception()))
                        }
                        _ => {
                            let inst_ok = if m.get_status() == v8::ModuleStatus::Uninstantiated {
                                m.instantiate_module(tc, worker_module_resolve_callback)
                                    .is_some()
                                    && !tc.has_caught()
                            } else {
                                true
                            };
                            if !inst_ok {
                                let ex = tc.exception().unwrap_or_else(|| {
                                    let ms = v8_str(tc, "Failed to instantiate module");
                                    v8::Exception::syntax_error(tc, ms)
                                });
                                tc.reset();
                                DynStep::Err(v8::Global::new(tc, ex))
                            } else {
                                let ev = m.evaluate(tc);
                                if tc.has_caught() || ev.is_none() {
                                    let ex = tc.exception().unwrap_or_else(|| {
                                        let ms = v8_str(tc, "Module evaluation failed");
                                        v8::Exception::error(tc, ms)
                                    });
                                    tc.reset();
                                    DynStep::Err(v8::Global::new(tc, ex))
                                } else if let Some(po) = ev.and_then(as_obj) {
                                    DynStep::Pending(v8::Global::new(tc, po))
                                } else {
                                    DynStep::Done(v8::Global::new(tc, m.get_module_namespace()))
                                }
                            }
                        }
                    }
                };

                match step {
                    DynStep::Done(ns_g) => {
                        let ns = Local::new(scope, ns_g);
                        settle_dyn_resolver(scope, &reg, realm_id, resolver_id, true, ns);
                    }
                    DynStep::Err(ex_g) => {
                        let ex = Local::new(scope, ex_g);
                        settle_dyn_resolver(scope, &reg, realm_id, resolver_id, false, ex);
                    }
                    DynStep::Pending(po_g) => {
                        let po = Local::new(scope, po_g);
                        let f_ok = mk_step_fn(scope, cb_worker_mod_step, "", 1, 22, dctx.into());
                        let f_er = mk_step_fn(scope, cb_worker_mod_step, "", 1, 23, dctx.into());
                        let _ = call_method(scope, po, "then", &[f_ok.into(), f_er.into()]);
                    }
                }
            }
            21 | 23 => {
                let Some(dctx) = as_arr(payload) else {
                    return;
                };
                let realm_id = idx_f64(scope, dctx, 0).unwrap_or(0.0) as u64;
                let resolver_id = idx_f64(scope, dctx, 1).unwrap_or(0.0) as u64;
                settle_dyn_resolver(scope, &reg, realm_id, resolver_id, false, args.get(0));
            }
            22 => {
                let Some(dctx) = as_arr(payload) else {
                    return;
                };
                let realm_id = idx_f64(scope, dctx, 0).unwrap_or(0.0) as u64;
                let resolver_id = idx_f64(scope, dctx, 1).unwrap_or(0.0) as u64;
                let url = idx_str_lossy(scope, dctx, 2).unwrap_or_default();
                let mod_type = idx_i32(scope, dctx, 3)
                    .map(mod_type_from_code)
                    .unwrap_or(RequestedModuleType::JavaScript);
                let ns_opt = {
                    let borrow = reg.borrow();
                    borrow.realms.get(&realm_id).and_then(|r| {
                        let &idx = r.by_key.get(&(url, mod_type))?;
                        Some((r.context.clone(), r.modules[idx].handle.clone()))
                    })
                };
                if let Some((wctx_g, mod_g)) = ns_opt {
                    let ns_g = {
                        v8::scope!(let hs, scope);
                        let wctx = Local::new(hs, wctx_g);
                        let wscope = &mut v8::ContextScope::new(hs, wctx);
                        let m = Local::new(wscope, mod_g);
                        v8::Global::new(wscope, m.get_module_namespace())
                    };
                    let ns = Local::new(scope, ns_g);
                    settle_dyn_resolver(scope, &reg, realm_id, resolver_id, true, ns);
                }
            }
            _ => {}
        }
    }
);
