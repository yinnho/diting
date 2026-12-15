//! CSP3 violation reporting engine, `ReportBody`, `CSPViolationReportBody`,
//! `ReportingObserver`, `report-uri` / `report-to` delivery, V8 eval/WASM gates,
//! iframe `frame-src` wrapper, and `WebAssembly.{compileStreaming,instantiateStreaming}`.
//!
//! Exposes two cross-coder global helpers (auto-hidden from `surface_snapshot`):
//! - `globalThis.__diting_flushCspViolations()`
//! - `globalThis.__diting_checkElementCsp(kind, url, nonceOrSample)`

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{fail, illegal_constructor, illegal_invocation, throw_type_error};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, RawCb,
};
pub(crate) use super::trusted_types_d2::format_callsite_sample;
use super::worker_d1m::call_method;
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

const PRIV_CSP_BODY: &str = "diting:csp_report_body";
const PRIV_REPORT_BODY_BRAND: &str = "diting:report_body_brand";
const PRIV_RO_STATE: &str = "diting:reporting_observer_state";
const PRIV_REALM_REPORTING: &str = "diting:realm_reporting";
const MAX_BUFFERED_REPORTS: u32 = 100;

const CSP_BODY_FIELDS: [&str; 11] = [
    "documentURL",
    "referrer",
    "blockedURL",
    "effectiveDirective",
    "originalPolicy",
    "sourceFile",
    "sample",
    "disposition",
    "statusCode",
    "lineNumber",
    "columnNumber",
];

pub(crate) fn csp_report_d2_external_refs() -> [RawCb; 17] {
    [
        cb_illegal_ctor_csp,
        cb_report_body_to_json,
        cb_csp_body_getter,
        cb_csp_body_to_json,
        cb_report_to_json,
        cb_ro_ctor,
        cb_ro_disconnect,
        cb_ro_observe,
        cb_ro_take_records,
        cb_ro_deliver_microtask,
        cb_spv_dispatch_microtask,
        cb_flush_csp_violations,
        cb_check_element_csp,
        cb_csp_load_iframe_src,
        cb_iframe_blocked_load,
        cb_wasm_streaming_entry,
        cb_noop_catch,
    ]
}

fn priv_key<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
}

fn get_priv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let pk = priv_key(scope, name);
    (obj.has_private(scope, pk) == Some(true))
        .then(|| obj.get_private(scope, pk))
        .flatten()
}

fn set_priv(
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
    if let Some(arr) = get_priv(scope, global, PRIV_REALM_REPORTING)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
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
    get_prop(scope, obj, key)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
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
        v8_str(scope, &doc_uri).into(),
        v8_str(scope, &referrer).into(),
        str_or_null(scope, &blocked),
        v8_str(scope, &eff_dir).into(),
        v8_str(scope, &orig_pol).into(),
        str_or_null(scope, &src_file),
        v8_str(scope, &sample).into(),
        v8_str(scope, disp_s).into(),
        v8::Integer::new_from_unsigned(scope, status).into(),
        if line == 0 && src_file.is_empty() {
            v8::null(scope).into()
        } else {
            v8::Number::new(scope, f64::from(line)).into()
        },
        if col == 0 && src_file.is_empty() {
            v8::null(scope).into()
        } else {
            v8::Number::new(scope, f64::from(col)).into()
        },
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
    global: Local<'_, v8::Object>,
    v: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let vals = build_csp_body_values(scope, v);
    let body = if let Some(proto) = get_prop(scope, global, "CSPViolationReportBody")
        .and_then(|c| Local::<v8::Object>::try_from(c).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        v8::Object::with_prototype_and_properties(scope, proto, &[], &[])
    } else {
        v8::Object::new(scope)
    };
    set_priv(scope, body, PRIV_CSP_BODY, vals.into());
    let tv = v8::Boolean::new(scope, true);
    set_priv(scope, body, PRIV_REPORT_BODY_BRAND, tv.into());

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
    let Ok(types) = Local::<v8::Array>::try_from(types_v) else {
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
    if rec
        .get_index(scope, 5)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 5, tv.into());
    let obs_v: Local<v8::Value> = Local::new(scope, obs).into();
    if let Some(cb) = mk_runtime_fn(scope, cb_ro_deliver_microtask, obs_v, 0) {
        let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
    }
}

