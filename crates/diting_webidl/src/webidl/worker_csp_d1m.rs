//! Worker & SharedWorker Content-Security-Policy enforcement, report-only
//! violation dispatching (`SecurityPolicyViolationEvent`), and Reporting API
//! (`Reporting-Endpoints` / `Report-To`) delivery.

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::mk_fn;
use super::v8_util::{
    as_arr, as_obj, idx_obj, idx_str_lossy, prop_fn, prop_obj, prop_str, prop_u32, webidl_cb,
};
use super::worker_d1m::call_method;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use v8::{Local, PropertyAttribute};

type InheritedCspTuple = (String, String, String, String);

/// Process-scoped handoff of creator-document CSP headers (`csp`, `cspRo`,
/// `reportingEndpoints`, `reportTo`) for `blob:` / `data:` DedicatedWorkers
/// spawned on separate worker threads (CSP3 §4.1.2.1).
static INHERITED_LOCAL_WORKER_CSP: OnceLock<Mutex<HashMap<String, InheritedCspTuple>>> =
    OnceLock::new();

fn inherited_csp_map() -> &'static Mutex<HashMap<String, InheritedCspTuple>> {
    INHERITED_LOCAL_WORKER_CSP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drop cached creator-document CSP snapshots for `blob:` / `data:` workers
/// once no active sessions remain. Never allocates if never initialized.
pub fn clear_inherited_local_worker_csp() {
    if let Some(lock) = INHERITED_LOCAL_WORKER_CSP.get() {
        if let Ok(mut guard) = lock.lock() {
            guard.clear();
            guard.shrink_to_fit();
        }
    }
}

fn snapshot_doc_csp_for_local_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url: &str,
) {
    let low = url.trim_start().to_ascii_lowercase();
    if !low.starts_with("blob:") && !low.starts_with("data:") {
        return;
    }
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    let Some(raw_s) = call_method(scope, ops, "op_csp_get_serialized", &[])
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
    else {
        return;
    };
    if raw_s.length() == 0 {
        return;
    }
    v8::tc_scope!(let tc, scope);
    let Some(parsed) = v8::json::parse(tc, raw_s).and_then(as_obj) else {
        if tc.has_caught() {
            tc.reset();
        }
        return;
    };
    let read_s = |s: &mut v8::PinScope<'_, '_>, k: &str| prop_str(s, parsed, k).unwrap_or_default();
    let csp = read_s(tc, "csp");
    let csp_ro = read_s(tc, "cspRo");
    let ep = read_s(tc, "ep");
    let rt = read_s(tc, "rt");
    if csp.is_empty() && csp_ro.is_empty() {
        return;
    }
    if let Ok(mut guard) = inherited_csp_map().lock() {
        if guard.len() >= 128 {
            guard.clear();
        }
        guard.insert(url.to_string(), (csp, csp_ro, ep, rt));
    }
}

fn inherit_doc_csp_if_local_worker(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
    url_hint: &str,
) {
    let has_csp = get_prop(scope, owner, "_respCsp")
        .filter(|v| v.is_string())
        .is_some_and(|v| !v.to_rust_string_lossy(scope).trim().is_empty());
    let has_ro = get_prop(scope, owner, "_respCspReportOnly")
        .filter(|v| v.is_string())
        .is_some_and(|v| !v.to_rust_string_lossy(scope).trim().is_empty());
    if has_csp || has_ro {
        return;
    }
    let low = url_hint.trim_start().to_ascii_lowercase();
    if !low.starts_with("blob:") && !low.starts_with("data:") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    let Some(raw_s) = call_method(scope, ops, "op_csp_get_serialized", &[])
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
    else {
        return;
    };
    if raw_s.length() == 0 {
        return;
    }
    v8::tc_scope!(let tc, scope);
    let Some(parsed) = v8::json::parse(tc, raw_s).and_then(as_obj) else {
        if tc.has_caught() {
            tc.reset();
        }
        return;
    };
    for (src_k, dst_k) in [
        ("csp", "_respCsp"),
        ("cspRo", "_respCspReportOnly"),
        ("ep", "_respReportingEndpoints"),
        ("rt", "_respReportTo"),
    ] {
        if let Some(v) = get_prop(tc, parsed, src_k)
            .filter(|v| v.is_string() && !v.to_rust_string_lossy(tc).is_empty())
        {
            set_prop(tc, owner, dst_k, v);
        }
    }
}

