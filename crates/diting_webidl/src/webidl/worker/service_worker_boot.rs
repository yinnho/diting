//! ServiceWorker child-context bootstrap, disposal, and event dispatch split
//! out of [`super::service_worker`].

use v8::Local;

use diting_runtime::modules::{ChildEvalOutcome, ChildModuleGraph, RequestedModuleType};

use super::service_worker::{
    cb_sw_clients_fn, cb_sw_wself_fn, clear_inflight_register, mk_ctx_fn, RE_REG_OBJ, RE_SCOPE,
    RE_SCRIPT_URL, RE_WSELF,
};
use super::service_worker_fetch::finalize_sw_registration;

#[derive(Default, Clone)]
pub(crate) struct SwRespHeaders {
    pub(crate) csp: String,
    pub(crate) csp_ro: String,
    pub(crate) reporting_endpoints: String,
    pub(crate) report_to: String,
    pub(crate) referrer_policy: String,
}

impl SwRespHeaders {
    pub(super) fn is_empty(&self) -> bool {
        self.csp.is_empty()
            && self.csp_ro.is_empty()
            && self.reporting_endpoints.is_empty()
            && self.report_to.is_empty()
            && self.referrer_policy.is_empty()
    }
}

pub(crate) fn decode_sw_resp_headers(
    scope: &mut v8::PinScope<'_, '_>,
    tup: Local<'_, v8::Array>,
) -> Option<SwRespHeaders> {
    let arr = idx_arr(scope, tup, 3)?;
    let hdrs = SwRespHeaders {
        csp: idx_str_lossy(scope, arr, 0).unwrap_or_default(),
        csp_ro: idx_str_lossy(scope, arr, 1).unwrap_or_default(),
        reporting_endpoints: idx_str_lossy(scope, arr, 2).unwrap_or_default(),
        report_to: idx_str_lossy(scope, arr, 3).unwrap_or_default(),
        referrer_policy: idx_str_lossy(scope, arr, 4).unwrap_or_default(),
    };
    (!hdrs.is_empty()).then_some(hdrs)
}

pub(super) fn encode_sw_resp_headers_json<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hdrs: Option<&SwRespHeaders>,
) -> Local<'s, v8::String> {
    let Some(h) = hdrs.filter(|h| !h.is_empty()) else {
        return v8_str(scope, "");
    };
    let arr = v8::Array::new(scope, 5);
    for (i, s) in [
        h.csp.as_str(),
        h.csp_ro.as_str(),
        h.reporting_endpoints.as_str(),
        h.report_to.as_str(),
        h.referrer_policy.as_str(),
    ]
    .into_iter()
    .enumerate()
    {
        let sv = v8_str(scope, s);
        arr.set_index(scope, i as u32, sv.into());
    }
    v8::json::stringify(scope, arr.into()).unwrap_or_else(|| v8_str(scope, ""))
}

fn read_resp_hdr(
    scope: &mut v8::PinScope<'_, '_>,
    headers: Local<'_, v8::Object>,
    name: &str,
) -> String {
    let Some(get_fn) = prop_fn(scope, headers, "get") else {
        return String::new();
    };
    let k = v8_str(scope, name);
    get_fn
        .call(scope, headers.into(), &[k.into()])
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

pub(super) fn extract_sw_resp_headers(
    scope: &mut v8::PinScope<'_, '_>,
    resp: Local<'_, v8::Object>,
) -> SwRespHeaders {
    let Some(hdrs) = prop_obj(scope, resp, "headers") else {
        return SwRespHeaders::default();
    };
    SwRespHeaders {
        csp: read_resp_hdr(scope, hdrs, "content-security-policy"),
        csp_ro: read_resp_hdr(scope, hdrs, "content-security-policy-report-only"),
        reporting_endpoints: read_resp_hdr(scope, hdrs, "reporting-endpoints"),
        report_to: read_resp_hdr(scope, hdrs, "report-to"),
        referrer_policy: read_resp_hdr(scope, hdrs, "referrer-policy"),
    }
}
use super::worker_module_v8::{
    compile_and_register_module, dispose_for_context, load_children_promise,
    register_external_module_realm, registry_from_scope, worker_module_resolve_callback,
};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_f64, idx_obj, idx_str_lossy, priv_get, priv_set, prop_fn,
    prop_obj, set_prop_str, tc_reset_safe, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_sw_mod_ready, cb_sw_mod_fail, cb_sw_mod_tla_ok, cb_sw_mod_tla_fail,
);