pub(crate) fn push_csp_report_to_observers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'_, v8::Object>,
) {
    let report = make_csp_report_object(scope, global, v);
    let state = get_realm_reporting(scope, global);
    if let Some(buf) = state
        .get_index(scope, 1)
        .and_then(|x| Local::<v8::Array>::try_from(x).ok())
    {
        if buf.length() >= MAX_BUFFERED_REPORTS {
            let _ = call_method(scope, buf.into(), "shift", &[]);
        }
        let len = buf.length();
        buf.set_index(scope, len, report.into());
    }
    let Some(observers) = state
        .get_index(scope, 0)
        .and_then(|x| Local::<v8::Array>::try_from(x).ok())
    else {
        return;
    };
    for i in 0..observers.length() {
        let Some(obs) = observers
            .get_index(scope, i)
            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
        else {
            continue;
        };
        let Some(rec) =
            get_priv(scope, obs, PRIV_RO_STATE).and_then(|x| Local::<v8::Array>::try_from(x).ok())
        else {
            continue;
        };
        if !rec
            .get_index(scope, 4)
            .is_some_and(|x| x.boolean_value(scope))
            || !observer_wants_type(scope, rec, "csp-violation")
        {
            continue;
        }
        if let Some(q) = rec
            .get_index(scope, 3)
            .and_then(|x| Local::<v8::Array>::try_from(x).ok())
        {
            let qlen = q.length();
            q.set_index(scope, qlen, report.into());
            schedule_observer_delivery(scope, global, obs, rec);
        }
    }
}

