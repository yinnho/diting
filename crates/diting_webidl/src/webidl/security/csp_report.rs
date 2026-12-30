//! CSP3 violation reporting engine, `ReportBody`, `CSPViolationReportBody`,
//! `ReportingObserver`, `report-uri` / `report-to` delivery, V8 eval/WASM gates,
//! iframe `frame-src` wrapper, and `WebAssembly.{compileStreaming,instantiateStreaming}`.
//!
//! Exposes two cross-coder global helpers (auto-hidden from `surface_snapshot`):
//! - `globalThis.__diting_flushCspViolations()`
//! - `globalThis.__diting_checkElementCsp(kind, url, nonceOrSample)`

#[path = "csp_report_extra.rs"]
mod extra;

pub(crate) use super::trusted_types::format_callsite_sample;
use crate::webidl::core::convert::{fail, illegal_invocation};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_bool, idx_fn, idx_obj, idx_str, priv_get, priv_key,
    priv_set, prop_arr, prop_fn, prop_obj, prop_u32, set_prop_str, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{
    RawCb, alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot,
};
use crate::webidl::worker::worker_core::call_method;
pub use extra::{BlobCspSnapshot, lookup_blob_csp_snapshot, parse_reporting_endpoints};
pub(crate) use extra::{
    append_iframe_meta_csp, capture_blob_csp_for_url, check_iframe_script_attr_csp,
    check_iframe_subresource_csp, check_iframe_timer_csp, check_iframe_wasm_eval_csp,
    check_iframe_webrtc_csp, check_iframe_worklet_csp, check_object_or_embed_fetch_response,
    check_shadow_style_el_csp, consume_prechecked_img_csp, copy_cloned_cssom_descendants,
    enter_cssom_style_guard, iframe_doc_has_csp_fast, init_iframe_csp_for_el,
    is_same_doc_fragment_nav as is_same_doc_fragment_nav_pub, scan_shadow_root_csp,
};
use v8::{Local, Name, PropertyAttribute};

const PRIV_CSP_BODY: &str = "diting:csp_report_body";
pub(crate) const PRIV_IV_BODY: &str = "diting:iv_report_body";
pub(crate) const PRIV_REPORT_BODY_BRAND: &str = "diting:report_body_brand";
const PRIV_RO_STATE: &str = "diting:reporting_observer_state";
const PRIV_REALM_REPORTING: &str = "diting:realm_reporting";
const MAX_BUFFERED_REPORTS: u32 = 100;

#[rustfmt::skip]
const CSP_BODY_FIELDS: [&str; 11] = [
    "blockedURL", "columnNumber", "disposition", "documentURL", "effectiveDirective",
    "lineNumber", "originalPolicy", "referrer", "sample", "sourceFile", "statusCode",
];

crate::webidl::core::v8_util::ext_refs!(=>
    cb_report_body_to_json, cb_csp_body_getter, cb_csp_body_to_json, cb_report_to_json,
    cb_ro_ctor, cb_ro_disconnect, cb_ro_observe, cb_ro_take_records, cb_ro_deliver_microtask,
    cb_spv_dispatch_microtask, cb_flush_csp_violations, cb_check_element_csp,
    cb_csp_load_iframe_src, cb_iframe_blocked_load,
);
pub(crate) const EXTRA_REFS: &[crate::webidl::finalize::finalize_window::RawCb] = &extra::EXT_REFS;

pub(crate) fn get_priv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let pk = priv_key(scope, name);
    (obj.has_private(scope, pk) == Some(true))
        .then(|| obj.get_private(scope, pk))
        .flatten()
}

pub(crate) fn set_priv(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let pk = priv_key(scope, name);
    let _ = obj.set_private(scope, pk, val);
}

fn mk_runtime_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    data: Local<'s, v8::Value>,
    len: i32,
) -> Option<Local<'s, v8::Function>> {
    v8::Function::builder_raw(cb)
        .data(data)
        .length(len)
        .build(scope)
}

fn str_or_null<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> Local<'s, v8::Value> {
    if s.is_empty() {
        v8::null(scope).into()
    } else {
        v8_str(scope, s).into()
    }
}

fn get_realm_reporting<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    if let Some(arr) = get_priv(scope, global, PRIV_REALM_REPORTING).and_then(as_arr) {
        return arr;
    }
    let arr = v8::Array::new(scope, 2);
    let obs = v8::Array::new(scope, 0);
    let buf = v8::Array::new(scope, 0);
    arr.set_index(scope, 0, obs.into());
    arr.set_index(scope, 1, buf.into());
    set_priv(scope, global, PRIV_REALM_REPORTING, arr.into());
    arr
}

fn str_prop(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, key: &str) -> String {
    get_prop(scope, obj, key)
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn u32_prop(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, key: &str) -> u32 {
    prop_u32(scope, obj, key).unwrap_or(0)
}

fn build_csp_body_values<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    let doc_uri = str_prop(scope, v, "documentURI");
    let referrer = str_prop(scope, v, "referrer");
    let blocked = str_prop(scope, v, "blockedURI");
    let eff_dir = str_prop(scope, v, "effectiveDirective");
    let orig_pol = str_prop(scope, v, "originalPolicy");
    let src_file = str_prop(scope, v, "sourceFile");
    let sample = str_prop(scope, v, "sample");
    let disp_s = if str_prop(scope, v, "disposition") == "report" {
        "report"
    } else {
        "enforce"
    };
    let status = u32_prop(scope, v, "statusCode") & 0xFFFF;
    let line = u32_prop(scope, v, "lineNumber");
    let col = u32_prop(scope, v, "columnNumber");

    let items: [Local<v8::Value>; 11] = [
        str_or_null(scope, &blocked),
        if col == 0 && src_file.is_empty() {
            v8::null(scope).into()
        } else {
            v8::Number::new(scope, f64::from(col)).into()
        },
        v8_str(scope, disp_s).into(),
        v8_str(scope, &doc_uri).into(),
        v8_str(scope, &eff_dir).into(),
        if line == 0 && src_file.is_empty() {
            v8::null(scope).into()
        } else {
            v8::Number::new(scope, f64::from(line)).into()
        },
        v8_str(scope, &orig_pol).into(),
        v8_str(scope, &referrer).into(),
        v8_str(scope, &sample).into(),
        str_or_null(scope, &src_file),
        v8::Integer::new_from_unsigned(scope, status).into(),
    ];
    let arr = v8::Array::new(scope, 11);
    for (i, item) in items.into_iter().enumerate() {
        arr.set_index(scope, i as u32, item);
    }
    arr
}