/// HTML §8.1.6.5 / Service Workers: `import()` is disallowed in ServiceWorker
/// realms and MUST reject immediately with a `TypeError` (without draining
/// microtasks).
pub(crate) fn try_sw_dynamic_import<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<Local<'s, v8::Promise>> {
    let cur_ctx = scope.get_current_context();
    let is_sw = crate::realm_state::realm_from_scope(scope).is_some_and(|realm| {
        realm
            .sw_contexts
            .borrow()
            .values()
            .any(|ctx_g| Local::new(scope, ctx_g) == cur_ctx)
    });
    if !is_sw {
        return None;
    }
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope);
    let msg = v8_str(
        scope,
        "import() is disallowed on ServiceWorkerGlobalScope by the HTML specification.",
    );
    let err = v8::Exception::type_error(scope, msg);
    let _ = resolver.reject(scope, err);
    Some(promise)
}

fn setup_sw_context_and_wself<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    entry: Local<'s, v8::Array>,
    resp_hdrs: Option<&SwRespHeaders>,
    is_module: bool,
) -> Result<(v8::Global<v8::Context>, v8::Global<v8::Object>, String), Local<'s, v8::Value>> {
    let su_v = entry
        .get_index(scope, RE_SCRIPT_URL)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let shim = v8::Object::new(scope);
    set_prop(scope, shim, "_url", su_v);
    if let Some(h) = resp_hdrs {
        for (k, v) in [
            ("_respCsp", &h.csp),
            ("_respCspReportOnly", &h.csp_ro),
            ("_respReportingEndpoints", &h.reporting_endpoints),
            ("_respReportTo", &h.report_to),
            ("_respReferrerPolicy", &h.referrer_policy),
        ] {
            if !v.is_empty() {
                set_prop_str(scope, shim, k, v);
            }
        }
        if !h.referrer_policy.is_empty() {
            set_prop_str(
                scope,
                entry.into(),
                "_respReferrerPolicy",
                &h.referrer_policy,
            );
        }
    }
    let imp_fn =
        call_global(scope, global, "_workerImportScripts", &[shim.into()]).unwrap_or_else(|| {
            mk_ctx_fn(scope, cb_sw_wself_fn, "importScripts", 0, 4, entry.into()).into()
        });
    let kind_s = v8_str(scope, "service");
    let wself_template = call_global(
        scope,
        global,
        "_workerSurfaceCommon",
        &[imp_fn, kind_s.into(), su_v],
    )
    .and_then(as_obj)
    .unwrap_or_else(|| v8::Object::new(scope));

    let f_skip = mk_ctx_fn(scope, cb_sw_wself_fn, "skipWaiting", 0, 2, entry.into());
    let f_fetch = mk_ctx_fn(scope, cb_sw_wself_fn, "fetch", 2, 3, entry.into());

    let clients = v8::Object::new(scope);
    let f_claim = mk_ctx_fn(scope, cb_sw_clients_fn, "claim", 0, 0, entry.into());
    let f_match = mk_ctx_fn(scope, cb_sw_clients_fn, "matchAll", 0, 1, entry.into());
    let f_get = mk_ctx_fn(scope, cb_sw_clients_fn, "get", 1, 2, entry.into());
    set_prop(scope, clients, "claim", f_claim.into());
    set_prop(scope, clients, "matchAll", f_match.into());
    set_prop(scope, clients, "get", f_get.into());

    let reg_obj = entry
        .get_index(scope, RE_REG_OBJ)
        .unwrap_or_else(|| v8::null(scope).into());
    let nv = v8::null(scope);
    set_prop(scope, wself_template, "skipWaiting", f_skip.into());
    set_prop(scope, wself_template, "fetch", f_fetch.into());
    set_prop(scope, wself_template, "clients", clients.into());
    set_prop(scope, wself_template, "registration", reg_obj);
    set_prop(scope, wself_template, "oninstall", nv.into());
    set_prop(scope, wself_template, "onactivate", nv.into());
    set_prop(scope, wself_template, "onfetch", nv.into());
    set_prop(scope, wself_template, "onmessage", nv.into());
    set_prop(scope, wself_template, "onerror", nv.into());

    // Wire single-stack worker networking (URL resolution against scriptURL,
    // document-CSP bypass, and worker connect-src enforcement), real EventTarget
    // dispatch, response-header CSP/Trusted Types hooks, and worker timers.
    super::worker_net::attach_worker_network_wrappers(
        scope,
        global,
        wself_template,
        "",
        Some(shim),
    );
    let et = prop_fn(scope, global, "EventTarget")
        .and_then(|c| c.new_instance(scope, &[]))
        .unwrap_or_else(|| v8::Object::new(scope));
    let f_add = mk_ctx_fn(scope, cb_sw_wself_fn, "addEventListener", 2, 0, et.into());
    let f_rem = mk_ctx_fn(
        scope,
        cb_sw_wself_fn,
        "removeEventListener",
        2,
        1,
        et.into(),
    );
    set_prop(scope, wself_template, "addEventListener", f_add.into());
    set_prop(scope, wself_template, "removeEventListener", f_rem.into());
    if let Some(dis_fn) = prop_obj(scope, et, "dispatchEvent") {
        if let Some(bound) = call_method(scope, dis_fn, "bind", &[et.into()]) {
            set_prop(scope, wself_template, "dispatchEvent", bound);
        }
    }
    super::worker_csp::install_worker_csp_checker(scope, global, wself_template, shim, Some(et));
    super::worker_classic::attach_worker_timers(scope, global, wself_template, shim, et, None, -1);

    // Boot ServiceWorker inside a real `BARE_CONTEXT_SNAPSHOT_INDEX` child
    // `v8::Context` (genuine per-realm ES intrinsics, native global lexical
    // environment, no `with (self)` scope hack or main-window global masking).
    let main_ctx = scope.get_current_context();
    let Some((wctx_g, wg_g)) = super::worker_module_v8::populate_bare_worker_context(
        scope,
        main_ctx,
        wself_template,
        is_module,
    ) else {
        return Err(v8::undefined(scope).into());
    };
    let wself = Local::new(scope, &wg_g);
    set_prop(scope, shim, "_workerSelf", wself.into());
    set_prop(scope, shim, "_workerRaw", wself.into());
    priv_set(scope, wself, b"diting#sw_et", et.into());

    let scope_str = idx_str_lossy(scope, entry, RE_SCOPE).unwrap_or_default();
    if let Some(realm) = crate::realm_state::ensure_realm_from_scope(scope) {
        const MAX_SW_CONTEXTS: usize = 64;
        let prev = {
            let mut map = realm.sw_contexts.borrow_mut();
            let prev = map.remove(&scope_str);
            if map.len() >= MAX_SW_CONTEXTS {
                // Evict one inactive context if the realm hit the cap.
                if let Some(evict_key) = map.keys().next().cloned() {
                    if let Some(evicted) = map.remove(&evict_key) {
                        dispose_for_context(scope, &evicted);
                        Local::new(scope, &evicted).clear_all_slots();
                    }
                }
            }
            map.insert(scope_str.clone(), wctx_g.clone());
            prev
        };
        if let Some(old_ctx) = prev {
            dispose_for_context(scope, &old_ctx);
            Local::new(scope, &old_ctx).clear_all_slots();
        }
    }
    entry.set_index(scope, RE_WSELF, wself.into());
    Ok((wctx_g, wg_g, scope_str))
}

