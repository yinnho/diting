//! ServiceWorker child-context bootstrap, disposal, and event dispatch split
//! out of [`super::service_worker`].

use v8::Local;

use super::service_worker::{
    cb_sw_clients_fn, cb_sw_wself_fn, mk_ctx_fn, RE_REG_OBJ, RE_SCOPE, RE_SCRIPT_URL, RE_WSELF,
};
use crate::webidl::core::v8_util::{
    as_obj, idx_str_lossy, priv_get, priv_set, prop_fn, prop_obj, set_prop_str, tc_reset_safe,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, set_prop, v8_str};

pub(super) fn boot_service_worker<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    entry: Local<'s, v8::Array>,
    code: &str,
    resp_hdrs: Option<&super::service_worker_fetch::SwRespHeaders>,
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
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
        false,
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
                        Local::new(scope, &evicted).clear_all_slots();
                    }
                }
            }
            map.insert(scope_str.clone(), wctx_g.clone());
            prev
        };
        if let Some(old_ctx) = prev {
            Local::new(scope, &old_ctx).clear_all_slots();
        }
    }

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

pub(super) fn dispose_sw_context(scope: &mut v8::PinScope<'_, '_>, scope_str: &str) {
    let Some(realm) = crate::realm_state::realm_from_scope(scope) else {
        return;
    };
    let removed = realm.sw_contexts.borrow_mut().remove(scope_str);
    if let Some(ctx_g) = removed {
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
