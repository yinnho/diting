//! Service Worker lifecycle tasks (`install` / `activate`) and `FetchEvent`
//! interception (`respondWith`, network fallthrough, and `op_sw_state_flags`
//! bypass) paired with [`super::service_worker`].

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, as_set, idx_arr, idx_bool, idx_i32, idx_map, idx_obj, idx_set, idx_str,
    idx_str_lossy, priv_key, prop_bool, prop_fn, prop_i32, prop_obj, set_prop_bool, set_prop_str,
    webidl_cb,
};
use v8::Local;

use super::service_worker::{
    clear_inflight_register, create_reg_and_sw_objects, def_own_val, dispatch_wself_event,
    ensure_sw_state, make_extendable_event, peek_sw_state, set_sw_state_prop,
    settle_ready_waiters_if_possible, sync_sw_from_host, RE_REG_OBJ, RE_SW_OBJ, RE_UNREGISTERED,
    RE_WSELF, ST_CONTROLLER, ST_INFLIGHT, ST_INTERNAL_DEPTH, ST_REGS,
};
pub(crate) use super::service_worker_clients::{
    attach_iframe_sw_controller, find_active_sw_entry_for_url, is_sw_entry_active, sw_clients_get,
    sw_clients_match_all, sw_entry_for_element_or_incumbent,
};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::dom::domcore_node::ops_obj;
use crate::webidl::dom::event_hooks::is_instance_of_ctor;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::perf::navigator_subs::{new_dom_exception, promise_reject, promise_resolve};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_sw_body_ok, cb_sw_body_err, cb_sw_install_task, cb_sw_installed_ok, cb_sw_installed_err,
    cb_sw_activated_ok, cb_sw_respond_with, cb_sw_fetch_ok, cb_sw_fetch_err, cb_sw_mgr_method,
    cb_sw_abort_bridge, cb_sw_resp_to_op, cb_sw_resp_bytes_to_op,
);

const MAX_SW_SCRIPT_BYTES: usize = 4 * 1024 * 1024;
const MAX_SW_REGISTRATIONS: usize = 64;

#[derive(Default, Clone)]
pub(crate) struct SwRespHeaders {
    pub(crate) csp: String,
    pub(crate) csp_ro: String,
    pub(crate) reporting_endpoints: String,
    pub(crate) report_to: String,
    pub(crate) referrer_policy: String,
}