pub(super) fn boot_service_worker<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    entry: Local<'s, v8::Array>,
    code: &str,
    resp_hdrs: Option<&SwRespHeaders>,
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    let (wctx_g, wg_g, scope_str) =
        setup_sw_context_and_wself(scope, global, entry, resp_hdrs, false)?;
    let wself = Local::new(scope, &wg_g);

    if !code.trim().is_empty() {
        let script_url_str = idx_str_lossy(scope, entry, RE_SCRIPT_URL).unwrap_or_default();
        let eval_res: Result<(), Option<v8::Global<v8::Value>>> = {
            v8::scope!(let hs, scope);
            let wctx_l = Local::new(hs, &wctx_g);
            let wscope = &mut v8::ContextScope::new(hs, wctx_l);
            let undef: Local<v8::Value> = v8::undefined(wscope).into();
            v8::tc_scope!(let tc, wscope);
            let src_s = v8_str(tc, code);
            let name_s = v8_str(tc, &script_url_str);
            let origin = v8::ScriptOrigin::new(
                tc,
                name_s.into(),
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
            let compiled = diting_runtime::vm::with_internal_codegen_allowed(tc, |s| {
                v8::Script::compile(s, src_s, Some(&origin))
            });
            match compiled {
                Some(script) => {
                    let r = script.run(tc);
                    if tc.has_caught() || r.is_none() {
                        if tc.has_terminated() || tc.is_execution_terminating() {
                            Err(None)
                        } else {
                            let ex = tc.exception().unwrap_or(undef);
                            tc.reset();
                            Err(Some(v8::Global::new(tc, ex)))
                        }
                    } else {
                        Ok(())
                    }
                }
                None => {
                    if tc.has_terminated() || tc.is_execution_terminating() {
                        Err(None)
                    } else {
                        let ex = tc.exception().unwrap_or(undef);
                        tc.reset();
                        Err(Some(v8::Global::new(tc, ex)))
                    }
                }
            }
        };
        if let Err(ex_opt) = eval_res {
            dispose_sw_context(scope, &scope_str);
            return Err(match ex_opt {
                Some(ex_g) => Local::new(scope, ex_g),
                None => v8::undefined(scope).into(),
            });
        }
    }

    entry.set_index(scope, RE_WSELF, wself.into());
    Ok(wself)
}