/// Resolve a `report-to` endpoint from `Reporting-Endpoints` (RFC 8941) or
/// legacy `Report-To` JSON headers (parsed via V8's built-in JSON parser).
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
    let resolve = |raw: &str| -> Option<String> {
        let u = url::Url::parse(raw)
            .or_else(|_| url::Url::parse(base_url).and_then(|b| b.join(raw)))
            .ok()?;
        matches!(u.scheme(), "http" | "https").then(|| u.to_string())
    };
    for part in reporting_endpoints.split(',') {
        if let Some((k, rest)) = part.trim().split_once('=') {
            if k.trim() == ep_name {
                if let Some(after_q) = rest.trim().strip_prefix('"') {
                    if let Some(end_q) = after_q.find('"') {
                        if let Some(u) = resolve(&after_q[..end_q]) {
                            return Some(u);
                        }
                    }
                }
            }
        }
    }
    if !report_to_hdr.trim().is_empty() {
        v8::tc_scope!(let tc, scope);
        let wrapped = format!("[{report_to_hdr}]");
        let parsed = v8::String::new(tc, &wrapped)
            .and_then(|s| v8::json::parse(tc, s))
            .and_then(|v| Local::<v8::Array>::try_from(v).ok());
        if let Some(groups) = parsed {
            for i in 0..groups.length() {
                let Some(grp) = groups
                    .get_index(tc, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                if str_prop(tc, grp, "group") != ep_name {
                    continue;
                }
                if let Some(url_s) = get_prop(tc, grp, "endpoints")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .and_then(|a| a.get_index(tc, 0))
                    .and_then(|e| Local::<v8::Object>::try_from(e).ok())
                    .map(|e| str_prop(tc, e, "url"))
                    .filter(|s| !s.is_empty())
                {
                    if let Some(u) = resolve(&url_s) {
                        return Some(u);
                    }
                }
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    None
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
            tc.reset();
        }
        return;
    };
    let Some(fetch_fn) =
        get_prop(tc, global, "fetch").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let init = v8::Object::new(tc);
    let m_v = v8_str(tc, "POST");
    let creds_v = v8_str(tc, "same-origin");
    let hdrs = v8::Object::new(tc);
    let ct_v = v8_str(tc, content_type);
    set_prop(tc, hdrs, "Content-Type", ct_v.into());
    set_prop(tc, init, "method", m_v.into());
    set_prop(tc, init, "credentials", creds_v.into());
    set_prop(tc, init, "headers", hdrs.into());
    set_prop(tc, init, "body", body_s.into());
    super::v8_util::set_priv_bool(tc, init, super::v8_util::PRIV_FETCH_SKIP_DOC_CSP, true);

    let prev_hint = get_prop(tc, global, "_initiatorHint").unwrap_or_else(|| v8::null(tc).into());
    let skip_v = v8_str(tc, "__skip__");
    set_prop(tc, global, "_initiatorHint", skip_v.into());
    let u_v = v8_str(tc, endpoint_url);
    if let Some(p) = fetch_fn
        .call(tc, global.into(), &[u_v.into(), init.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let undef: Local<v8::Value> = v8::undefined(tc).into();
        if let Some(noop) = mk_runtime_fn(tc, cb_noop_catch, undef, 0) {
            let _ = call_method(tc, p, "catch", &[noop.into()]);
        }
    }
    set_prop(tc, global, "_initiatorHint", prev_hint);
    if tc.has_caught() {
        tc.reset();
    }
}

fn deliver_network_reports(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'_, v8::Object>,
) {
    let doc_uri = str_prop(scope, v, "documentURI");
    let report_to = str_prop(scope, v, "reportTo");
    let rep_ep = str_prop(scope, v, "reportingEndpoints");
    let rep_to_hdr = str_prop(scope, v, "reportToHeader");

    // CSP3 §5.3.2: matching `report-to` endpoint supersedes `report-uri`.
    if let Some(ep_url) =
        resolve_report_to_endpoint(scope, &report_to, &rep_ep, &rep_to_hdr, &doc_uri)
    {
        let ua = get_prop(scope, global, "navigator")
            .and_then(|n| Local::<v8::Object>::try_from(n).ok())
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

    let Some(uris) = get_prop(scope, v, "reportUris")
        .and_then(|x| Local::<v8::Array>::try_from(x).ok())
        .filter(|a| a.length() > 0)
    else {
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
        let sv = v8_str(scope, &prop_s);
        set_prop(scope, inner, dst, sv.into());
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
    let wrapper = v8::Object::new(scope);
    set_prop(scope, wrapper, "csp-report", inner.into());
    let base = url::Url::parse(&doc_uri).ok();
    for i in 0..uris.length() {
        let Some(raw) = uris
            .get_index(scope, i)
            .filter(|x| x.is_string())
            .map(|x| x.to_rust_string_lossy(scope))
        else {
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
    v8::tc_scope!(let tc, scope);
    let Some(ops) =
        get_prop(tc, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(raw_v) = call_method(tc, ops, "op_csp_take_violations", &[]) else {
        if tc.has_caught() {
            tc.reset();
        }
        return;
    };
    let raw_s = raw_v.to_rust_string_lossy(tc);
    if raw_s.is_empty() {
        return;
    }
    let Some(parsed) = v8::String::new(tc, &raw_s)
        .and_then(|s| v8::json::parse(tc, s))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        if tc.has_caught() {
            tc.reset();
        }
        return;
    };
    let spv_target = target_override
        .or_else(|| {
            get_prop(tc, global, "document").and_then(|d| Local::<v8::Object>::try_from(d).ok())
        })
        .or_else(|| {
            get_prop(tc, global, "self").and_then(|s| Local::<v8::Object>::try_from(s).ok())
        })
        .unwrap_or(global);
    for i in 0..parsed.length() {
        let Some(v) = parsed
            .get_index(tc, i)
            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
        else {
            continue;
        };
        push_csp_report_to_observers(tc, global, v);
        let pair = v8::Array::new(tc, 2);
        pair.set_index(tc, 0, v.into());
        pair.set_index(tc, 1, spv_target.into());
        if let Some(cb) = mk_runtime_fn(tc, cb_spv_dispatch_microtask, pair.into(), 0) {
            let _ = call_global(tc, global, "queueMicrotask", &[cb.into()]);
        }
        deliver_network_reports(tc, global, v);
    }
    if tc.has_caught() {
        tc.reset();
    }
}

pub(crate) fn check_eval_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    is_wasm: bool,
    is_trusted_script: bool,
    sample: &str,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let Some(ops) =
        get_prop(tc, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return true;
    };
    let framed = format_callsite_sample(tc, sample);
    let w_v = v8::Boolean::new(tc, is_wasm);
    let t_v = v8::Boolean::new(tc, is_trusted_script);
    let s_v = v8_str(tc, &framed);
    let allowed = call_method(
        tc,
        ops,
        "op_csp_eval_check",
        &[w_v.into(), t_v.into(), s_v.into()],
    )
    .is_none_or(|v| v.boolean_value(tc));
    if tc.has_caught() {
        tc.reset();
    }
    flush_csp_violations(tc, global);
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
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return true;
    };
    let framed = format_callsite_sample(scope, nonce_or_sample);
    let kv = v8_str(scope, kind);
    let uv = v8_str(scope, url);
    let sv = v8_str(scope, &framed);
    let allowed = call_method(
        scope,
        ops,
        "op_csp_check_element",
        &[kv.into(), uv.into(), sv.into()],
    )
    .is_none_or(|v| v.boolean_value(scope));
    flush_csp_violations_with_target(scope, global, target_override);
    allowed
}

// ---- Raw V8 callbacks ----

unsafe extern "C" fn cb_illegal_ctor_csp(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    illegal_constructor(scope);
}

unsafe extern "C" fn cb_report_body_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if get_priv(scope, this, PRIV_REPORT_BODY_BRAND).is_none() {
        illegal_invocation(scope);
        return;
    }
    if let Some(vals) =
        get_priv(scope, this, PRIV_CSP_BODY).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        rv.set(body_array_to_plain_obj(scope, vals).into());
    } else {
        rv.set(v8::Object::new(scope).into());
    }
}

unsafe extern "C" fn cb_csp_body_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(vals) = get_priv(scope, args.this(), PRIV_CSP_BODY)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    if let Some(v) = vals.get_index(scope, args.data().uint32_value(scope).unwrap_or(0)) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_csp_body_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(vals) = get_priv(scope, args.this(), PRIV_CSP_BODY)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    rv.set(body_array_to_plain_obj(scope, vals).into());
}

unsafe extern "C" fn cb_report_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let out = v8::Object::new(scope);
    for k in ["type", "url"] {
        if let Some(v) = get_prop(scope, this, k) {
            set_prop(scope, out, k, v);
        }
    }
    if let Some(b) = get_prop(scope, this, "body") {
        let bv = Local::<v8::Object>::try_from(b)
            .ok()
            .and_then(|bo| call_method(scope, bo, "toJSON", &[]))
            .unwrap_or(b);
        set_prop(scope, out, "body", bv);
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_ro_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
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
    let Ok(cb_fn) = Local::<v8::Function>::try_from(args.get(0)) else {
        fail(scope, "parameter 1 is not of type 'Function'.", Some(ctx));
        return;
    };
    let opts = args.get(1);
    let mut types_val: Local<v8::Value> = v8::null(scope).into();
    let mut buffered = false;
    if !opts.is_undefined() && !opts.is_null() {
        let Ok(opts_obj) = Local::<v8::Object>::try_from(opts) else {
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
            if let Ok(ta) = Local::<v8::Array>::try_from(tv) {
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
}

unsafe extern "C" fn cb_ro_observe(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(rec) =
        get_priv(scope, this, PRIV_RO_STATE).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let state = get_realm_reporting(scope, global);
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 4, tv.into());
    if let Some(obs_list) = state
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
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
    let buffered = rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    let replayed = rec
        .get_index(scope, 6)
        .is_some_and(|v| v.boolean_value(scope));
    if buffered && !replayed {
        rec.set_index(scope, 6, tv.into());
        if let (Some(buf), Some(q)) = (
            state
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
            rec.get_index(scope, 3)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        ) {
            let mut added = false;
            for i in 0..buf.length() {
                if let Some(rep) = buf
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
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
}

unsafe extern "C" fn cb_ro_disconnect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(rec) =
        get_priv(scope, this, PRIV_RO_STATE).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let fv = v8::Boolean::new(scope, false);
    rec.set_index(scope, 4, fv.into());
    let global = scope.get_current_context().global(scope);
    let state = get_realm_reporting(scope, global);
    if let Some(obs_list) = state
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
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
}

unsafe extern "C" fn cb_ro_take_records(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(rec) = get_priv(scope, args.this(), PRIV_RO_STATE)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let out = rec
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| v8::Array::new(scope, 0));
    let empty = v8::Array::new(scope, 0);
    rec.set_index(scope, 3, empty.into());
    rv.set(out.into());
}

unsafe extern "C" fn cb_ro_deliver_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(obs) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let Some(rec) =
        get_priv(scope, obs, PRIV_RO_STATE).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let fv = v8::Boolean::new(scope, false);
    rec.set_index(scope, 5, fv.into());
    if !rec
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let Some(q) = rec
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .filter(|q| q.length() > 0)
    else {
        return;
    };
    let empty = v8::Array::new(scope, 0);
    rec.set_index(scope, 3, empty.into());
    let Some(cb_fn) = rec
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    v8::tc_scope!(let tc, scope);
    let _ = cb_fn.call(tc, obs.into(), &[q.into(), obs.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_spv_dispatch_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (v, explicit_target) = if let Ok(pair) = Local::<v8::Array>::try_from(args.data()) {
        let Some(vo) = pair
            .get_index(scope, 0)
            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
        else {
            return;
        };
        let tgt = pair
            .get_index(scope, 1)
            .and_then(|x| Local::<v8::Object>::try_from(x).ok());
        (vo, tgt)
    } else if let Ok(vo) = Local::<v8::Object>::try_from(args.data()) {
        (vo, None)
    } else {
        return;
    };
    v8::tc_scope!(let tc, scope);
    let Some(ctor) = get_prop(tc, global, "SecurityPolicyViolationEvent")
        .and_then(|x| Local::<v8::Function>::try_from(x).ok())
    else {
        return;
    };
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
        let target = explicit_target
            .or_else(|| {
                get_prop(tc, global, "document").and_then(|d| Local::<v8::Object>::try_from(d).ok())
            })
            .unwrap_or(global);
        let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
    }
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_flush_csp_violations(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    flush_csp_violations(scope, global);
}

unsafe extern "C" fn cb_check_element_csp(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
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
    rv.set_bool(check_element_csp(scope, global, &kind, &url, &extra));
}

unsafe extern "C" fn cb_csp_load_iframe_src(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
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
    if !trimmed.is_empty()
        && low != "about:blank"
        && low != "about:srcdoc"
        && !low.starts_with("javascript:")
        && !check_element_csp(scope, global, "frame", trimmed, "")
    {
        if let Ok(el) = Local::<v8::Object>::try_from(el_val) {
            let tv = v8::Boolean::new(scope, true);
            let k = v8_str(scope, "_iframeBlocked");
            let _ =
                el.define_own_property(scope, k.into(), tv.into(), PropertyAttribute::DONT_ENUM);
            if let Some(cb) = mk_runtime_fn(scope, cb_iframe_blocked_load, el.into(), 0) {
                let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
            }
        }
        return;
    }
    let _ = orig.call(
        scope,
        global.into(),
        &[args.get(0), args.get(1), args.get(2)],
    );
    if is_local {
        if let Ok(el) = Local::<v8::Object>::try_from(el_val) {
            if let Some(ser) = get_prop(scope, global, "_OPS")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|ops| call_method(scope, ops, "op_csp_get_serialized", &[]))
                .filter(|v| v.is_string() && !v.to_rust_string_lossy(scope).is_empty())
            {
                let k = v8_str(scope, "__diting_inheritedCsp");
                for sub in ["_iframeWin", "_iframeDoc"] {
                    if let Some(o) =
                        get_prop(scope, el, sub).and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = o.define_own_property(
                            scope,
                            k.into(),
                            ser,
                            PropertyAttribute::DONT_ENUM,
                        );
                    }
                }
            }
        }
    }
}

unsafe extern "C" fn cb_wasm_streaming_entry(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);

    if let Ok(step_arr) = Local::<v8::Array>::try_from(args.data()) {
        let step = step_arr
            .get_index(scope, 0)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let import_obj = step_arr
            .get_index(scope, 1)
            .unwrap_or_else(|| v8::undefined(scope).into());
        if step == 10 || step == 11 {
            let Ok(resp) = Local::<v8::Object>::try_from(args.get(0)) else {
                throw_type_error(scope, "Argument 0 must be a Response");
                return;
            };
            if !get_prop(scope, resp, "ok").is_some_and(|v| v.boolean_value(scope)) {
                throw_type_error(
                    scope,
                    "HTTP error status code in WebAssembly streaming compilation",
                );
                return;
            }
            let ct = get_prop(scope, resp, "headers")
                .and_then(|h| Local::<v8::Object>::try_from(h).ok())
                .and_then(|h| {
                    let ck = v8_str(scope, "content-type");
                    call_method(scope, h, "get", &[ck.into()])
                })
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !ct
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/wasm")
            {
                throw_type_error(
                    scope,
                    "Incorrect response MIME type. Expected 'application/wasm'.",
                );
                return;
            }
            let Some(ab_p) = call_method(scope, resp, "arrayBuffer", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                throw_type_error(scope, "Response missing arrayBuffer()");
                return;
            };
            let next_data = v8::Array::new(scope, 2);
            let next_step = v8::Integer::new(scope, if step == 10 { 20 } else { 21 });
            next_data.set_index(scope, 0, next_step.into());
            next_data.set_index(scope, 1, import_obj);
            if let Some(cb) = mk_runtime_fn(scope, cb_wasm_streaming_entry, next_data.into(), 1) {
                if let Some(p2) = call_method(scope, ab_p, "then", &[cb.into()]) {
                    rv.set(p2);
                }
            }
            return;
        }
        let Some(wasm) = get_prop(scope, global, "WebAssembly")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let bytes = args.get(0);
        let res = if step == 20 {
            call_method(scope, wasm, "compile", &[bytes])
        } else if import_obj.is_undefined() {
            call_method(scope, wasm, "instantiate", &[bytes])
        } else {
            call_method(scope, wasm, "instantiate", &[bytes, import_obj])
        };
        if let Some(p) = res {
            rv.set(p);
        }
        return;
    }

    let is_inst = args.data().int32_value(scope).unwrap_or(0) == 1;
    let Some(resolved) = get_prop(scope, global, "Promise")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|pc| call_method(scope, pc, "resolve", &[args.get(0)]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let step_data = v8::Array::new(scope, 2);
    let step_v = v8::Integer::new(scope, if is_inst { 11 } else { 10 });
    step_data.set_index(scope, 0, step_v.into());
    step_data.set_index(scope, 1, args.get(1));
    if let Some(cb) = mk_runtime_fn(scope, cb_wasm_streaming_entry, step_data.into(), 1) {
        if let Some(p) = call_method(scope, resolved, "then", &[cb.into()]) {
            rv.set(p);
        }
    }
}

unsafe extern "C" fn cb_iframe_blocked_load(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    if let Some(ev_ctor) =
        get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let lv = v8_str(tc, "load");
        if let Some(ev) = ev_ctor.new_instance(tc, &[lv.into()]) {
            let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_noop_catch(_info: *const FunctionCallbackInfo) {}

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
    let proto = ctor_obj
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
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
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some((rb_ctor, rb_proto)) =
        build_iface_pair(scope, global, "ReportBody", cb_illegal_ctor_csp, 0, None)
    else {
        return;
    };
    if let Some(tj) = make_native_fn(scope, cb_report_body_to_json, "toJSON", 0, None) {
        let tk = v8_str(scope, "toJSON");
        let _ = rb_proto.define_own_property(scope, tk.into(), tj.into(), PropertyAttribute::NONE);
    }
    if let Some(iv_ctor) = get_prop(scope, global, "IntegrityViolationReportBody")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = iv_ctor.set_prototype(scope, rb_ctor.into());
        let pk = v8_str(scope, "prototype");
        if let Some(iv_proto) = iv_ctor
            .get(scope, pk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = iv_proto.set_prototype(scope, rb_proto.into());
        }
    }
    if let Some((_, cb_proto)) = build_iface_pair(
        scope,
        global,
        "CSPViolationReportBody",
        cb_illegal_ctor_csp,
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

pub fn install_wasm_compile_streaming(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(wasm) =
        get_prop(scope, global, "WebAssembly").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    for (name, flag) in [("compileStreaming", 0i32), ("instantiateStreaming", 1i32)] {
        if !get_prop(scope, wasm, name).is_some_and(|v| v.is_function()) {
            let dv: Local<v8::Value> = v8::Integer::new(scope, flag).into();
            if let Some(f) = make_native_fn(scope, cb_wasm_streaming_entry, name, 1, Some(dv)) {
                let k = v8_str(scope, name);
                let _ =
                    wasm.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
        }
    }
}

pub(crate) fn install_reporting_interfaces_if_missing(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if !get_prop(scope, global, "ReportingObserver").is_some_and(|v| v.is_function()) {
        install_reporting_interfaces(scope, global);
    }
}

pub fn install_csp_report(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    install_reporting_interfaces(scope, global);
    install_wasm_compile_streaming(scope, global);
    for (name, cb, len) in [
        (
            "__diting_flushCspViolations",
            cb_flush_csp_violations as RawCb,
            0,
        ),
        ("__diting_checkElementCsp", cb_check_element_csp as RawCb, 3),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, None) {
            let k = v8_str(scope, name);
            let _ =
                global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }
    if let Some(orig) =
        get_prop(scope, global, "__diting_loadIframeSrc").filter(|v| v.is_function())
    {
        let slot = alloc_patch_slot(scope, global, orig);
        if let Some(w) = make_native_fn(
            scope,
            cb_csp_load_iframe_src,
            "_loadIframeSrc",
            3,
            Some(slot),
        ) {
            let k = v8_str(scope, "__diting_loadIframeSrc");
            let _ =
                global.define_own_property(scope, k.into(), w.into(), PropertyAttribute::DONT_ENUM);
        }
    }
}