impl SwRespHeaders {
    fn is_empty(&self) -> bool {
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

fn encode_sw_resp_headers_json<'s>(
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

fn extract_sw_resp_headers(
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

fn finish_sw_register<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    scope_str: &str,
    script_url: &str,
    code: &str,
    resp_hdrs: Option<&SwRespHeaders>,
) -> Option<Local<'s, v8::Value>> {
    let st = ensure_sw_state(scope, global);
    if let Some(inf) = idx_set(scope, st, ST_INFLIGHT) {
        let sv = v8_str(scope, scope_str);
        let _ = inf.delete(scope, sv.into());
    }
    let existing_entry = idx_map(scope, st, ST_REGS)
        .and_then(|regs| {
            let sv = v8_str(scope, scope_str);
            regs.get(scope, sv.into())
        })
        .and_then(as_arr)
        .filter(|e| !idx_bool(scope, *e, RE_UNREGISTERED));
    if code.len() > MAX_SW_SCRIPT_BYTES {
        settle_ready_waiters_if_possible(scope, global, st);
        throw_type_error(
            scope,
            "Failed to register a ServiceWorker: script exceeds maximum size limit.",
        );
        return None;
    }
    if existing_entry.is_none() {
        let reg_count = idx_map(scope, st, ST_REGS).map(|m| m.size()).unwrap_or(0);
        if reg_count >= MAX_SW_REGISTRATIONS {
            settle_ready_waiters_if_possible(scope, global, st);
            throw_type_error(
                scope,
                "Failed to register a ServiceWorker: registration quota exceeded.",
            );
            return None;
        }
    }
    let reuse_reg = existing_entry.and_then(|e| idx_obj(scope, e, RE_REG_OBJ));
    let old_sw = existing_entry.and_then(|e| e.get_index(scope, RE_SW_OBJ));
    let entry = match create_reg_and_sw_objects(
        scope, global, scope_str, script_url, code, false, reuse_reg, resp_hdrs,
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
    if let Some(regs) = idx_map(scope, st, ST_REGS) {
        let sv = v8_str(scope, scope_str);
        let _ = regs.set(scope, sv.into(), entry.into());
    }
    if !code.is_empty() {
        if let Some(ops) = ops_obj(scope, global) {
            let sc_v = v8_str(scope, scope_str);
            let su_v = v8_str(scope, script_url);
            let cd_v = v8_str(scope, code);
            let hdrs_v = encode_sw_resp_headers_json(scope, resp_hdrs);
            let _ = call_method(
                scope,
                ops,
                "op_sw_store_reg",
                &[sc_v.into(), su_v.into(), cd_v.into(), hdrs_v.into()],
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

webidl_cb!(fn cb_sw_install_task(scope, global, args) -> Option<()> {
    let entry = as_arr(args.data())?;
    if idx_bool(scope, entry, RE_UNREGISTERED) {
        if let Some(sw_obj) = idx_obj(scope, entry, RE_SW_OBJ) {
            set_sw_state_prop(scope, global, sw_obj, "redundant");
        }
        return None;
    }
    // W3C Service Workers §4.3.2 Update: fire `updatefound` asynchronously on
    // the registration after `register()` resolves and before `install` settles.
    if let Some(reg_obj) = idx_obj(scope, entry, RE_REG_OBJ) {
        if let Some(ev_ctor) = prop_fn(scope, global, "Event") {
            let ty = v8_str(scope, "updatefound");
            if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into()]) {
                v8::tc_scope!(let tc, scope);
                if let Some(on_uf) = prop_fn(tc, reg_obj, "onupdatefound") {
                    let _ = on_uf.call(tc, reg_obj.into(), &[ev.into()]);
                }
                let _ = call_method(tc, reg_obj, "dispatchEvent", &[ev.into()]);
            }
        }
    }
    let wself = idx_obj(scope, entry, RE_WSELF)?;
    let (ev, wait_arr) = make_extendable_event(scope, global, "install");
    dispatch_wself_event(scope, global, wself, "install", ev);

    let pctor = prop_obj(scope, global, "Promise")?;
    let all_p = call_method(scope, pctor, "all", &[wait_arr.into()]).and_then(as_obj)?;
    if let (Some(on_ok), Some(on_err)) = (
        make_native_fn(scope, cb_sw_installed_ok, "", 1, Some(entry.into())),
        make_native_fn(scope, cb_sw_installed_err, "", 1, Some(entry.into())),
    ) {
        let _ = call_method(scope, all_p, "then", &[on_ok.into(), on_err.into()]);
    }
});

webidl_cb!(fn cb_sw_installed_err(scope, global, args) -> Option<()> {
    let entry = as_arr(args.data())?;
    let nv = v8::null(scope);
    if let Some(reg_obj) = idx_obj(scope, entry, RE_REG_OBJ) {
        def_own_val(scope, reg_obj, "installing", nv.into(), true);
    }
    if let Some(sw_obj) = idx_obj(scope, entry, RE_SW_OBJ) {
        set_sw_state_prop(scope, global, sw_obj, "redundant");
    }
});

webidl_cb!(fn cb_sw_installed_ok(scope, global, args) -> Option<()> {
    let entry = as_arr(args.data())?;
    if idx_bool(scope, entry, RE_UNREGISTERED) {
        return None;
    }
    let (Some(reg_obj), Some(sw_obj), Some(wself)) = (
        idx_obj(scope, entry, RE_REG_OBJ),
        idx_obj(scope, entry, RE_SW_OBJ),
        idx_obj(scope, entry, RE_WSELF),
    ) else {
        return None;
    };
    let nv = v8::null(scope);
    def_own_val(scope, reg_obj, "installing", nv.into(), true);
    set_sw_state_prop(scope, global, sw_obj, "installed");

    if let Some(old_sw) = idx_obj(scope, entry, 9) {
        set_sw_state_prop(scope, global, old_sw, "redundant");
        entry.set_index(scope, 9, nv.into());
    }
    def_own_val(scope, reg_obj, "active", sw_obj.into(), true);
    set_sw_state_prop(scope, global, sw_obj, "activating");

    let (ev, wait_arr) = make_extendable_event(scope, global, "activate");
    dispatch_wself_event(scope, global, wself, "activate", ev);

    let pctor = prop_obj(scope, global, "Promise")?;
    let all_p = call_method(scope, pctor, "all", &[wait_arr.into()]).and_then(as_obj)?;
    if let Some(on_done) = make_native_fn(scope, cb_sw_activated_ok, "", 1, Some(entry.into())) {
        let _ = call_method(scope, all_p, "then", &[on_done.into(), on_done.into()]);
    }
});

webidl_cb!(fn cb_sw_activated_ok(scope, global, args) -> Option<()> {
    let entry = as_arr(args.data())?;
    if idx_bool(scope, entry, RE_UNREGISTERED) {
        return None;
    }
    if let Some(sw_obj) = idx_obj(scope, entry, RE_SW_OBJ) {
        set_sw_state_prop(scope, global, sw_obj, "activated");
    }
    if let Some(st) = peek_sw_state(scope, global) {
        settle_ready_waiters_if_possible(scope, global, st);
    }
});

webidl_cb!(fn cb_sw_body_ok(scope, global, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let scope_str = idx_str_lossy(scope, ctx, 0).unwrap_or_default();
    let su_href = idx_str_lossy(scope, ctx, 1).unwrap_or_default();
    let hdrs = SwRespHeaders {
        csp: idx_str_lossy(scope, ctx, 2).unwrap_or_default(),
        csp_ro: idx_str_lossy(scope, ctx, 3).unwrap_or_default(),
        reporting_endpoints: idx_str_lossy(scope, ctx, 4).unwrap_or_default(),
        report_to: idx_str_lossy(scope, ctx, 5).unwrap_or_default(),
        referrer_policy: idx_str_lossy(scope, ctx, 6).unwrap_or_default(),
    };
    let code = args.get(0).to_rust_string_lossy(scope);
    rv_opt(
        &mut rv,
        finish_sw_register(scope, global, &scope_str, &su_href, &code, Some(&hdrs)),
    );
});

webidl_cb!(fn cb_sw_body_err(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let scope_str = idx_str_lossy(scope, ctx, 0).unwrap_or_default();
    let su_href = idx_str_lossy(scope, ctx, 1).unwrap_or_default();
    clear_inflight_register(scope, global, &scope_str);
    throw_type_error(
        scope,
        &format!(
            "Failed to register a ServiceWorker for scope ('{scope_str}') with script ('{su_href}'): Registration failed - the worker script fetch failed."
        ),
    );
});

pub(crate) fn complete_sw_register_from_response<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    _ctx: Local<'s, v8::Array>,
    scope_str: &str,
    su_href: &str,
    resp: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let hdrs = extract_sw_resp_headers(scope, resp);
    let body_ctx = v8::Array::new(scope, 7);
    let v0 = v8_str(scope, scope_str);
    let v1 = v8_str(scope, su_href);
    let v2 = v8_str(scope, &hdrs.csp);
    let v3 = v8_str(scope, &hdrs.csp_ro);
    let v4 = v8_str(scope, &hdrs.reporting_endpoints);
    let v5 = v8_str(scope, &hdrs.report_to);
    let v6 = v8_str(scope, &hdrs.referrer_policy);
    body_ctx.set_index(scope, 0, v0.into());
    body_ctx.set_index(scope, 1, v1.into());
    body_ctx.set_index(scope, 2, v2.into());
    body_ctx.set_index(scope, 3, v3.into());
    body_ctx.set_index(scope, 4, v4.into());
    body_ctx.set_index(scope, 5, v5.into());
    body_ctx.set_index(scope, 6, v6.into());
    if let Some(text_fn) = prop_fn(scope, resp, "text") {
        if let Some(tp) = text_fn.call(scope, resp.into(), &[]).and_then(as_obj) {
            if let (Some(on_ok), Some(on_err)) = (
                make_native_fn(scope, cb_sw_body_ok, "", 1, Some(body_ctx.into())),
                make_native_fn(scope, cb_sw_body_err, "", 1, Some(body_ctx.into())),
            ) {
                return call_method(scope, tp, "then", &[on_ok.into(), on_err.into()]);
            }
        }
    }
    finish_sw_register(scope, global, scope_str, su_href, "", Some(&hdrs))
}

webidl_cb!(fn cb_sw_respond_with(scope, global, args) -> Option<()> {
    let rbox = as_arr(args.data())?;
    if idx_bool(scope, rbox, 0) {
        let err = new_dom_exception(
            scope,
            global,
            "Failed to execute 'respondWith' on 'FetchEvent': The event has already been responded to.",
            Some("InvalidStateError"),
        );
        scope.throw_exception(err);
        return None;
    }
    let tv = v8::Boolean::new(scope, true);
    rbox.set_index(scope, 0, tv.into());
    rbox.set_index(scope, 1, args.get(0));
});

webidl_cb!(fn cb_sw_fetch_ok(scope, global, args, mut rv) {
    let val = args.get(0);
    let is_resp = prop_obj(scope, global, "Response")
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, val, c));
    if !is_resp {
        throw_type_error(scope, "Failed to fetch");
        return;
    }
    if let (Ok(fctx), Ok(ro)) = (
        Local::<v8::Array>::try_from(args.data()),
        Local::<v8::Object>::try_from(val),
    ) {
        let mark_redirected = idx_bool(scope, fctx, 4);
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
        let status_num = prop_i32(scope, ro, "status").unwrap_or(200);
        let redir_mode = idx_str(scope, fctx, 3).unwrap_or_else(|| "follow".to_string());
        if matches!(status_num, 301 | 302 | 303 | 307 | 308) && redir_mode == "follow" {
            let loc = prop_obj(scope, ro, "headers")
                .and_then(|h| {
                    let lk = v8_str(scope, "location");
                    call_method(scope, h, "get", &[lk.into()])
                })
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty());
            if let Some(loc_s) = loc {
                const MAX_SW_REDIRECTS: i32 = 20;
                let redir_pk = priv_key(scope, "diting:sw_redir_count");
                let cur_hops = idx_obj(scope, fctx, 6)
                    .filter(|o| o.has_private(scope, redir_pk) == Some(true))
                    .and_then(|o| o.get_private(scope, redir_pk))
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if cur_hops >= MAX_SW_REDIRECTS {
                    throw_type_error(scope, "Failed to fetch");
                    return;
                }
                let req_url = idx_str_lossy(scope, fctx, 1).unwrap_or_default();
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
                let orig_method = idx_str(scope, fctx, 5).unwrap_or_else(|| "GET".to_string());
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
                set_prop_str(scope, follow_init, "method", next_method);
                if let Some(orig_init) = idx_obj(scope, fctx, 6) {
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
                                if let Some(hctor) = prop_fn(scope, global, "Headers") {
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
                    crate::webidl::core::v8_util::copy_fetch_internal_privs(scope, orig_init, follow_init);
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
                    crate::webidl::core::v8_util::set_priv_val(
                        scope,
                        follow_init,
                        crate::webidl::core::v8_util::PRIV_FETCH_SW_HOP,
                        sh_v.into(),
                    );
                }
                if let Some(follow_p) =
                    call_global(scope, global, "fetch", &[nuv.into(), follow_init.into()])
                        .and_then(as_obj)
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
                    let nm_v = v8_str(scope, next_method);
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
        if let Some(caller_sig) = idx_obj(scope, fctx, 7) {
            crate::webidl::fetch::fetch_stream::rebind_response_abort_signal(
                scope, global, ro, caller_sig,
            );
        }
        if let (Some(t0), Some(uv), Some(iv)) = (
            fctx.get_index(scope, 0),
            fctx.get_index(scope, 1),
            fctx.get_index(scope, 2),
        ) {
            if iv.to_rust_string_lossy(scope) != "__skip__" {
                let st_o = v8::Object::new(scope);
                let status = get_prop(scope, ro, "status")
                    .unwrap_or_else(|| v8::Integer::new(scope, 200).into());
                set_prop(scope, st_o, "status", status);
                set_prop(scope, st_o, "workerStart", t0);
                let hdr_out = v8::Object::new(scope);
                if let Some(hdrs) = prop_obj(scope, ro, "headers") {
                    if let Some(wire_pairs) =
                        crate::webidl::fetch::headers_api::headers_wire_entries(scope, global, hdrs)
                    {
                        for (k, v) in wire_pairs {
                            set_prop_str(scope, hdr_out, &k.to_ascii_lowercase(), &v);
                        }
                    }
                }
                set_prop(scope, st_o, "headers", hdr_out.into());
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
    }
    rv.set(val);
});

webidl_cb!(fn cb_sw_fetch_err(scope) {
    throw_type_error(scope, "Failed to fetch");
});

webidl_cb!(fn cb_sw_abort_bridge(scope, global, args) -> Option<()> {
    let pair = as_arr(args.data())?;
    let sw_ac = idx_obj(scope, pair, 0)?;
    let caller_sig = idx_obj(scope, pair, 1)?;
    let raw_reason =
        get_prop(scope, caller_sig, "reason").unwrap_or_else(|| v8::undefined(scope).into());
    let cloned_reason = {
        v8::tc_scope!(let tc, scope);
        let cloned = call_global(tc, global, "structuredClone", &[raw_reason]);
        if tc.has_caught() {
            tc.reset();
            if let Some(ro) = as_obj(raw_reason) {
                let name_s = get_prop(tc, ro, "name")
                    .filter(|v| !v.is_undefined())
                    .map(|v| v.to_rust_string_lossy(tc))
                    .unwrap_or_else(|| "Error".to_string());
                let msg_s = get_prop(tc, ro, "message")
                    .filter(|v| !v.is_undefined())
                    .map(|v| v.to_rust_string_lossy(tc))
                    .unwrap_or_default();
                let tc_global = tc.get_current_context().global(tc);
                let is_dom_ex = prop_obj(tc, tc_global, "DOMException")
                    .is_some_and(|c| c.is_function() && is_instance_of_ctor(tc, raw_reason, c))
                    || get_prop(tc, ro, "code").is_some_and(|v| v.is_number());
                if is_dom_ex {
                    new_dom_exception(tc, tc_global, &msg_s, Some(&name_s))
                } else {
                    let mv = v8_str(tc, &msg_s);
                    let err_o = prop_fn(tc, tc_global, "Error")
                        .and_then(|c| c.new_instance(tc, &[mv.into()]))
                        .unwrap_or_else(|| v8::Object::new(tc));
                    set_prop_str(tc, err_o, "name", &name_s);
                    set_prop_str(tc, err_o, "message", &msg_s);
                    err_o.into()
                }
            } else {
                raw_reason
            }
        } else {
            cloned.unwrap_or(raw_reason)
        }
    };
    let _ = call_method(scope, sw_ac, "abort", &[cloned_reason]);
});

webidl_cb!(fn cb_sw_resp_bytes_to_op(scope, _global, args, mut rv) -> Option<()> {
    let meta = as_arr(args.data())?;
    let out = idx_obj(scope, meta, 0)?;
    let bytes_v = args.get(0);
    let raw = crate::webidl::fetch::fetch_helpers::read_bytes_from_val(scope, bytes_v);
    let b64 = crate::webidl::fetch::fetch_helpers::encode_base64(&raw);
    let txt = String::from_utf8_lossy(&raw);
    set_prop_str(scope, out, "bodyBase64", &b64);
    set_prop_str(scope, out, "body", &txt);
    rv.set(out.into());
});

webidl_cb!(fn cb_sw_resp_to_op(scope, global, args, mut rv) -> Option<()> {
    let (fallback_url, ws_t0) = if let Some(pair) = as_arr(args.data()) {
        (
            idx_str_lossy(scope, pair, 0).unwrap_or_default(),
            pair.get_index(scope, 1)
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite() && *n > 0.0)
                .unwrap_or(0.0),
        )
    } else if args.data().is_string() {
        (args.data().to_rust_string_lossy(scope), 0.0)
    } else {
        (String::new(), 0.0)
    };
    let ro = as_obj(args.get(0))?;
    let out = v8::Object::new(scope);
    let status = prop_i32(scope, ro, "status").unwrap_or(200);
    let st_v = v8::Integer::new(scope, status);
    set_prop(scope, out, "status", st_v.into());
    if ws_t0 > 0.0 {
        let wsv = v8::Number::new(scope, ws_t0);
        set_prop(scope, out, "workerStart", wsv.into());
    }
    if let Some(st_txt) = get_prop(scope, ro, "statusText").filter(|v| v.is_string()) {
        set_prop(scope, out, "status_text", st_txt);
    }
    let resp_url = get_prop(scope, ro, "url")
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or(fallback_url);
    set_prop_str(scope, out, "url", &resp_url);
    set_prop_str(scope, out, "final_url", &resp_url);
    let hdr_out = v8::Object::new(scope);
    if let Some(hdrs) = prop_obj(scope, ro, "headers") {
        if let Some(wire_pairs) =
            crate::webidl::fetch::headers_api::headers_wire_entries(scope, global, hdrs)
        {
            for (k, v) in wire_pairs {
                set_prop_str(scope, hdr_out, &k.to_ascii_lowercase(), &v);
            }
        }
    }
    set_prop(scope, out, "headers", hdr_out.into());
    set_prop_str(scope, out, "body", "");
    set_prop_str(scope, out, "bodyBase64", "");
    if let Some(ab_p) = call_method(scope, ro, "arrayBuffer", &[]).and_then(as_obj) {
        let meta = v8::Array::new(scope, 1);
        meta.set_index(scope, 0, out.into());
        if let Some(cb) = make_native_fn(scope, cb_sw_resp_bytes_to_op, "", 1, Some(meta.into())) {
            if let Some(chained) = call_method(scope, ab_p, "then", &[cb.into()]) {
                rv.set(chained);
                return None;
            }
        }
    }
    rv.set(out.into());
});

#[allow(clippy::too_many_arguments)] // ServiceWorker op_fetch interception forwarding request URL, method, headers, and flags
pub(crate) fn try_dispatch_sw_for_op_fetch<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    sw_entry: Local<'_, v8::Array>,
    url: &str,
    method: &str,
    mode: &str,
    destination: &str,
    is_reload: bool,
    is_history: bool,
    client_id: &str,
) -> Option<Local<'s, v8::Value>> {
    let init = v8::Object::new(scope);
    set_prop_str(scope, init, "method", method);
    if mode != "navigate" && !mode.is_empty() {
        set_prop_str(scope, init, "mode", mode);
    }
    let ws_t0 = prop_obj(scope, global, "performance")
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.001);
    let uv = v8_str(scope, url);
    let sw_p = try_dispatch_sw_fetch_ex(
        scope,
        global,
        uv.into(),
        init,
        false,
        url,
        method,
        None,
        ws_t0,
        "__skip__",
        Some(sw_entry),
        destination,
        (mode == "navigate").then_some("navigate"),
        is_reload,
        is_history,
        Some(client_id),
    )?;
    let sw_po = as_obj(sw_p)?;
    let meta = v8::Array::new(scope, 2);
    meta.set_index(scope, 0, uv.into());
    meta.set_index(scope, 1, v8::Number::new(scope, ws_t0).into());
    let cb = make_native_fn(scope, cb_sw_resp_to_op, "", 1, Some(meta.into()))?;
    call_method(scope, sw_po, "then", &[cb.into()])
}

#[allow(clippy::too_many_arguments)] // ServiceWorker FetchEvent dispatcher forwarding request metadata and client context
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
    let dest = crate::webidl::core::v8_util::get_priv_val(
        scope,
        init,
        crate::webidl::core::v8_util::PRIV_FETCH_DESTINATION,
    )
    .filter(|v| v.is_string())
    .map(|v| v.to_rust_string_lossy(scope))
    .unwrap_or_default();
    try_dispatch_sw_fetch_ex(
        scope, global, input, init, is_req, url, method, signal, rt_t0, rt_init, None, &dest, None,
        false, false, None,
    )
}