fn fail_sw_mod_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    scope_str: &str,
    script_url: &str,
) {
    dispose_sw_context(scope, scope_str);
    clear_inflight_register(scope, global, scope_str);
    throw_type_error(
        scope,
        &format!(
            "Failed to register a ServiceWorker for scope ('{scope_str}') with script ('{script_url}'): ServiceWorker script evaluation failed."
        ),
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn boot_service_worker_module<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    entry: Local<'s, v8::Array>,
    scope_str: &str,
    script_url: &str,
    code: &str,
    old_sw: Option<Local<'s, v8::Value>>,
    resp_hdrs: Option<&SwRespHeaders>,
) -> Option<Local<'s, v8::Value>> {
    let Ok((wctx_g, wg_g, _)) = setup_sw_context_and_wself(scope, global, entry, resp_hdrs, true)
    else {
        fail_sw_mod_inner(scope, global, scope_str, script_url);
        return None;
    };
    let owner = idx_obj(scope, entry, RE_REG_OBJ).unwrap_or_else(|| v8::Object::new(scope));
    let rp = resp_hdrs.map(|h| h.referrer_policy.as_str()).unwrap_or("");
    let (reg, realm_id) = register_external_module_realm(
        scope,
        global,
        wctx_g,
        wg_g,
        owner,
        script_url,
        "same-origin",
        rp,
    );
    let Ok((_, root_reqs)) = compile_and_register_module(
        scope,
        &reg,
        realm_id,
        script_url,
        script_url,
        RequestedModuleType::JavaScript,
        code,
    ) else {
        fail_sw_mod_inner(scope, global, scope_str, script_url);
        return None;
    };
    let Some(deps_p) =
        load_children_promise(scope, global, &reg, realm_id, &root_reqs).and_then(as_obj)
    else {
        fail_sw_mod_inner(scope, global, scope_str, script_url);
        return None;
    };
    let mctx = v8::Array::new(scope, 6);
    let r_num = v8::Number::new(scope, realm_id as f64);
    let sc_v = v8_str(scope, scope_str);
    let su_v = v8_str(scope, script_url);
    let cd_v = v8_str(scope, code);
    let osw_v = old_sw.unwrap_or_else(|| v8::null(scope).into());
    mctx.set_index(scope, 0, r_num.into());
    mctx.set_index(scope, 1, entry.into());
    mctx.set_index(scope, 2, sc_v.into());
    mctx.set_index(scope, 3, su_v.into());
    mctx.set_index(scope, 4, cd_v.into());
    mctx.set_index(scope, 5, osw_v);
    let (Some(on_ok), Some(on_err)) = (
        make_native_fn(scope, cb_sw_mod_ready, "", 1, Some(mctx.into())),
        make_native_fn(scope, cb_sw_mod_fail, "", 1, Some(mctx.into())),
    ) else {
        fail_sw_mod_inner(scope, global, scope_str, script_url);
        return None;
    };
    call_method(scope, deps_p, "then", &[on_ok.into(), on_err.into()])
}