fn body_array_to_plain_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    vals: Local<'_, v8::Array>,
) -> Local<'s, v8::Object> {
    let out = v8::Object::new(scope);
    for (i, field) in CSP_BODY_FIELDS.iter().enumerate() {
        let val = vals
            .get_index(scope, i as u32)
            .unwrap_or_else(|| v8::null(scope).into());
        set_prop(scope, out, field, val);
    }
    out
}

fn make_csp_report_object<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    v: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let vals = build_csp_body_values(scope, v);
    // CSP3 `dictionary CSPViolationReportBody : ReportBody`: ReportingObserver
    // receives a plain dictionary object (`Object.prototype`, own keys, no `toJSON`).
    let body = body_array_to_plain_obj(scope, vals);

    let report = v8::Object::new(scope);
    let ty_v = v8_str(scope, "csp-violation");
    let url_s = str_prop(scope, v, "documentURI");
    let url_v = v8_str(scope, &url_s);
    set_prop(scope, report, "type", ty_v.into());
    set_prop(scope, report, "url", url_v.into());
    set_prop(scope, report, "body", body.into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    if let Some(tj) = mk_runtime_fn(scope, cb_report_to_json, undef, 0) {
        let k = v8_str(scope, "toJSON");
        let _ =
            report.define_own_property(scope, k.into(), tj.into(), PropertyAttribute::DONT_ENUM);
    }
    report
}

fn observer_wants_type(
    scope: &mut v8::PinScope<'_, '_>,
    rec: Local<'_, v8::Array>,
    report_type: &str,
) -> bool {
    let Some(types_v) = rec.get_index(scope, 1) else {
        return true;
    };
    let Some(types) = as_arr(types_v) else {
        return true;
    };
    (0..types.length()).any(|i| {
        types
            .get_index(scope, i)
            .is_some_and(|t| t.to_rust_string_lossy(scope) == report_type)
    })
}

fn schedule_observer_delivery(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obs: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) {
    if idx_bool(scope, rec, 5) {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 5, tv.into());
    let obs_v: Local<v8::Value> = Local::new(scope, obs).into();
    if let Some(cb) = mk_runtime_fn(scope, cb_ro_deliver_microtask, obs_v, 0) {
        let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
    }
}

pub(crate) fn push_typed_report_to_observers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    report_type: &str,
    report: Local<'_, v8::Object>,
) {
    let state = get_realm_reporting(scope, global);
    if let Some(buf) = idx_arr(scope, state, 1) {
        if buf.length() >= MAX_BUFFERED_REPORTS {
            let _ = call_method(scope, buf.into(), "shift", &[]);
        }
        let len = buf.length();
        buf.set_index(scope, len, report.into());
    }
    let Some(observers) = idx_arr(scope, state, 0) else {
        return;
    };
    for i in 0..observers.length() {
        let Some(obs) = idx_obj(scope, observers, i) else {
            continue;
        };
        let Some(rec) = get_priv(scope, obs, PRIV_RO_STATE).and_then(as_arr) else {
            continue;
        };
        if !idx_bool(scope, rec, 4) || !observer_wants_type(scope, rec, report_type) {
            continue;
        }
        if let Some(q) = idx_arr(scope, rec, 3) {
            let qlen = q.length();
            q.set_index(scope, qlen, report.into());
            schedule_observer_delivery(scope, global, obs, rec);
        }
    }
}

pub(crate) fn push_csp_report_to_observers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'_, v8::Object>,
) {
    let report = make_csp_report_object(scope, global, v);
    push_typed_report_to_observers(scope, global, "csp-violation", report);
}

/// Parse both RFC 8941 `Reporting-Endpoints` and legacy `Report-To` JSON headers
/// into a single `(endpoint_name -> resolved_url)` map (`Reporting-Endpoints` wins on conflicts).
pub(crate) fn parse_reporting_endpoints_and_report_to(
    scope: &mut v8::PinScope<'_, '_>,
    reporting_endpoints: &str,
    report_to_hdr: &str,
    base_url: &str,
) -> std::collections::HashMap<String, String> {
    let mut map = parse_reporting_endpoints(reporting_endpoints, base_url);
    if !report_to_hdr.trim().is_empty() {
        let base_s = if base_url
            .as_bytes()
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"blob:"))
        {
            &base_url[5..]
        } else {
            base_url
        };
        v8::tc_scope!(let tc, scope);
        let wrapped = format!("[{report_to_hdr}]");
        let parsed = v8::String::new(tc, &wrapped)
            .and_then(|s| v8::json::parse(tc, s))
            .and_then(as_arr);
        if let Some(groups) = parsed {
            for i in 0..groups.length() {
                let Some(grp) = idx_obj(tc, groups, i) else {
                    continue;
                };
                let grp_name = str_prop(tc, grp, "group");
                if grp_name.is_empty() || map.contains_key(&grp_name) {
                    continue;
                }
                if let Some(url_s) = prop_arr(tc, grp, "endpoints")
                    .and_then(|a| a.get_index(tc, 0))
                    .and_then(as_obj)
                    .map(|e| str_prop(tc, e, "url"))
                    .filter(|s| !s.is_empty())
                    && let Ok(u) = url::Url::parse(&url_s)
                        .or_else(|_| url::Url::parse(base_s).and_then(|b| b.join(&url_s)))
                {
                    map.insert(grp_name, u.to_string());
                }
            }
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    map
}

/// Resolve a `report-to` endpoint from `Reporting-Endpoints` (RFC 8941) or
/// legacy `Report-To` JSON headers (http/https only).
fn resolve_report_to_endpoint(
    scope: &mut v8::PinScope<'_, '_>,
    ep_name: &str,
    reporting_endpoints: &str,
    report_to_hdr: &str,
    base_url: &str,
) -> Option<String> {
    if ep_name.is_empty() {
        return None;
    }
    let map = parse_reporting_endpoints_and_report_to(
        scope,
        reporting_endpoints,
        report_to_hdr,
        base_url,
    );
    map.get(ep_name).and_then(|raw| {
        url::Url::parse(raw)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .map(|u| u.to_string())
    })
}