/// Check whether the creating document's CSP (`worker-src` -> `child-src` ->
/// `script-src` -> `default-src`) allows loading a worker script from `url`.
pub(super) fn check_doc_worker_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url: &str,
) -> bool {
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return true;
    };
    let kind_v = v8_str(scope, "worker");
    let url_v = v8_str(scope, url);
    let emp_v = v8_str(scope, "");
    let allowed = call_method(
        scope,
        ops,
        "op_csp_allows_url",
        &[kind_v.into(), url_v.into(), emp_v.into()],
    )
    .is_none_or(|v| v.boolean_value(scope));
    super::csp_report_d2::flush_csp_violations(scope, global);
    if !allowed {
        return false;
    }
    snapshot_doc_csp_for_local_url(scope, global, url);
    // Also honor dynamically inserted `<meta http-equiv="Content-Security-Policy">`
    // inside `document.head` (HTML §4.2.5.3).
    let Some(doc) = prop_obj(scope, global, "document") else {
        return true;
    };
    let Some(head) = prop_obj(scope, doc, "head") else {
        return true;
    };
    let sel = v8_str(scope, "meta[http-equiv]");
    let Some(metas) = call_method(scope, head, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        return true;
    };
    let len = prop_u32(scope, metas, "length").unwrap_or(0);
    if len == 0 {
        return true;
    }
    let doc_href = prop_obj(scope, global, "location")
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let he_k = v8_str(scope, "http-equiv");
    let ct_k = v8_str(scope, "content");
    let base_v = v8_str(scope, &doc_href);
    for i in 0..len {
        let Some(m) = idx_obj(scope, metas, i) else {
            continue;
        };
        let he = call_method(scope, m, "getAttribute", &[he_k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !he.trim().eq_ignore_ascii_case("content-security-policy") {
            continue;
        }
        let content = call_method(scope, m, "getAttribute", &[ct_k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if content.trim().is_empty() {
            continue;
        }
        let cv = v8_str(scope, &content);
        if call_method(
            scope,
            ops,
            "op_csp_check_policy",
            &[cv.into(), base_v.into(), kind_v.into(), url_v.into()],
        )
        .filter(|v| v.is_string())
        .is_some_and(|v| !v.to_rust_string_lossy(scope).is_empty())
        {
            return false;
        }
    }
    true
}

/// Copy response security/policy headers from `_workerSourceFor` result onto
/// the worker or SharedWorker instance object.
pub(super) fn copy_response_policy_meta(
    scope: &mut v8::PinScope<'_, '_>,
    res_obj: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) {
    for (src_k, dst_k) in [
        ("csp", "_respCsp"),
        ("cspReportOnly", "_respCspReportOnly"),
        ("reportingEndpoints", "_respReportingEndpoints"),
        ("reportTo", "_respReportTo"),
        ("referrerPolicy", "_respReferrerPolicy"),
    ] {
        if let Some(v) = get_prop(scope, res_obj, src_k).filter(|v| v.is_string()) {
            set_prop(scope, owner, dst_k, v);
        }
    }
    let url_hint = get_prop(scope, res_obj, "fetchUrl")
        .or_else(|| get_prop(scope, owner, "_url"))
        .or_else(|| prop_obj(scope, owner, "shim").and_then(|s| get_prop(scope, s, "_url")))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !url_hint.is_empty() {
        inherit_doc_csp_if_local_worker(scope, owner, &url_hint);
    }
}

/// Install a worker-scoped `__diting_checkWorkerCsp(kind, targetUrl)` function
/// on `surf` and `owner`. Returns `true` if the request is allowed to proceed,
/// `false` if blocked by enforced worker response CSP.
pub(super) fn install_worker_csp_checker(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    surf: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    et_opt: Option<Local<'_, v8::Object>>,
) {
    let loc_href = prop_obj(scope, surf, "location")
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !loc_href.is_empty() {
        inherit_doc_csp_if_local_worker(scope, owner, &loc_href);
    }
    super::worker_csp_hooks_d1m::install_worker_csp_checker_native(
        scope, global, surf, owner, et_opt,
    );
}

/// Invoke the installed `__diting_checkWorkerCsp(kind, targetUrl)` on `owner_or_surf`.
/// Returns `true` if allowed, `false` if blocked by enforced CSP.
pub(crate) fn check_worker_csp_rust(
    scope: &mut v8::PinScope<'_, '_>,
    owner_or_surf: Local<'_, v8::Object>,
    kind: &str,
    target_url: &str,
) -> bool {
    let Some(checker) =
        super::v8_util::priv_get_fn(scope, owner_or_surf, b"diting#g:checkWorkerCsp")
    else {
        return true;
    };
    let kv = v8_str(scope, kind);
    let uv = v8_str(scope, target_url);
    checker
        .call(scope, owner_or_surf.into(), &[kv.into(), uv.into()])
        .is_none_or(|v| v.boolean_value(scope))
}

/// Schedule flushing of CSP violations queued by the immediately following
/// `op_csp_allows_url` call (used by `fetch_d1l` & `xhr_d1n` without duplicating
/// report-only events now that `op_csp_allows_url` evaluates both enforced and
/// report-only policies).
pub(super) fn report_doc_csp_report_only(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    _ops: Local<'_, v8::Object>,
    _kind: &str,
    _target_url: &str,
) {
    if let Some(flush_fn) =
        get_prop(scope, global, "__diting_flushCspViolations").filter(|v| v.is_function())
    {
        let _ = super::blob_form_d1e::call_global(scope, global, "queueMicrotask", &[flush_fn]);
    }
}

/// Seed the DedicatedWorker isolate's `CspPolicyList` from response headers
/// (enabling V8 `eval`/`Function`/`WASM` + Trusted Types + `setTimeout` gates)
/// and install the 0-arg `TypeError` guard on `setTimeout`/`setInterval`.
pub(super) fn install_worker_csp_and_timers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    resp_csp: &str,
    resp_csp_ro: &str,
    resp_ep: &str,
    resp_rt: &str,
) {
    super::csp_report_d2::install_reporting_interfaces_if_missing(scope, global);
    super::csp_report_d2::install_wasm_compile_streaming(scope, global);
    super::csp_report_d2::ensure_ops_fetch_hooked(scope, global);
    let mut eff_csp = resp_csp.to_string();
    let mut eff_ro = resp_csp_ro.to_string();
    let mut eff_ep = resp_ep.to_string();
    let mut eff_rt = resp_rt.to_string();
    if eff_csp.is_empty() && eff_ro.is_empty() {
        let loc_href = prop_obj(scope, global, "location")
            .and_then(|l| get_prop(scope, l, "href"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let low = loc_href.trim_start().to_ascii_lowercase();
        if low.starts_with("blob:") || low.starts_with("data:") {
            if let Ok(guard) = inherited_csp_map().lock() {
                if let Some((c, ro, ep, rt)) = guard.get(&loc_href) {
                    eff_csp = c.clone();
                    eff_ro = ro.clone();
                    eff_ep = ep.clone();
                    eff_rt = rt.clone();
                }
            }
        }
        for (val, key) in [
            (&eff_csp, "_respCsp"),
            (&eff_ro, "_respCspReportOnly"),
            (&eff_ep, "_respReportingEndpoints"),
            (&eff_rt, "_respReportTo"),
        ] {
            if !val.is_empty() {
                let sv = v8_str(scope, val);
                let kv = v8_str(scope, key);
                let _ = global.define_own_property(
                    scope,
                    kv.into(),
                    sv.into(),
                    v8::PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }
    if !eff_csp.is_empty() || !eff_ro.is_empty() || !eff_ep.is_empty() || !eff_rt.is_empty() {
        if let Some(ops) = prop_obj(scope, global, "_OPS") {
            let a0 = v8_str(scope, &eff_csp);
            let a1 = v8_str(scope, &eff_ro);
            let a2 = v8_str(scope, &eff_ep);
            let a3 = v8_str(scope, &eff_rt);
            let _ = call_method(
                scope,
                ops,
                "op_csp_add_header",
                &[a0.into(), a1.into(), a2.into(), a3.into()],
            );
        }
    }
    super::worker_csp_hooks_d1m::install_dw_timers_and_fetch_native(scope, global);
}

pub(super) const CTX_SURF: u32 = 0;
pub(super) const CTX_OWNER: u32 = 1;
pub(super) const CTX_ET: u32 = 2;

fn resolve_base_for_reports(base_url: &str) -> &str {
    if base_url
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"blob:"))
    {
        &base_url[5..]
    } else {
        base_url
    }
}

pub(super) fn resolve_url_against(raw: &str, base: &str) -> Option<String> {
    if let Ok(b) = url::Url::parse(base) {
        if let Ok(u) = b.join(raw) {
            return Some(u.into());
        }
    }
    url::Url::parse(raw).ok().map(String::from)
}

fn is_sf_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn parse_endpoints(
    scope: &mut v8::PinScope<'_, '_>,
    re_hdr: &str,
    rt_hdr: &str,
    base_url: &str,
) -> HashMap<String, String> {
    let eff_base = resolve_base_for_reports(base_url);
    let mut map = HashMap::new();
    if !re_hdr.trim().is_empty() {
        let bytes = re_hdr.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            while i < bytes.len() && !is_sf_token_byte(bytes[i]) {
                i += 1;
            }
            let k_start = i;
            while i < bytes.len() && is_sf_token_byte(bytes[i]) {
                i += 1;
            }
            if i == k_start {
                break;
            }
            let key = &re_hdr[k_start..i];
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= bytes.len() || bytes[j] != b'=' {
                continue;
            }
            j += 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= bytes.len() || bytes[j] != b'"' {
                i = j;
                continue;
            }
            j += 1;
            let v_start = j;
            while j < bytes.len() && bytes[j] != b'"' {
                j += 1;
            }
            if j >= bytes.len() {
                break;
            }
            let raw_val = &re_hdr[v_start..j];
            i = j + 1;
            if let Some(href) = resolve_url_against(raw_val, eff_base) {
                map.insert(key.to_string(), href);
            }
        }
    }
    if !rt_hdr.trim().is_empty() {
        let wrapped = format!("[{rt_hdr}]");
        let wv = v8_str(scope, &wrapped);
        v8::tc_scope!(let tc, scope);
        if let Some(arr) = v8::json::parse(tc, wv).and_then(as_arr) {
            for idx in 0..arr.length() {
                let Some(grp) = idx_obj(tc, arr, idx) else {
                    continue;
                };
                let Some(group_name) = prop_str(tc, grp, "group").filter(|s| !s.is_empty()) else {
                    continue;
                };
                if map.contains_key(&group_name) {
                    continue;
                }
                let Some(eps) = get_prop(tc, grp, "endpoints").and_then(as_arr) else {
                    continue;
                };
                let Some(first_ep) = idx_obj(tc, eps, 0) else {
                    continue;
                };
                let Some(ep_url) = prop_str(tc, first_ep, "url").filter(|s| !s.is_empty()) else {
                    continue;
                };
                if let Some(href) = resolve_url_against(&ep_url, eff_base) {
                    map.insert(group_name, href);
                }
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    map
}

pub(super) fn str_prop_nonempty(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> Option<String> {
    get_prop(scope, obj, key)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
}

pub(super) fn str_prop_or_empty(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> String {
    get_prop(scope, obj, key)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn num_prop_or_zero(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> f64 {
    get_prop(scope, obj, key)
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

webidl_cb!(
    fn cb_noop() {}
);

webidl_cb!(fn cb_deliver_spv(scope, args) {
    let Some(pair) = as_arr(args.data()) else {
        return;
    };
    let Some(target) = idx_obj(scope, pair, 0) else {
        return;
    };
    let Some(ev) = pair.get_index(scope, 1) else {
        return;
    };
    if prop_fn(scope, target, "dispatchEvent").is_some() {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, target, "dispatchEvent", &[ev]);
        if tc.has_caught() {
            tc.reset();
        }
    }
});

fn dispatch_spv(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    doc_uri: &str,
    fallback_blocked_uri: &str,
    v_obj: Local<'_, v8::Object>,
    disposition: &str,
) {
    let Some(spv_ctor) = prop_fn(scope, global, "SecurityPolicyViolationEvent") else {
        return;
    };
    let blocked_uri = str_prop_nonempty(scope, v_obj, "blockedURI")
        .unwrap_or_else(|| fallback_blocked_uri.to_string());
    let eff_dir = str_prop_or_empty(scope, v_obj, "effectiveDirective");
    let viol_dir =
        str_prop_nonempty(scope, v_obj, "violatedDirective").unwrap_or_else(|| eff_dir.clone());
    let orig_pol = str_prop_or_empty(scope, v_obj, "originalPolicy");
    let src_file = str_prop_or_empty(scope, v_obj, "sourceFile");
    let line_num = num_prop_or_zero(scope, v_obj, "lineNumber");
    let col_num = num_prop_or_zero(scope, v_obj, "columnNumber");
    let sample = str_prop_or_empty(scope, v_obj, "sample");
    let url_hash = str_prop_or_empty(scope, v_obj, "urlHash");
    let eval_hash = str_prop_or_empty(scope, v_obj, "evalHash");

    let fields = v8::Object::new(scope);
    let fl = v8::Boolean::new(scope, false);
    let empty_s = v8_str(scope, "");
    let s200 = v8::Integer::new(scope, 200);
    set_prop(scope, fields, "bubbles", fl.into());
    set_prop(scope, fields, "cancelable", fl.into());
    let dv = v8_str(scope, doc_uri);
    let bv = v8_str(scope, &blocked_uri);
    let vdv = v8_str(scope, &viol_dir);
    let edv = v8_str(scope, &eff_dir);
    let opv = v8_str(scope, &orig_pol);
    let dispv = v8_str(scope, disposition);
    let sfv = v8_str(scope, &src_file);
    let lnv = v8::Number::new(scope, line_num);
    let cnv = v8::Number::new(scope, col_num);
    let smpv = v8_str(scope, &sample);
    set_prop(scope, fields, "documentURI", dv.into());
    set_prop(scope, fields, "referrer", empty_s.into());
    set_prop(scope, fields, "blockedURI", bv.into());
    set_prop(scope, fields, "violatedDirective", vdv.into());
    set_prop(scope, fields, "effectiveDirective", edv.into());
    set_prop(scope, fields, "originalPolicy", opv.into());
    set_prop(scope, fields, "disposition", dispv.into());
    set_prop(scope, fields, "sourceFile", sfv.into());
    set_prop(scope, fields, "statusCode", s200.into());
    set_prop(scope, fields, "lineNumber", lnv.into());
    set_prop(scope, fields, "columnNumber", cnv.into());
    set_prop(scope, fields, "sample", smpv.into());

    let ev_opt = {
        v8::tc_scope!(let tc, scope);
        let ev_name = v8_str(tc, "securitypolicyviolation");
        let built = spv_ctor.new_instance(tc, &[ev_name.into(), fields.into()]);
        if tc.has_caught() {
            tc.reset();
            None
        } else if let Some(ev) = built {
            let uh_k = v8_str(tc, "urlHash");
            let uh_v = v8_str(tc, &url_hash);
            let _ =
                ev.define_own_property(tc, uh_k.into(), uh_v.into(), PropertyAttribute::READ_ONLY);
            let eh_k = v8_str(tc, "evalHash");
            let eh_v = v8_str(tc, &eval_hash);
            let _ =
                ev.define_own_property(tc, eh_k.into(), eh_v.into(), PropertyAttribute::READ_ONLY);
            if tc.has_caught() {
                tc.reset();
                None
            } else {
                Some(ev)
            }
        } else {
            None
        }
    };
    let Some(ev) = ev_opt else {
        return;
    };
    let pair = v8::Array::new(scope, 2);
    let _ = pair.set_index(scope, 0, target.into());
    let _ = pair.set_index(scope, 1, ev.into());
    let deliver = mk_fn(scope, cb_deliver_spv, "", 0, pair.into());
    if let Some(qm) = prop_fn(scope, global, "queueMicrotask") {
        let _ = qm.call(scope, global.into(), &[deliver.into()]);
    } else {
        let _ = deliver.call(scope, global.into(), &[]);
    }
}

fn post_csp_report(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    orig_fetch: Local<'_, v8::Function>,
    endpoint_url: &str,
    content_type: &str,
    with_credentials: bool,
    payload: Local<'_, v8::String>,
) {
    let prev_hint =
        get_prop(scope, global, "_initiatorHint").unwrap_or_else(|| v8::undefined(scope).into());
    let skip_v = v8_str(scope, "__skip__");
    set_prop(scope, global, "_initiatorHint", skip_v.into());
    {
        v8::tc_scope!(let tc, scope);
        let init = v8::Object::new(tc);
        let post_s = v8_str(tc, "POST");
        set_prop(tc, init, "method", post_s.into());
        if with_credentials {
            let cred_s = v8_str(tc, "same-origin");
            set_prop(tc, init, "credentials", cred_s.into());
        }
        let hdrs = v8::Object::new(tc);
        let ct_v = v8_str(tc, content_type);
        set_prop(tc, hdrs, "Content-Type", ct_v.into());
        set_prop(tc, init, "headers", hdrs.into());
        set_prop(tc, init, "body", payload.into());
        super::v8_util::set_priv_bool(tc, init, super::v8_util::PRIV_FETCH_SKIP_DOC_CSP, true);
        let ep_v = v8_str(tc, endpoint_url);
        if let Some(p_obj) = orig_fetch
            .call(tc, global.into(), &[ep_v.into(), init.into()])
            .and_then(as_obj)
        {
            if prop_fn(tc, p_obj, "catch").is_some() {
                let undef: Local<v8::Value> = v8::undefined(tc).into();
                let noop = mk_fn(tc, cb_noop, "", 0, undef);
                let _ = call_method(tc, p_obj, "catch", &[noop.into()]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    set_prop(scope, global, "_initiatorHint", prev_hint);
}

fn send_report_uri(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    report_uris: Local<'_, v8::Array>,
    doc_uri: &str,
    fallback_blocked_uri: &str,
    v_obj: Local<'_, v8::Object>,
    disposition: &str,
) {
    let Some(orig_fetch) = prop_fn(scope, global, "fetch") else {
        return;
    };
    if report_uris.length() == 0 {
        return;
    }
    let blocked_uri = str_prop_nonempty(scope, v_obj, "blockedURI")
        .unwrap_or_else(|| fallback_blocked_uri.to_string());
    let eff_dir = str_prop_or_empty(scope, v_obj, "effectiveDirective");
    let viol_dir =
        str_prop_nonempty(scope, v_obj, "violatedDirective").unwrap_or_else(|| eff_dir.clone());
    let orig_pol = str_prop_or_empty(scope, v_obj, "originalPolicy");
    let sample = str_prop_or_empty(scope, v_obj, "sample");

    let body = v8::Object::new(scope);
    let empty_s = v8_str(scope, "");
    let s200 = v8::Integer::new(scope, 200);
    let dv = v8_str(scope, doc_uri);
    let vdv = v8_str(scope, &viol_dir);
    let edv = v8_str(scope, &eff_dir);
    let opv = v8_str(scope, &orig_pol);
    let dispv = v8_str(scope, disposition);
    let bv = v8_str(scope, &blocked_uri);
    let smpv = v8_str(scope, &sample);
    set_prop(scope, body, "document-uri", dv.into());
    set_prop(scope, body, "referrer", empty_s.into());
    set_prop(scope, body, "violated-directive", vdv.into());
    set_prop(scope, body, "effective-directive", edv.into());
    set_prop(scope, body, "original-policy", opv.into());
    set_prop(scope, body, "disposition", dispv.into());
    set_prop(scope, body, "blocked-uri", bv.into());
    set_prop(scope, body, "status-code", s200.into());
    set_prop(scope, body, "script-sample", smpv.into());
    if let Some(sf) = str_prop_nonempty(scope, v_obj, "sourceFile") {
        let ln = num_prop_or_zero(scope, v_obj, "lineNumber");
        let cn = num_prop_or_zero(scope, v_obj, "columnNumber");
        let sfv = v8_str(scope, &sf);
        let lnv = v8::Number::new(scope, ln);
        let cnv = v8::Number::new(scope, cn);
        set_prop(scope, body, "source-file", sfv.into());
        set_prop(scope, body, "line-number", lnv.into());
        set_prop(scope, body, "column-number", cnv.into());
    }
    if let Some(uh) = str_prop_nonempty(scope, v_obj, "urlHash") {
        let uhv = v8_str(scope, &uh);
        set_prop(scope, body, "url-hash", uhv.into());
    }
    if let Some(eh) = str_prop_nonempty(scope, v_obj, "evalHash") {
        let ehv = v8_str(scope, &eh);
        set_prop(scope, body, "eval-hash", ehv.into());
    }
    let wrap = v8::Object::new(scope);
    set_prop(scope, wrap, "csp-report", body.into());
    let Some(payload) = v8::json::stringify(scope, wrap.into()) else {
        return;
    };
    let eff_base = resolve_base_for_reports(doc_uri);
    for i in 0..report_uris.length() {
        let Some(raw) = idx_str_lossy(scope, report_uris, i) else {
            continue;
        };
        let Some(ep) = resolve_url_against(&raw, eff_base) else {
            continue;
        };
        post_csp_report(
            scope,
            global,
            orig_fetch,
            &ep,
            "application/csp-report",
            true,
            payload,
        );
    }
}

fn send_report(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    endpoint_url: &str,
    doc_uri: &str,
    fallback_blocked_uri: &str,
    v_obj: Local<'_, v8::Object>,
    disposition: &str,
) {
    let Some(orig_fetch) = prop_fn(scope, global, "fetch") else {
        return;
    };
    if endpoint_url.is_empty() {
        return;
    }
    let blocked_uri = str_prop_nonempty(scope, v_obj, "blockedURI")
        .unwrap_or_else(|| fallback_blocked_uri.to_string());
    let sf = str_prop_nonempty(scope, v_obj, "sourceFile");
    let ua = prop_obj(scope, global, "navigator")
        .and_then(|n| prop_str(scope, n, "userAgent"))
        .unwrap_or_default();
    let eff_dir = str_prop_or_empty(scope, v_obj, "effectiveDirective");
    let orig_pol = str_prop_or_empty(scope, v_obj, "originalPolicy");
    let sample = str_prop_or_empty(scope, v_obj, "sample");

    let null_v: Local<v8::Value> = v8::null(scope).into();
    let body = v8::Object::new(scope);
    let dv = v8_str(scope, doc_uri);
    let empty_s = v8_str(scope, "");
    let bv = v8_str(scope, &blocked_uri);
    let edv = v8_str(scope, &eff_dir);
    let opv = v8_str(scope, &orig_pol);
    let smpv = v8_str(scope, &sample);
    let dispv = v8_str(scope, disposition);
    let s200 = v8::Integer::new(scope, 200);
    set_prop(scope, body, "documentURL", dv.into());
    set_prop(scope, body, "referrer", empty_s.into());
    set_prop(scope, body, "blockedURL", bv.into());
    set_prop(scope, body, "effectiveDirective", edv.into());
    set_prop(scope, body, "originalPolicy", opv.into());
    match &sf {
        Some(s) => {
            let ln = num_prop_or_zero(scope, v_obj, "lineNumber");
            let cn = num_prop_or_zero(scope, v_obj, "columnNumber");
            let sfv = v8_str(scope, s);
            let lnv = v8::Number::new(scope, ln);
            let cnv = v8::Number::new(scope, cn);
            set_prop(scope, body, "sourceFile", sfv.into());
            set_prop(scope, body, "lineNumber", lnv.into());
            set_prop(scope, body, "columnNumber", cnv.into());
        }
        None => {
            set_prop(scope, body, "sourceFile", null_v);
            set_prop(scope, body, "lineNumber", null_v);
            set_prop(scope, body, "columnNumber", null_v);
        }
    }
    set_prop(scope, body, "sample", smpv.into());
    set_prop(scope, body, "disposition", dispv.into());
    set_prop(scope, body, "statusCode", s200.into());

    let item = v8::Object::new(scope);
    let ty_v = v8_str(scope, "csp-violation");
    let z = v8::Integer::new(scope, 0);
    let uav = v8_str(scope, &ua);
    set_prop(scope, item, "type", ty_v.into());
    set_prop(scope, item, "age", z.into());
    set_prop(scope, item, "url", dv.into());
    set_prop(scope, item, "user_agent", uav.into());
    set_prop(scope, item, "body", body.into());

    let arr = v8::Array::new(scope, 1);
    let _ = arr.set_index(scope, 0, item.into());
    let Some(payload) = v8::json::stringify(scope, arr.into()) else {
        return;
    };
    post_csp_report(
        scope,
        global,
        orig_fetch,
        endpoint_url,
        "application/reports+json",
        false,
        payload,
    );
}

pub(super) fn emit_violations(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    list: Local<'_, v8::Array>,
    disposition: &str,
    doc_uri: &str,
    fallback_blocked_uri: &str,
) {
    let re_hdr = idx_obj(scope, ctx, CTX_OWNER)
        .map(|o| str_prop_or_empty(scope, o, "_respReportingEndpoints"))
        .unwrap_or_default();
    let rt_hdr = idx_obj(scope, ctx, CTX_OWNER)
        .map(|o| str_prop_or_empty(scope, o, "_respReportTo"))
        .unwrap_or_default();
    let endpoints = parse_endpoints(scope, &re_hdr, &rt_hdr, doc_uri);
    let Some(target) = idx_obj(scope, ctx, CTX_ET).or_else(|| idx_obj(scope, ctx, CTX_SURF)) else {
        return;
    };
    for i in 0..list.length() {
        let Some(v_obj) = idx_obj(scope, list, i) else {
            continue;
        };
        dispatch_spv(
            scope,
            global,
            target,
            doc_uri,
            fallback_blocked_uri,
            v_obj,
            disposition,
        );
        if let Some(ep_url) = str_prop_nonempty(scope, v_obj, "reportTo")
            .and_then(|g| endpoints.get(&g))
            .cloned()
        {
            send_report(
                scope,
                global,
                &ep_url,
                doc_uri,
                fallback_blocked_uri,
                v_obj,
                disposition,
            );
        } else if let Some(uris) = get_prop(scope, v_obj, "reportUris").and_then(as_arr) {
            send_report_uri(
                scope,
                global,
                uris,
                doc_uri,
                fallback_blocked_uri,
                v_obj,
                disposition,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_inherited_local_worker_csp_empties_cached_entries() {
        {
            let mut guard = inherited_csp_map().lock().unwrap();
            guard.insert(
                "blob:https://example.test/worker-clear-test".to_string(),
                (
                    "default-src 'self'".to_string(),
                    String::new(),
                    String::new(),
                    String::new(),
                ),
            );
            assert!(!guard.is_empty());
        }
        clear_inherited_local_worker_csp();
        let guard = inherited_csp_map().lock().unwrap();
        assert!(guard.is_empty());
    }
}