fn finish_sw_mod_ok<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    mctx: Local<'s, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    let entry = idx_arr(scope, mctx, 1)?;
    let scope_str = idx_str_lossy(scope, mctx, 2).unwrap_or_default();
    let script_url = idx_str_lossy(scope, mctx, 3).unwrap_or_default();
    let code = idx_str_lossy(scope, mctx, 4).unwrap_or_default();
    let old_sw = mctx
        .get_index(scope, 5)
        .filter(|v| !v.is_null_or_undefined());
    finalize_sw_registration(
        scope,
        global,
        &scope_str,
        &script_url,
        &code,
        entry,
        old_sw,
        None,
        false,
    )
}

fn fail_sw_mod<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    mctx: Local<'s, v8::Array>,
) {
    let scope_str = idx_str_lossy(scope, mctx, 2).unwrap_or_default();
    let script_url = idx_str_lossy(scope, mctx, 3).unwrap_or_default();
    fail_sw_mod_inner(scope, global, &scope_str, &script_url);
}

webidl_cb!(fn cb_sw_mod_ready(scope, global, args, mut rv) -> Option<()> {
    let mctx = as_arr(args.data())?;
    let realm_id = idx_f64(scope, mctx, 0).unwrap_or(0.0) as u64;
    let script_url = idx_str_lossy(scope, mctx, 3).unwrap_or_default();
    let Some(reg) = registry_from_scope(scope) else {
        fail_sw_mod(scope, global, mctx);
        return None;
    };
    let entry_opt = {
        let borrow = reg.borrow();
        borrow.realms.get(&realm_id).and_then(|r| {
            let h = r
                .graph
                .get_handle(&script_url, RequestedModuleType::JavaScript)?;
            Some((r.context.clone(), h))
        })
    };
    let Some((wctx_g, mod_g)) = entry_opt else {
        fail_sw_mod(scope, global, mctx);
        return None;
    };
    enum SwEvalStep {
        Ok,
        Pending(v8::Global<v8::Object>),
        Err,
    }
    let step = {
        v8::scope!(let hs, scope);
        let wctx = Local::new(hs, wctx_g);
        let wscope = &mut v8::ContextScope::new(hs, wctx);
        let m = Local::new(wscope, mod_g);
        match ChildModuleGraph::instantiate_and_evaluate(
            wscope,
            m,
            worker_module_resolve_callback,
        ) {
            ChildEvalOutcome::Evaluated => SwEvalStep::Ok,
            ChildEvalOutcome::Pending(po_g) => SwEvalStep::Pending(po_g),
            ChildEvalOutcome::LinkError(_) | ChildEvalOutcome::EvalError { .. } => SwEvalStep::Err,
        }
    };
    match step {
        SwEvalStep::Ok => rv_opt(&mut rv, finish_sw_mod_ok(scope, global, mctx)),
        SwEvalStep::Pending(po_g) => {
            let po = Local::new(scope, po_g);
            if let (Some(on_ok), Some(on_err)) = (
                make_native_fn(scope, cb_sw_mod_tla_ok, "", 1, Some(mctx.into())),
                make_native_fn(scope, cb_sw_mod_tla_fail, "", 1, Some(mctx.into())),
            ) {
                rv_opt(&mut rv, call_method(scope, po, "then", &[on_ok.into(), on_err.into()]));
            } else {
                fail_sw_mod(scope, global, mctx);
            }
        }
        SwEvalStep::Err => fail_sw_mod(scope, global, mctx),
    }
});