fn post_csp_report(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    endpoint_url: &str,
    content_type: &str,
    body_val: Local<'_, v8::Value>,
) {
    v8::tc_scope!(let tc, scope);
    let Some(body_s) = v8::json::stringify(tc, body_val) else {
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        return;
    };
    let body_json = body_s.to_rust_string_lossy(tc);
    if content_type == "application/csp-report"
        && extra::should_suppress_duplicate_csp_report(tc, global, endpoint_url, &body_json)
    {
        return;
    }
    let Some(fetch_fn) = prop_fn(tc, global, "fetch") else {
        return;
    };
    let init = v8::Object::new(tc);
    let m_v = v8_str(tc, "POST");
    let creds_v = v8_str(tc, "same-origin");
    let hdrs = v8::Object::new(tc);
    set_prop_str(tc, hdrs, "Content-Type", content_type);
    set_prop(tc, init, "method", m_v.into());
    set_prop(tc, init, "credentials", creds_v.into());
    set_prop(tc, init, "headers", hdrs.into());
    set_prop(tc, init, "body", body_s.into());
    crate::webidl::core::v8_util::set_priv_bool(
        tc,
        init,
        crate::webidl::core::v8_util::PRIV_FETCH_SKIP_DOC_CSP,
        true,
    );

    let prev_hint = get_prop(tc, global, "_initiatorHint").unwrap_or_else(|| v8::null(tc).into());
    set_prop_str(tc, global, "_initiatorHint", "__skip__");
    let u_v = v8_str(tc, endpoint_url);
    if let Some(p) = fetch_fn
        .call(tc, global.into(), &[u_v.into(), init.into()])
        .and_then(as_obj)
    {
        let undef: Local<v8::Value> = v8::undefined(tc).into();
        if let Some(noop) = mk_runtime_fn(tc, crate::webidl::core::v8_util::cb_noop, undef, 0) {
            let _ = call_method(tc, p, "catch", &[noop.into()]);
        }
    }
    set_prop(tc, global, "_initiatorHint", prev_hint);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

fn deliver_network_reports(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'_, v8::Object>,
) {
    let doc_uri = str_prop(scope, v, "documentURI");
    let resolve_base = {
        let cand = doc_uri.strip_prefix("blob:").unwrap_or(&doc_uri);
        if url::Url::parse(cand)
            .ok()
            .is_some_and(|u| matches!(u.scheme(), "http" | "https"))
        {
            cand.to_string()
        } else {
            let loc = prop_obj(scope, global, "location")
                .map(|l| str_prop(scope, l, "href"))
                .unwrap_or_default();
            loc.strip_prefix("blob:").unwrap_or(&loc).to_string()
        }
    };
    let report_to = str_prop(scope, v, "reportTo");
    let rep_ep = str_prop(scope, v, "reportingEndpoints");
    let rep_to_hdr = str_prop(scope, v, "reportToHeader");

    // CSP3 §5.3.2: matching `report-to` endpoint supersedes `report-uri`.
    if let Some(ep_url) =
        resolve_report_to_endpoint(scope, &report_to, &rep_ep, &rep_to_hdr, &resolve_base)
    {
        let ua = prop_obj(scope, global, "navigator")
            .map(|n| str_prop(scope, n, "userAgent"))
            .unwrap_or_default();
        let body_vals = build_csp_body_values(scope, v);
        let body_obj = body_array_to_plain_obj(scope, body_vals);
        let entry = v8::Object::new(scope);
        let z = v8::Integer::new(scope, 0);
        let ty = v8_str(scope, "csp-violation");
        let uv = v8_str(scope, &doc_uri);
        let uav = v8_str(scope, &ua);
        set_prop(scope, entry, "age", z.into());
        set_prop(scope, entry, "type", ty.into());
        set_prop(scope, entry, "url", uv.into());
        set_prop(scope, entry, "user_agent", uav.into());
        set_prop(scope, entry, "body", body_obj.into());
        let arr = v8::Array::new(scope, 1);
        arr.set_index(scope, 0, entry.into());
        post_csp_report(
            scope,
            global,
            &ep_url,
            "application/reports+json",
            arr.into(),
        );
        return;
    }

    let Some(uris) = prop_arr(scope, v, "reportUris").filter(|a| a.length() > 0) else {
        return;
    };
    let inner = v8::Object::new(scope);
    for (dst, src) in [
        ("document-uri", "documentURI"),
        ("referrer", "referrer"),
        ("violated-directive", "violatedDirective"),
        ("effective-directive", "effectiveDirective"),
        ("original-policy", "originalPolicy"),
        ("disposition", "disposition"),
        ("blocked-uri", "blockedURI"),
        ("script-sample", "sample"),
    ] {
        let prop_s = str_prop(scope, v, src);
        set_prop_str(scope, inner, dst, &prop_s);
    }
    let st_code = u32_prop(scope, v, "statusCode") & 0xFFFF;
    let st_v = v8::Integer::new_from_unsigned(scope, st_code);
    set_prop(scope, inner, "status-code", st_v.into());
    let src_file = str_prop(scope, v, "sourceFile");
    if !src_file.is_empty() {
        let line_n = u32_prop(scope, v, "lineNumber");
        let col_n = u32_prop(scope, v, "columnNumber");
        let sf = v8_str(scope, &src_file);
        let ln = v8::Number::new(scope, f64::from(line_n));
        let cl = v8::Number::new(scope, f64::from(col_n));
        set_prop(scope, inner, "source-file", sf.into());
        set_prop(scope, inner, "line-number", ln.into());
        set_prop(scope, inner, "column-number", cl.into());
    }
    for (dst, src) in [("url-hash", "urlHash"), ("eval-hash", "evalHash")] {
        let hs = str_prop(scope, v, src);
        if !hs.is_empty() {
            set_prop_str(scope, inner, dst, &hs);
        }
    }
    let wrapper = v8::Object::new(scope);
    set_prop(scope, wrapper, "csp-report", inner.into());
    let base = url::Url::parse(&resolve_base).ok();
    for i in 0..uris.length() {
        let Some(raw) = idx_str(scope, uris, i) else {
            continue;
        };
        let resolved = url::Url::parse(&raw)
            .ok()
            .or_else(|| base.as_ref().and_then(|b| b.join(&raw).ok()));
        if let Some(u) = resolved.filter(|u| matches!(u.scheme(), "http" | "https")) {
            post_csp_report(
                scope,
                global,
                u.as_str(),
                "application/csp-report",
                wrapper.into(),
            );
        }
    }
}

/// Drain queued violations from `_OPS.op_csp_take_violations()` and dispatch
/// `ReportingObserver`, `SecurityPolicyViolationEvent`, and `report-to`/`report-uri`.
pub(crate) fn flush_csp_violations(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    flush_csp_violations_with_target(scope, global, None);
}

pub(crate) fn flush_csp_violations_with_target(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target_override: Option<Local<'_, v8::Object>>,
) {
    flush_csp_violations_ex(scope, global, target_override, 0, 0);
}

fn sanitize_source_file_for_report(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let Ok(mut u) = url::Url::parse(raw) else {
        return String::new();
    };
    let scheme = u.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "ws" | "wss") {
        return scheme;
    }
    u.set_query(None);
    u.set_fragment(None);
    let _ = u.set_username("");
    let _ = u.set_password(None);
    u.to_string()
}