#[allow(clippy::too_many_arguments)] // Extended ServiceWorker FetchEvent dispatcher with navigation/preload/redirect flags
fn try_dispatch_sw_fetch_ex<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    input: Local<'_, v8::Value>,
    init: Local<'_, v8::Object>,
    is_req: bool,
    url: &str,
    method: &str,
    signal: Option<Local<'_, v8::Value>>,
    rt_t0: f64,
    rt_init: &str,
    explicit_entry: Option<Local<'_, v8::Array>>,
    destination: &str,
    mode_override: Option<&str>,
    is_reload: bool,
    is_history: bool,
    explicit_client_id: Option<&str>,
) -> Option<Local<'s, v8::Value>> {
    let sw_only = prop_bool(scope, init, "__diting_sw_only");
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
        if idx_i32(scope, st, ST_INTERNAL_DEPTH).unwrap_or(0) > 0 {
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
        let g = scope.get_current_context().global(scope);
        sync_sw_from_host(scope, g);
    }
    let (ctrl, client_id) = if let Some(entry) = explicit_entry {
        if !is_sw_entry_active(scope, entry) {
            return sw_miss(scope);
        }
        (
            entry,
            explicit_client_id
                .unwrap_or("client-document-1")
                .to_string(),
        )
    } else if let Some(iw) =
        crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
            .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global))
    {
        let Some(entry) = get_prop(scope, iw, "_swControllerEntry")
            .and_then(as_arr)
            .filter(|e| is_sw_entry_active(scope, *e))
        else {
            return sw_miss(scope);
        };
        let cid = get_prop(scope, iw, "_swClientId")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "client-document-1".to_string());
        (entry, cid)
    } else {
        let Some(st) = peek_sw_state(scope, global) else {
            return sw_miss(scope);
        };
        let Some(ctrl) = idx_arr(scope, st, ST_CONTROLLER) else {
            return sw_miss(scope);
        };
        (ctrl, "client-document-1".to_string())
    };
    let Some(wself) = idx_obj(scope, ctrl, RE_WSELF) else {
        return sw_miss(scope);
    };

    let sw_signal: Option<Local<v8::Value>> = signal.and_then(as_obj).and_then(|caller_sig| {
        let ac_ctor = prop_fn(scope, global, "AbortController")?;
        let sw_ac = ac_ctor.new_instance(scope, &[])?;
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, sw_ac.into());
        pair.set_index(scope, 1, caller_sig.into());
        if let Some(on_ab) = make_native_fn(scope, cb_sw_abort_bridge, "", 0, Some(pair.into())) {
            if prop_bool(scope, caller_sig, "aborted") {
                let _ = on_ab.call(scope, global.into(), &[]);
            } else {
                let ev = v8_str(scope, "abort");
                let opts = v8::Object::new(scope);
                set_prop_bool(scope, opts, "once", true);
                let _ = call_method(
                    scope,
                    caller_sig,
                    "addEventListener",
                    &[ev.into(), on_ab.into(), opts.into()],
                );
            }
        }
        get_prop(scope, sw_ac, "signal")
    });

    let Some(req_ctor) = prop_fn(scope, global, "Request") else {
        return sw_miss(scope);
    };
    let uv = v8_str(scope, url);
    let Some(sw_req): Option<Local<v8::Value>> = ({
        v8::tc_scope!(let tc, scope);
        let built = if is_req {
            as_obj(input)
                .and_then(|ro| call_method(tc, ro, "clone", &[]))
                .and_then(as_obj)
                .or_else(|| req_ctor.new_instance(tc, &[input, init.into()]))
        } else {
            let rinit = v8::Object::new(tc);
            set_prop_str(tc, rinit, "method", method);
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
            if let Some(sws) = sw_signal {
                set_prop(tc, rinit, "signal", sws);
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
    if is_req {
        if let (Some(sws), Some(slot)) = (
            sw_signal,
            crate::webidl::fetch::request_api::read_req_slot_opt(scope, sw_req),
        ) {
            set_prop(scope, slot, "signal", sws);
        }
    }
    if !destination.is_empty() || mode_override.is_some() || is_reload || is_history {
        crate::webidl::fetch::request_api::set_request_nav_meta(
            scope,
            sw_req,
            destination,
            mode_override,
            is_reload,
            is_history,
        );
    }

    let g_cur = scope.get_current_context().global(scope);
    let (fev, _wait_arr) = make_extendable_event(scope, g_cur, "fetch");
    let cid = v8_str(scope, &client_id);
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

    if !idx_bool(scope, rbox, 0) {
        return sw_miss(scope);
    }

    let resp_arg = rbox.get_index(scope, 1).unwrap_or(u.into());
    let pctor = prop_obj(scope, global, "Promise")?;
    let resolved = call_method(scope, pctor, "resolve", &[resp_arg]).and_then(as_obj)?;

    let fctx = v8::Array::new(scope, 8);
    let t0_v = v8::Number::new(scope, rt_t0);
    let init_v = v8_str(scope, rt_init);
    let redir_v = get_prop(scope, init, "redirect")
        .filter(|v| v.is_string())
        .or_else(|| {
            as_obj(sw_req)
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
    if let Some(sig) = signal.filter(|v| v.is_object()) {
        fctx.set_index(scope, 7, sig);
    }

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
    prop_obj(scope, global, iface)
        .and_then(|c| get_prop(scope, c, "prototype"))
        .filter(|v| v.is_object())
        .or_else(|| prop_obj(scope, global, "Object").and_then(|c| get_prop(scope, c, "prototype")))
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
    let err: Local<v8::Value> = prop_fn(scope, global, "TypeError")
        .and_then(|c| c.new_instance(scope, &[mv.into()]))
        .map(Into::into)
        .unwrap_or_else(|| v8::Exception::type_error(scope, mv));
    promise_reject(scope, global, err)
}

fn read_notif_perm<'s>(scope: &mut v8::PinScope<'s, '_>, global: Local<'s, v8::Object>) -> String {
    prop_obj(scope, global, "Notification")
        .and_then(|n| get_prop(scope, n, "permission"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "default".to_string())
}

webidl_cb!(fn cb_sw_mgr_method(scope, global, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let kind = idx_i32(scope, ctx, 0).unwrap_or(-1);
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
            if let Some(arr) = as_arr(state) {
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
                    if let Some(arr) = as_arr(state) {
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
                    let en = idx_bool(scope, arr, 0);
                    let hv = arr
                        .get_index(scope, 1)
                        .filter(|v| v.is_string())
                        .unwrap_or_else(|| v8_str(scope, "true").into());
                    (en, hv)
                }
                Err(_) => (false, v8_str(scope, "true").into()),
            };
            set_prop_bool(scope, res, "enabled", en);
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
                    if let Some(set) = as_set(state) {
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
                if let Some(set) = as_set(state) {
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
    rv_opt(&mut rv, out);
});

/// Wire standard W3C sub-managers (`pushManager`, `navigationPreload`, `sync`,
/// `periodicSync`) and notification methods (`getNotifications`,
/// `showNotification`) onto a `ServiceWorkerRegistration` instance so Push/FCM/
/// Workbox/CleverTap/OneSignal SDKs never crash on `undefined` stub getters.
pub(crate) fn attach_sw_reg_managers<'s>(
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
    use diting_runtime::Vm;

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
                    None,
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
                    None,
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
        diting_runtime::vm::perform_current_microtask_checkpoint(scope);
        let prom = Local::<v8::Promise>::try_from(val).ok()?;
        (prom.state() == v8::PromiseState::Fulfilled)
            .then(|| prom.result(scope).boolean_value(scope))
    }
}