webidl_cb!(fn cb_sw_mod_fail(scope, global, args) -> Option<()> {
    let mctx = as_arr(args.data())?;
    fail_sw_mod(scope, global, mctx);
});

webidl_cb!(fn cb_sw_mod_tla_ok(scope, global, args, mut rv) -> Option<()> {
    let mctx = as_arr(args.data())?;
    rv_opt(&mut rv, finish_sw_mod_ok(scope, global, mctx));
});

webidl_cb!(fn cb_sw_mod_tla_fail(scope, global, args) -> Option<()> {
    let mctx = as_arr(args.data())?;
    fail_sw_mod(scope, global, mctx);
});

pub(super) fn dispose_sw_context(scope: &mut v8::PinScope<'_, '_>, scope_str: &str) {
    let Some(realm) = crate::realm_state::realm_from_scope(scope) else {
        return;
    };
    let removed = realm.sw_contexts.borrow_mut().remove(scope_str);
    if let Some(ctx_g) = removed {
        dispose_for_context(scope, &ctx_g);
        let local_ctx = Local::new(scope, &ctx_g);
        if local_ctx != scope.get_current_context() {
            local_ctx.clear_all_slots();
        }
    }
}

pub(crate) fn dispatch_wself_event(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    wself: Local<'_, v8::Object>,
    ty: &str,
    ev: Local<'_, v8::Object>,
) {
    let target_ctx = wself.get_creation_context(scope);
    if let Some(wctx) = target_ctx {
        v8::scope!(let hs, scope);
        let cscope = &mut v8::ContextScope::new(hs, wctx);
        let wself_l = Local::new(cscope, wself);
        let ev_l = Local::new(cscope, ev);
        dispatch_wself_event_in_scope(cscope, wself_l, ty, ev_l);
    } else {
        dispatch_wself_event_in_scope(scope, wself, ty, ev);
    }
}

fn dispatch_wself_event_in_scope(
    scope: &mut v8::PinScope<'_, '_>,
    wself: Local<'_, v8::Object>,
    ty: &str,
    ev: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(on_fn) = prop_fn(tc, wself, &format!("on{ty}")) {
        let _ = on_fn.call(tc, wself.into(), &[ev.into()]);
        if tc.has_caught() {
            if tc.has_terminated() || tc.is_execution_terminating() {
                return;
            }
            tc.reset();
        }
    }
    if let Some(et) = priv_get(tc, wself, b"diting#sw_et").and_then(as_obj) {
        let _ = call_method(tc, et, "dispatchEvent", &[ev.into()]);
        tc_reset_safe!(tc);
    }
}