pub(super) fn capture_lazy_callsite_pub(
    scope: &mut v8::PinScope<'_, '_>,
) -> Option<(String, u32, u32)> {
    capture_lazy_callsite(scope)
}

pub(super) fn elem_attr_csp_trimmed(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> String {
    let k = v8_str(scope, "csp");
    call_method(scope, el, "getAttribute", &[k.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).trim().to_string())
        .unwrap_or_default()
}

pub(super) fn emit_single_csp_violation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'_, v8::Object>,
    target_override: Option<Local<'_, v8::Object>>,
) {
    v8::tc_scope!(let tc, scope);
    let spv_target = target_override
        .or_else(|| prop_obj(tc, global, "document"))
        .or_else(|| prop_obj(tc, global, "self"))
        .unwrap_or(global);
    push_csp_report_to_observers(tc, global, v);
    let pair = v8::Array::new(tc, 2);
    pair.set_index(tc, 0, v.into());
    pair.set_index(tc, 1, spv_target.into());
    if let Some(cb) = mk_runtime_fn(tc, cb_spv_dispatch_microtask, pair.into(), 0) {
        let spv_tgt_l = Local::new(tc, spv_target);
        let use_task = crate::webidl::dom::event_hooks::is_in_shadow_tree(tc, spv_tgt_l)
            && get_prop(tc, global, "_runAsMacrotask").is_some_and(|f| f.is_function());
        if use_task {
            let _ = call_global(tc, global, "_runAsMacrotask", &[cb.into()]);
        } else {
            let _ = call_global(tc, global, "queueMicrotask", &[cb.into()]);
        }
    }
    deliver_network_reports(tc, global, v);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

fn capture_lazy_callsite(scope: &mut v8::PinScope<'_, '_>) -> Option<(String, u32, u32)> {
    let framed = format_callsite_sample(scope, "");
    let after = framed.strip_prefix('\0')?;
    let mut parts = after.splitn(4, '\0');
    let file = sanitize_source_file_for_report(parts.next().unwrap_or(""));
    let line = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    let col = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    if file.is_empty() && line == 0 && col == 0 {
        None
    } else {
        Some((file, line, col))
    }
}

fn flush_csp_violations_ex(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target_override: Option<Local<'_, v8::Object>>,
    line_override: u32,
    col_override: u32,
) {
    flush_csp_violations_inner(
        scope,
        global,
        target_override,
        line_override,
        col_override,
        false,
    );
}

fn flush_csp_violations_inner(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target_override: Option<Local<'_, v8::Object>>,
    line_override: u32,
    col_override: u32,
    allow_lazy_callsite: bool,
) {
    extra::ensure_ops_fetch_hooked(scope, global);
    v8::tc_scope!(let tc, scope);
    let (next_tgt, eff_line, eff_col) = extra::consume_next_spv_overrides(
        tc,
        global,
        target_override.is_none(),
        line_override,
        col_override,
    );
    let Some(ops) = prop_obj(tc, global, "_OPS") else {
        return;
    };
    let Some(raw_v) = call_method(tc, ops, "op_csp_take_violations", &[]) else {
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        return;
    };
    let Some(parsed) = as_arr(raw_v) else {
        return;
    };
    if parsed.length() == 0 {
        return;
    }
    let spv_target = target_override
        .or(next_tgt)
        .or_else(|| prop_obj(tc, global, "document"))
        .or_else(|| prop_obj(tc, global, "self"))
        .unwrap_or(global);
    let mut lazy_cs: Option<Option<(String, u32, u32)>> = None;
    for i in 0..parsed.length() {
        let Some(v) = idx_obj(tc, parsed, i) else {
            continue;
        };
        if eff_line > 0 {
            let lv = v8::Integer::new_from_unsigned(tc, eff_line);
            let cv = v8::Integer::new_from_unsigned(tc, eff_col);
            set_prop(tc, v, "lineNumber", lv.into());
            set_prop(tc, v, "columnNumber", cv.into());
            if str_prop(tc, v, "sourceFile").is_empty() {
                let doc_u = str_prop(tc, v, "documentURI");
                if !doc_u.is_empty() {
                    set_prop_str(tc, v, "sourceFile", &doc_u);
                }
            }
        } else if allow_lazy_callsite
            && str_prop(tc, v, "sourceFile").is_empty()
            && u32_prop(tc, v, "lineNumber") == 0
        {
            let cs = lazy_cs.get_or_insert_with(|| capture_lazy_callsite(tc));
            if let Some((ref sf, ln, cl)) = *cs {
                if !sf.is_empty() {
                    set_prop_str(tc, v, "sourceFile", sf);
                }
                if ln > 0 {
                    let lv = v8::Integer::new_from_unsigned(tc, ln);
                    let cv = v8::Integer::new_from_unsigned(tc, cl);
                    set_prop(tc, v, "lineNumber", lv.into());
                    set_prop(tc, v, "columnNumber", cv.into());
                }
            }
        }
        emit_single_csp_violation(tc, global, v, Some(spv_target));
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

/// O(1) pure-Rust check for whether the active browsing context's main document
/// has any CSP policy (enforced or report-only) via `LayoutStyleHost::csp_meta`.
/// Returns `None` when no `LayoutStyleHost` is attached (e.g. Workers or bare
/// standalone VMs without a host).
#[inline]
pub(crate) fn layout_host_has_doc_csp(scope: &v8::PinScope<'_, '_>) -> Option<bool> {
    crate::layout_host::with_layout_host_ref(scope, |h| h.csp_meta(None))
}

/// Fast zero-allocation check whether the current document has any CSP policy
/// (enforced or report-only). Falls back to `true` when the op is unavailable.
pub(crate) fn doc_has_csp_fast(
    scope: &mut v8::PinScope<'_, '_>,
    ops: Local<'_, v8::Object>,
) -> bool {
    if let Some(has) = layout_host_has_doc_csp(scope) {
        return has;
    }
    let Some(f) = crate::webidl::core::v8_util::prop_fn(scope, ops, "op_csp_doc_report_only_check")
    else {
        return true;
    };
    let k = v8_str(scope, "__doc_sec_flags__");
    let e = v8_str(scope, "");
    let Some(res) = f.call(scope, ops.into(), &[k.into(), e.into()]) else {
        return true;
    };
    let Ok(s) = Local::<v8::String>::try_from(res) else {
        return true;
    };
    if s.length() == 0 {
        return false;
    }
    (s.to_rust_string_lossy(scope).parse::<u32>().unwrap_or(1) & 1) != 0
}

pub(crate) fn check_eval_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    is_wasm: bool,
    is_trusted_script: bool,
    sample: &str,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let Some(ops) = prop_obj(tc, global, "_OPS") else {
        return true;
    };
    if !doc_has_csp_fast(tc, ops) {
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        return true;
    }
    if let Some(eh_allowed) = super::csp_eval_hash::maybe_check_eval_with_hashes(
        tc,
        global,
        ops,
        is_wasm,
        is_trusted_script,
        sample,
    ) {
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        return eh_allowed;
    }
    let s_v = if sample.starts_with('\0') {
        let framed = format_callsite_sample(tc, sample);
        v8_str(tc, &framed)
    } else {
        v8_str(tc, sample)
    };
    let w_v = v8::Boolean::new(tc, is_wasm);
    let t_v = v8::Boolean::new(tc, is_trusted_script);
    let allowed = call_method(
        tc,
        ops,
        "op_csp_eval_check",
        &[w_v.into(), t_v.into(), s_v.into()],
    )
    .is_none_or(|v| v.boolean_value(tc));
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    flush_csp_violations_inner(tc, global, None, 0, 0, true);
    allowed
}

pub(crate) fn check_element_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    kind: &str,
    url: &str,
    nonce_or_sample: &str,
) -> bool {
    check_element_csp_target(scope, global, kind, url, nonce_or_sample, None)
}

pub(crate) fn check_element_csp_target(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    kind: &str,
    url: &str,
    nonce_or_sample: &str,
    target_override: Option<Local<'_, v8::Object>>,
) -> bool {
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return true;
    };
    if !doc_has_csp_fast(scope, ops) {
        return true;
    }
    let sv = if nonce_or_sample.starts_with('\0') {
        let framed = format_callsite_sample(scope, nonce_or_sample);
        v8_str(scope, &framed)
    } else {
        v8_str(scope, nonce_or_sample)
    };
    let kv = v8_str(scope, kind);
    let uv = v8_str(scope, url);
    let allowed = call_method(
        scope,
        ops,
        "op_csp_check_element",
        &[kv.into(), uv.into(), sv.into()],
    )
    .is_none_or(|v| v.boolean_value(scope));
    flush_csp_violations_inner(scope, global, target_override, 0, 0, true);
    allowed
}

// ---- Raw V8 callbacks ----

webidl_cb!(fn cb_report_body_to_json(scope, args, mut rv) {
    let this = args.this();
    if get_priv(scope, this, PRIV_REPORT_BODY_BRAND).is_none() {
        illegal_invocation(scope);
        return;
    }
    if let Some(vals) = get_priv(scope, this, PRIV_CSP_BODY).and_then(as_arr) {
        rv.set(body_array_to_plain_obj(scope, vals).into());
    } else if let Some(vals) = get_priv(scope, this, PRIV_IV_BODY).and_then(as_arr) {
        rv.set(extra::iv_array_to_plain_obj(scope, vals).into());
    } else {
        rv.set(v8::Object::new(scope).into());
    }
});

webidl_cb!(fn cb_csp_body_getter(scope, args, mut rv) {
    let Some(vals) = get_priv(scope, args.this(), PRIV_CSP_BODY).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    rv_opt(&mut rv, vals.get_index(scope, args.data().uint32_value(scope).unwrap_or(0)));
});

webidl_cb!(fn cb_csp_body_to_json(scope, args, mut rv) {
    let Some(vals) = get_priv(scope, args.this(), PRIV_CSP_BODY).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    rv.set(body_array_to_plain_obj(scope, vals).into());
});

webidl_cb!(pub(crate) fn cb_report_to_json(scope, args, mut rv) {
    let this = args.this();
    let out = v8::Object::new(scope);
    for k in ["type", "url"] {
        if let Some(v) = get_prop(scope, this, k) {
            set_prop(scope, out, k, v);
        }
    }
    if let Some(b) = get_prop(scope, this, "body") {
        let bv = as_obj(b)
            .and_then(|bo| call_method(scope, bo, "toJSON", &[]))
            .unwrap_or(b);
        set_prop(scope, out, "body", bv);
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_ro_ctor(scope, args, mut rv) {
    let ctx = "Failed to construct 'ReportingObserver'";
    if !args.is_construct_call() {
        fail(
            scope,
            "Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
            Some(ctx),
        );
        return;
    }
    if args.length() < 1 {
        fail(scope, "1 argument required, but only 0 present.", Some(ctx));
        return;
    }
    let Some(cb_fn) = as_fn(args.get(0)) else {
        fail(scope, "parameter 1 is not of type 'Function'.", Some(ctx));
        return;
    };
    let opts = args.get(1);
    let mut types_val: Local<v8::Value> = v8::null(scope).into();
    let mut buffered = false;
    if !opts.is_undefined() && !opts.is_null() {
        let Some(opts_obj) = as_obj(opts) else {
            fail(
                scope,
                "The provided value is not of type 'ReportingObserverOptions'.",
                Some(ctx),
            );
            return;
        };
        if let Some(tv) = get_prop(scope, opts_obj, "types").filter(|v| !v.is_undefined()) {
            let arr = v8::Array::new(scope, 0);
            let mut count = 0u32;
            if let Some(ta) = as_arr(tv) {
                for i in 0..ta.length() {
                    if let Some(item) = ta.get_index(scope, i).and_then(|v| v.to_string(scope)) {
                        arr.set_index(scope, count, item.into());
                        count += 1;
                    }
                }
            }
            if count > 0 {
                types_val = arr.into();
            }
        }
        if let Some(bv) = get_prop(scope, opts_obj, "buffered") {
            buffered = bv.boolean_value(scope);
        }
    }
    let this = args.this();
    let rec = v8::Array::new(scope, 7);
    let bf = v8::Boolean::new(scope, false);
    let bbuf = v8::Boolean::new(scope, buffered);
    let q = v8::Array::new(scope, 0);
    rec.set_index(scope, 0, cb_fn.into());
    rec.set_index(scope, 1, types_val);
    rec.set_index(scope, 2, bbuf.into());
    rec.set_index(scope, 3, q.into());
    rec.set_index(scope, 4, bf.into());
    rec.set_index(scope, 5, bf.into());
    rec.set_index(scope, 6, bf.into());
    set_priv(scope, this, PRIV_RO_STATE, rec.into());
    rv.set(this.into());
});

webidl_cb!(fn cb_ro_observe(scope, args) {
    let this = args.this();
    let Some(rec) = get_priv(scope, this, PRIV_RO_STATE).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let state = get_realm_reporting(scope, global);
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 4, tv.into());
    if let Some(obs_list) = idx_arr(scope, state, 0) {
        let present = (0..obs_list.length()).any(|i| {
            obs_list
                .get_index(scope, i)
                .is_some_and(|x| x.strict_equals(this.into()))
        });
        if !present {
            let len = obs_list.length();
            obs_list.set_index(scope, len, this.into());
        }
    }
    let buffered = idx_bool(scope, rec, 2);
    let replayed = idx_bool(scope, rec, 6);
    if buffered && !replayed {
        rec.set_index(scope, 6, tv.into());
        if let (Some(buf), Some(q)) = (idx_arr(scope, state, 1), idx_arr(scope, rec, 3)) {
            let mut added = false;
            for i in 0..buf.length() {
                if let Some(rep) = idx_obj(scope, buf, i) {
                    let ty = str_prop(scope, rep, "type");
                    if observer_wants_type(scope, rec, &ty) {
                        let ql = q.length();
                        q.set_index(scope, ql, rep.into());
                        added = true;
                    }
                }
            }
            if added {
                schedule_observer_delivery(scope, global, this, rec);
            }
        }
    }
});

webidl_cb!(fn cb_ro_disconnect(scope, args) {
    let this = args.this();
    let Some(rec) = get_priv(scope, this, PRIV_RO_STATE).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let fv = v8::Boolean::new(scope, false);
    rec.set_index(scope, 4, fv.into());
    let global = scope.get_current_context().global(scope);
    let state = get_realm_reporting(scope, global);
    if let Some(obs_list) = idx_arr(scope, state, 0) {
        for i in 0..obs_list.length() {
            if obs_list
                .get_index(scope, i)
                .is_some_and(|x| x.strict_equals(this.into()))
            {
                let idx_v = v8::Integer::new_from_unsigned(scope, i);
                let one_v = v8::Integer::new(scope, 1);
                let _ = call_method(
                    scope,
                    obs_list.into(),
                    "splice",
                    &[idx_v.into(), one_v.into()],
                );
                break;
            }
        }
    }
});

webidl_cb!(fn cb_ro_take_records(scope, args, mut rv) {
    let Some(rec) = get_priv(scope, args.this(), PRIV_RO_STATE).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let out = idx_arr(scope, rec, 3).unwrap_or_else(|| v8::Array::new(scope, 0));
    let empty = v8::Array::new(scope, 0);
    rec.set_index(scope, 3, empty.into());
    rv.set(out.into());
});

webidl_cb!(fn cb_ro_deliver_microtask(scope, args) -> Option<()> {
    let obs = as_obj(args.data())?;
    let rec = get_priv(scope, obs, PRIV_RO_STATE).and_then(as_arr)?;
    let fv = v8::Boolean::new(scope, false);
    rec.set_index(scope, 5, fv.into());
    if !idx_bool(scope, rec, 4) {
        return None;
    }
    let q = idx_arr(scope, rec, 3).filter(|q| q.length() > 0)?;
    let empty = v8::Array::new(scope, 0);
    rec.set_index(scope, 3, empty.into());
    let cb_fn = idx_fn(scope, rec, 0)?;
    v8::tc_scope!(let tc, scope);
    let _ = cb_fn.call(tc, obs.into(), &[q.into(), obs.into()]);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
});

webidl_cb!(fn cb_spv_dispatch_microtask(scope, global, args) -> Option<()> {
    let (v, explicit_target) = if let Some(pair) = as_arr(args.data()) {
        let vo = idx_obj(scope, pair, 0)?;
        let tgt = idx_obj(scope, pair, 1);
        (vo, tgt)
    } else {
        let vo = as_obj(args.data())?;
        (vo, None)
    };
    v8::tc_scope!(let tc, scope);
    let ctor = prop_fn(tc, global, "SecurityPolicyViolationEvent")?;
    let init = v8::Object::new(tc);
    let tv = v8::Boolean::new(tc, true);
    set_prop(tc, init, "bubbles", tv.into());
    set_prop(tc, init, "composed", tv.into());
    for field in [
        "documentURI",
        "referrer",
        "blockedURI",
        "violatedDirective",
        "effectiveDirective",
        "originalPolicy",
        "disposition",
        "sourceFile",
        "statusCode",
        "lineNumber",
        "columnNumber",
        "sample",
    ] {
        if let Some(fv) = get_prop(tc, v, field) {
            set_prop(tc, init, field, fv);
        }
    }
    let ty_v = v8_str(tc, "securitypolicyviolation");
    if let Some(ev) = ctor.new_instance(tc, &[ty_v.into(), init.into()]) {
        for f in ["urlHash", "evalHash"] {
            let s = str_prop(tc, v, f);
            let sv = v8_str(tc, &s);
            let fk = v8_str(tc, f);
            let _ = ev.define_own_property(tc, fk.into(), sv.into(), PropertyAttribute::READ_ONLY);
        }
        if let Some(st) = crate::native::event::state_of(tc, ev) {
            let tr = v8::Boolean::new(tc, true);
            st.set_index(tc, crate::native::event::S_TRUSTED, tr.into());
        }
        let target = extra::resolve_connected_spv_target(tc, global, explicit_target);
        let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
});

webidl_cb!(fn cb_flush_csp_violations(scope, global, args) {
    let target_override = if args.length() >= 1 {
        extra::resolve_spv_target_arg(scope, global, args.get(0))
    } else {
        None
    };
    let line_ov = (args.length() >= 2)
        .then(|| args.get(1).uint32_value(scope))
        .flatten()
        .unwrap_or(0);
    let col_ov = (args.length() >= 3)
        .then(|| args.get(2).uint32_value(scope))
        .flatten()
        .unwrap_or(0);
    flush_csp_violations_ex(scope, global, target_override, line_ov, col_ov);
});

webidl_cb!(fn cb_check_element_csp(scope, global, args, mut rv) {
    let kind = args.get(0).to_rust_string_lossy(scope);
    let url = if args.get(1).is_null_or_undefined() {
        String::new()
    } else {
        args.get(1).to_rust_string_lossy(scope)
    };
    let extra = if args.get(2).is_null_or_undefined() {
        String::new()
    } else {
        args.get(2).to_rust_string_lossy(scope)
    };
    if kind == "img" && extra::consume_prechecked_img_csp(scope, global, &url) {
        rv.set_bool(true);
        return;
    }
    rv.set_bool(check_element_csp(scope, global, &kind, &url, &extra));
});

webidl_cb!(fn cb_csp_load_iframe_src(scope, global, args) -> Option<()> {
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let el_val = args.get(0);
    let raw_url = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let trimmed = raw_url.trim();
    let low = trimmed.to_ascii_lowercase();
    let is_local = trimmed.is_empty()
        || low == "about:blank"
        || low == "about:srcdoc"
        || low.starts_with("blob:")
        || low.starts_with("data:");
    let is_same_doc_hash = extra::is_same_doc_fragment_nav(scope, global, el_val, trimmed);
    let frame_allowed = if is_same_doc_hash
        || trimmed.is_empty()
        || low == "about:blank"
        || low == "about:srcdoc"
        || low.starts_with("javascript:")
    {
        true
    } else if let Some(od) = as_obj(el_val)
        .and_then(|el| prop_obj(scope, el, "ownerDocument"))
        .filter(|d| prop_obj(scope, *d, "_iframeEl").is_some())
    {
        extra::check_iframe_subresource_csp(
            scope,
            global,
            od,
            as_obj(el_val),
            "frame",
            trimmed,
        )
    } else {
        check_element_csp(scope, global, "frame", trimmed, "")
    };
    if !frame_allowed {
        if let Some(el) = as_obj(el_val) {
            let tv = v8::Boolean::new(scope, true);
            crate::webidl::html::htmlelem_core::def_own_hidden(
                scope,
                el,
                "_iframeBlocked",
                tv.into(),
            );
            if let Some(cb) = mk_runtime_fn(scope, cb_iframe_blocked_load, el.into(), 0) {
                let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
            }
        }
        return None;
    }
    if let Some(el) = as_obj(el_val) {
        record_pending_iframe_csp(scope, global, el, trimmed);
    }
    let _ = orig.call(
        scope,
        global.into(),
        &[args.get(0), args.get(1), args.get(2)],
    );
    if is_local
        && let Some(el) = as_obj(el_val)
            && let Some(ser) = prop_obj(scope, global, "_OPS")
                .and_then(|ops| call_method(scope, ops, "op_csp_get_serialized", &[]))
                .and_then(as_obj)
                .and_then(|obj| get_prop(scope, obj, "csp"))
                .filter(|v| v.is_string() && !v.to_rust_string_lossy(scope).is_empty())
            {
                let k = v8_str(scope, "__diting_inheritedCsp");
                for sub in ["_iframeWin", "_iframeDoc"] {
                    if let Some(o) = prop_obj(scope, el, sub) {
                        let _ = o.define_own_property(
                            scope,
                            k.into(),
                            ser,
                            PropertyAttribute::DONT_ENUM,
                        );
                    }
                }
            }
});

webidl_cb!(fn cb_iframe_blocked_load(scope, args) -> Option<()> {
    let el = as_obj(args.data())?;
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    if let Some(ev_ctor) = prop_fn(tc, global, "Event") {
        let lv = v8_str(tc, "load");
        if let Some(ev) = ev_ctor.new_instance(tc, &[lv.into()]) {
            let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
});

// ---- Snapshot installation ----

fn build_iface_pair<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    ctor_cb: RawCb,
    len: i32,
    parent: Option<(Local<'_, v8::Object>, Local<'_, v8::Object>)>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let ns = v8_str(scope, name);
    let tmpl = v8::FunctionTemplate::builder_raw(ctor_cb)
        .length(len)
        .build(scope);
    tmpl.set_class_name(ns);
    tmpl.read_only_prototype();
    let ctor_fn = tmpl.get_function(scope)?;
    ctor_fn.set_name(ns);
    let ctor_obj: Local<v8::Object> = ctor_fn.into();
    let pk = v8_str(scope, "prototype");
    let proto = ctor_obj.get(scope, pk.into()).and_then(as_obj)?;
    if let Some((pc, pp)) = parent {
        let _ = ctor_obj.set_prototype(scope, pc.into());
        let _ = proto.set_prototype(scope, pp.into());
    }
    let tag_sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
    let _ = proto.define_own_property(
        scope,
        tag_sym,
        ns.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    let _ = global.define_own_property(
        scope,
        ns.into(),
        ctor_obj.into(),
        PropertyAttribute::DONT_ENUM,
    );
    Some((ctor_obj, proto))
}

fn install_reporting_interfaces(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let tv = v8::Boolean::new(scope, true);
    priv_set(scope, global, b"diting#g:reportingInstalled", tv.into());
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some((rb_ctor, rb_proto)) = build_iface_pair(
        scope,
        global,
        "ReportBody",
        crate::webidl::core::dispatch::cb_illegal_ctor,
        0,
        None,
    ) else {
        return;
    };
    if let Some(tj) = make_native_fn(scope, cb_report_body_to_json, "toJSON", 0, None) {
        let tk = v8_str(scope, "toJSON");
        let _ = rb_proto.define_own_property(scope, tk.into(), tj.into(), PropertyAttribute::NONE);
    }
    if let Some(iv_ctor) = prop_obj(scope, global, "IntegrityViolationReportBody") {
        let _ = iv_ctor.set_prototype(scope, rb_ctor.into());
        let pk = v8_str(scope, "prototype");
        if let Some(iv_proto) = iv_ctor.get(scope, pk.into()).and_then(as_obj) {
            let _ = iv_proto.set_prototype(scope, rb_proto.into());
            extra::install_iv_body_proto(scope, &h, iv_proto);
        }
    }
    if let Some((_, cb_proto)) = build_iface_pair(
        scope,
        global,
        "CSPViolationReportBody",
        crate::webidl::core::dispatch::cb_illegal_ctor,
        0,
        Some((rb_ctor, rb_proto)),
    ) {
        for (idx, field) in CSP_BODY_FIELDS.iter().enumerate() {
            let idx_v: Local<v8::Value> = v8::Integer::new(scope, idx as i32).into();
            if let Some(gf) = make_native_fn(
                scope,
                cb_csp_body_getter,
                &format!("get {field}"),
                0,
                Some(idx_v),
            ) {
                let fk: Local<Name> = v8_str(scope, field).into();
                define_accessor(scope, &h, cb_proto, fk, Some(gf), None, true, true);
            }
        }
        if let Some(tj) = make_native_fn(scope, cb_csp_body_to_json, "toJSON", 0, None) {
            let tk = v8_str(scope, "toJSON");
            let _ =
                cb_proto.define_own_property(scope, tk.into(), tj.into(), PropertyAttribute::NONE);
        }
    }
    if let Some((_, ro_proto)) =
        build_iface_pair(scope, global, "ReportingObserver", cb_ro_ctor, 1, None)
    {
        for (mname, mcb) in [
            ("disconnect", cb_ro_disconnect as RawCb),
            ("observe", cb_ro_observe as RawCb),
            ("takeRecords", cb_ro_take_records as RawCb),
        ] {
            if let Some(mf) = make_native_fn(scope, mcb, mname, 0, None) {
                let mk = v8_str(scope, mname);
                let _ = ro_proto.define_own_property(
                    scope,
                    mk.into(),
                    mf.into(),
                    PropertyAttribute::NONE,
                );
            }
        }
    }
}

pub use extra::install_wasm_compile_streaming;
pub(crate) use extra::{
    ensure_ops_fetch_hooked, record_inserted_subresource_meta, record_pending_iframe_csp,
};

pub(crate) fn install_reporting_interfaces_if_missing(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if !crate::webidl::core::v8_util::priv_has(scope, global, b"diting#g:reportingInstalled") {
        install_reporting_interfaces(scope, global);
    }
}

pub fn install_csp_report(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    install_reporting_interfaces(scope, global);
    install_wasm_compile_streaming(scope, global);
    for (priv_key, name, cb, len) in [
        (
            b"diting#g:flushCspViolations" as &[u8],
            "flushCspViolations",
            cb_flush_csp_violations as RawCb,
            0,
        ),
        (
            b"diting#g:checkElementCsp" as &[u8],
            "checkElementCsp",
            cb_check_element_csp as RawCb,
            3,
        ),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, None) {
            priv_set(scope, global, priv_key, f.into());
        }
    }
    if let Some(f) = make_native_fn(
        scope,
        extra::cb_push_integrity_report,
        "pushIntegrityReport",
        4,
        None,
    ) {
        priv_set(scope, global, b"diting#g:pushIntegrityReport", f.into());
    }
    if let Some(orig) =
        priv_get(scope, global, b"diting#g:loadIframeSrc").filter(|v| v.is_function())
    {
        let slot = alloc_patch_slot(scope, global, orig);
        if let Some(w) = make_native_fn(
            scope,
            cb_csp_load_iframe_src,
            "_loadIframeSrc",
            3,
            Some(slot),
        ) {
            priv_set(scope, global, b"diting#g:loadIframeSrc", w.into());
        }
    }
    extra::install_csp_extra_wrappers(scope, global);
    extra::sync_reporting_frame_globals(scope, global);
}

/// True when the active JS execution originated from a cross-origin or
/// opaque-sandboxed child iframe — either synchronously (`xo_child_depth`),
/// inside a child microtask (`entered_or_microtask_context`), under a child
/// incumbent window, or with any XO child script frame on the JS call stack.
pub(super) fn is_caller_in_xo_child(
    scope: &mut v8::PinScope<'_, '_>,
    cur_global: Local<'_, v8::Object>,
) -> bool {
    if crate::realm_state::is_in_xo_child(scope) {
        return true;
    }
    let entered_global = scope.get_entered_or_microtask_context().global(scope);
    if crate::webidl::iframe::iframe_context::is_global_xo_or_sb(scope, entered_global) {
        return true;
    }
    if let Some(inc) = crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, cur_global)
        && crate::webidl::iframe::iframe_context::is_win_xo_or_sb(scope, inc)
    {
        return true;
    }
    if let Some(rw) = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, cur_global)
        && crate::webidl::iframe::iframe_context::is_win_xo_or_sb(scope, rw)
    {
        return true;
    }
    if crate::realm_state::has_xo_child_script_ids(scope)
        && let Some(trace) = v8::StackTrace::current_stack_trace(scope, 32)
    {
        let count = trace.get_frame_count().min(32);
        for i in 0..count {
            if let Some(frame) = trace.get_frame(scope, i)
                && let Ok(sid) = i32::try_from(frame.get_script_id())
                && crate::realm_state::is_xo_child_script_id(scope, sid)
            {
                return true;
            }
        }
    }
    false
}
