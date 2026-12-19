//! Sync ops exposing `crate::security` (CSP, SRI, CORP, `X-Frame-Options`,
//! violation reporting, eval/WASM gates, and Trusted Types CSP checks) to
//! native WebIDL shims (`fetch`, `XMLHttpRequest`, `WebSocket`, `EventSource`,
//! `sendBeacon`, dynamic `<script>`, `<link>`, `<style>`, `<iframe>`, `<meta>`,
//! `eval`/`Function`/`WebAssembly`, and `trustedTypes`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use diting_ops::diting_op;
use diting_runtime::op_glue::{to_i32_option, to_string};
use diting_runtime::op_reg::{OpCtx, OpDecl};
use diting_runtime::spawn_async_op;
use diting_runtime::state::OpState;
use url::Url;

use super::cors::{combined_cors_header_value, cors_response_allows};
use super::fetch_client::select_request_client;
use super::fetch_gate::validate_fetch_url;
use super::fetch_ops::{FetchCredentials, FETCH_REDIRECT_LIMIT};
use super::referrer::fetch_referer;
use super::SharedState;
use crate::security::{
    check_x_frame_options, has_valid_sri_metadata, sri_extra, strip_url_for_report,
    verify_subresource_integrity, CspPolicyList, CspViolation, ViolationCtx,
};

const MAX_CSP_META_BYTES: usize = 64 * 1024;

thread_local! {
    /// Fallback depth counter suppressing `connect-src` checks when no `JsState`
    /// is bound or inside a Rust-scoped [`SkipConnectCspGuard`].
    static SKIP_CONNECT_CSP_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Panic-safe RAII guard for [`SKIP_CONNECT_CSP_DEPTH`] so an unwind can never
/// leave `connect-src` CSP bypassed on a shared thread.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct SkipConnectCspGuard;

#[cfg_attr(not(test), allow(dead_code))]
impl SkipConnectCspGuard {
    pub(crate) fn enter() -> Self {
        SKIP_CONNECT_CSP_DEPTH.with(|c| c.set(c.get().saturating_add(1)));
        Self
    }
}

impl Drop for SkipConnectCspGuard {
    fn drop(&mut self) {
        SKIP_CONNECT_CSP_DEPTH.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

fn doc_info(gs: &super::JsState) -> (String, String, Option<Url>) {
    let u = gs.document.url();
    let p = Url::parse(&u).ok();
    (u, gs.document.referrer(), p)
}

fn vctx<'a>(
    doc_url: Option<&'a Url>,
    doc_uri: &'a str,
    referrer: &'a str,
    loc: (&'a str, u32, u32),
) -> ViolationCtx<'a> {
    ViolationCtx {
        doc_url,
        doc_uri,
        referrer,
        source_file: loc.0,
        line: loc.1,
        col: loc.2,
    }
}

/// Optional leading `\0file\0line\0col\0rest` callsite framing used by V8
/// callbacks and Trusted Types wrappers to pass JS stack locations without
/// widening op signatures.
fn split_callsite_prefix(raw: &str) -> (&str, u32, u32, &str) {
    if let Some(after) = raw.strip_prefix('\0') {
        let mut parts = after.splitn(4, '\0');
        let file = parts.next().unwrap_or("");
        let line = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let col = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let rest = parts.next().unwrap_or("");
        return (file, line, col, rest);
    }
    ("", 0, 0, raw)
}

#[diting_op]
pub(super) fn op_csp_add_meta(state: &OpState, #[string] content: String) {
    if content.trim().is_empty() || content.len() > MAX_CSP_META_BYTES {
        return;
    }
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    gs.csp.borrow_mut().add_meta_content(&content);
}

#[diting_op]
pub(super) fn op_csp_add_header(
    state: &OpState,
    #[string] csp_header: String,
    #[string] csp_ro_header: String,
    #[string] reporting_endpoints: String,
    #[string] report_to: String,
) {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let mut csp = gs.csp.borrow_mut();
    if !csp_header.trim().is_empty() && csp_header.len() <= MAX_CSP_META_BYTES {
        csp.add_header_value(&csp_header);
    }
    if !csp_ro_header.trim().is_empty() && csp_ro_header.len() <= MAX_CSP_META_BYTES {
        csp.add_report_only_header_value(&csp_ro_header);
    }
    if !reporting_endpoints.is_empty() || !report_to.is_empty() {
        csp.set_reporting_headers(reporting_endpoints, report_to);
    }
}

#[diting_op]
#[string]
pub(super) fn op_csp_get_serialized(state: &OpState) -> String {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let csp = gs.csp.borrow();
    if csp.is_empty() {
        return String::new();
    }
    let (ep, rt) = csp.reporting_headers();
    serde_json::json!({
        "csp": csp.serialized_enforced(),
        "cspRo": csp.serialized_report_only(),
        "ep": ep,
        "rt": rt,
    })
    .to_string()
}

#[diting_op]
pub(super) fn op_csp_allows_url(
    state: &OpState,
    #[string] kind: String,
    #[string] url: String,
    #[string] nonce: String,
) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    if kind == "connect"
        && (gs.skip_connect_csp_depth.get() > 0 || SKIP_CONNECT_CSP_DEPTH.with(|c| c.get() > 0))
    {
        return true;
    }
    if gs.csp.borrow().is_empty() {
        return true;
    }
    let (du, rf, doc_url) = doc_info(&gs);
    let target = match Url::parse(&url) {
        Ok(u) => u,
        Err(_) => match doc_url.as_ref().and_then(|d| d.join(&url).ok()) {
            Some(u) => u,
            None => return false,
        },
    };
    let (base_kind, is_redirect) = match kind.strip_suffix(":redirect") {
        Some(k) => (k, true),
        None => (kind.as_str(), false),
    };
    let nonce_opt = (!nonce.is_empty()).then_some(nonce.as_str());
    let ctx = vctx(doc_url.as_ref(), &du, &rf, ("", 0, 0));
    let mut csp = gs.csp.borrow_mut();
    csp.check_url_and_record(ctx, base_kind, &target, nonce_opt, is_redirect)
}

#[diting_op]
pub(super) fn op_csp_allows_inline(
    state: &OpState,
    #[string] kind: String,
    #[string] nonce: String,
    #[string] source: String,
) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    if gs.csp.borrow().is_empty() {
        return true;
    }
    let (du, rf, doc_url) = doc_info(&gs);
    let (sf, ln, co, actual_source) = split_callsite_prefix(&source);
    let nonce_opt = (!nonce.is_empty()).then_some(nonce.as_str());
    let ctx = vctx(doc_url.as_ref(), &du, &rf, (sf, ln, co));
    let mut csp = gs.csp.borrow_mut();
    csp.check_inline_and_record(ctx, &kind, actual_source, nonce_opt)
}

#[diting_op]
pub(super) fn op_csp_check_element(
    state: &OpState,
    #[string] kind: String,
    #[string] url: String,
    #[string] nonce_or_sample: String,
) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    if gs.csp.borrow().is_empty() {
        return true;
    }
    let (du, rf, doc_url) = doc_info(&gs);
    let (sf, ln, co, actual_val) = split_callsite_prefix(&nonce_or_sample);
    let ctx = vctx(doc_url.as_ref(), &du, &rf, (sf, ln, co));
    let mut csp = gs.csp.borrow_mut();
    if kind == "object-no-url" {
        return csp.check_object_no_url_and_record(ctx);
    }
    if matches!(
        kind.as_str(),
        "script-attr" | "style-attr" | "inline-script" | "inline-style" | "navigation"
    ) {
        let inline_kind = match kind.as_str() {
            "inline-script" => "script",
            "inline-style" => "style",
            other => other,
        };
        let nonce_opt = (!url.is_empty()).then_some(url.as_str());
        return csp.check_inline_and_record(ctx, inline_kind, actual_val, nonce_opt);
    }
    let target = match Url::parse(&url) {
        Ok(u) => u,
        Err(_) => match doc_url.as_ref().and_then(|du| du.join(&url).ok()) {
            Some(u) => u,
            None => return true,
        },
    };
    if kind == "prefetch" {
        return csp.check_prefetch_and_record(ctx, &target);
    }
    let (base_kind, is_redirect) = match kind.strip_suffix(":redirect") {
        Some(k) => (k, true),
        None => (kind.as_str(), false),
    };
    if is_redirect {
        if let Some(rest) = actual_val.strip_prefix("__orig_url__") {
            let (orig_s, nonce_s) = match rest.split_once('\0') {
                Some((o, n)) => (o, n),
                None => (rest, ""),
            };
            let orig_url = Url::parse(orig_s).ok();
            let nonce_opt = (!nonce_s.is_empty()).then_some(nonce_s);
            return csp.check_url_redirect_with_orig(
                ctx,
                base_kind,
                &target,
                orig_url.as_ref(),
                nonce_opt,
            );
        }
    }
    let nonce_opt = (!actual_val.is_empty()).then_some(actual_val);
    csp.check_url_and_record(ctx, base_kind, &target, nonce_opt, is_redirect)
}

#[diting_op]
#[string]
pub(super) fn op_csp_take_violations(state: &OpState) -> String {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let violations = gs.csp.borrow_mut().take_violations();
    if violations.is_empty() {
        return String::new();
    }
    let items: Vec<serde_json::Value> = violations
        .into_iter()
        .map(|v| {
            serde_json::json!({
                "documentURI": v.document_uri,
                "referrer": v.referrer,
                "blockedURI": v.blocked_uri,
                "violatedDirective": v.violated_directive,
                "effectiveDirective": v.effective_directive,
                "originalPolicy": v.original_policy,
                "disposition": v.disposition,
                "statusCode": v.status_code,
                "sourceFile": v.source_file,
                "lineNumber": v.line_number,
                "columnNumber": v.column_number,
                "sample": v.sample,
                "urlHash": v.url_hash,
                "evalHash": v.eval_hash,
                "reportUris": v.report_uris,
                "reportTo": v.report_to.unwrap_or_default(),
                "reportingEndpoints": v.reporting_endpoints,
                "reportToHeader": v.report_to_header,
            })
        })
        .collect();
    serde_json::Value::Array(items).to_string()
}

/// Bitmask: bit 0 = needs eval gate, bit 1 = require-trusted-types-for 'script'
/// enforced, bit 2 = require-trusted-types-for 'script' report-only.
#[diting_op]
pub(super) fn op_csp_eval_gate_state(state: &OpState) -> i32 {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let csp = gs.csp.borrow();
    if csp.is_empty() {
        return 0;
    }
    let (tt_enf, tt_ro) = csp.tt_sink_flags();
    let mut bits = 0;
    if csp.needs_eval_gate() {
        bits |= 1;
    }
    if tt_enf {
        bits |= 2;
    }
    if tt_ro {
        bits |= 4;
    }
    bits
}

#[diting_op]
pub(super) fn op_csp_eval_check(
    state: &OpState,
    is_wasm: bool,
    is_trusted_script: bool,
    #[string] sample: String,
) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    if gs.csp.borrow().is_empty() {
        return true;
    }
    let (du, rf, doc_url) = doc_info(&gs);
    let (sf, ln, co, actual_sample) = split_callsite_prefix(&sample);
    let ctx = vctx(doc_url.as_ref(), &du, &rf, (sf, ln, co));
    let mut csp = gs.csp.borrow_mut();
    csp.check_eval_and_record(ctx, is_wasm, is_trusted_script, actual_sample)
}

#[diting_op]
pub(super) fn op_csp_tt_sink_required(state: &OpState) -> i32 {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let (enf, ro) = gs.csp.borrow().tt_sink_flags();
    (if enf { 1 } else { 0 }) | (if ro { 2 } else { 0 })
}

#[diting_op]
pub(super) fn op_csp_tt_sink_violation(
    state: &OpState,
    #[string] sink_name: String,
    #[string] value_sample: String,
    #[string] source_file: String,
    line: u32,
    col: u32,
) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let (du, rf, doc_url) = doc_info(&gs);
    let ctx = vctx(doc_url.as_ref(), &du, &rf, (&source_file, line, col));
    let mut csp = gs.csp.borrow_mut();
    csp.record_tt_sink_violation(ctx, &sink_name, &value_sample)
}

#[diting_op]
pub(super) fn op_csp_tt_policy_check(
    state: &OpState,
    #[string] policy_name: String,
    is_dup: bool,
) -> bool {
    if policy_name.starts_with("\x01SW_SKIP\x01") {
        return true;
    }
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    if gs.csp.borrow().is_empty() {
        return true;
    }
    let (du, rf, doc_url) = doc_info(&gs);
    let (sf, ln, co, actual_name) = split_callsite_prefix(&policy_name);
    let ctx = vctx(doc_url.as_ref(), &du, &rf, (sf, ln, co));
    let mut csp = gs.csp.borrow_mut();
    csp.check_tt_policy_create(ctx, actual_name, is_dup)
}

fn decode_b64_fast(s: &str) -> Result<Vec<u8>, base64::DecodeError> {
    if s.bytes().any(|b| b.is_ascii_whitespace()) {
        let cleaned: String = s.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        BASE64.decode(cleaned)
    } else {
        BASE64.decode(s)
    }
}

fn decode_opt_body_bytes(v: &serde_json::Value) -> Vec<u8> {
    match v
        .get("bodyBase64")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
    {
        Some(b64) => decode_b64_fast(b64).unwrap_or_default(),
        None => v
            .get("body")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .as_bytes()
            .to_vec(),
    }
}

#[diting_op]
#[string]
pub(super) fn op_csp_check_policy(
    state: &OpState,
    #[string] policy_header: String,
    #[string] base_url: String,
    #[string] kind: String,
    #[string] target_url: String,
) -> String {
    if kind == "__skip_connect_push__" || kind == "__skip_connect_pop__" {
        let push = kind == "__skip_connect_push__";
        if let Some(sh) = state.try_borrow::<SharedState>() {
            sh.borrow().adjust_skip_connect_csp(push);
        } else {
            SKIP_CONNECT_CSP_DEPTH.with(|c| {
                let v = c.get();
                c.set(if push {
                    v.saturating_add(1)
                } else {
                    v.saturating_sub(1)
                });
            });
        }
        return String::new();
    }
    if kind == "__sri_accept_signature__" {
        return sri_extra::build_accept_signature_header(&policy_header);
    }
    if kind == "__sri_has_valid_metadata__" {
        return if has_valid_sri_metadata(&policy_header) {
            "1".to_string()
        } else {
            String::new()
        };
    }
    if kind == "__sri_check_response__" {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&policy_header) else {
            return String::new();
        };
        let mut headers: HashMap<String, String> = HashMap::new();
        if let Some(obj) = v.get("headers").and_then(|h| h.as_object()) {
            for (k, hv) in obj {
                if let Some(s) = hv.as_str() {
                    headers.insert(k.to_ascii_lowercase(), s.to_string());
                }
            }
        }
        let body_bytes = decode_opt_body_bytes(&v);
        let status = v.get("status").and_then(|x| x.as_u64()).unwrap_or(200) as u16;
        let url = v.get("url").and_then(|x| x.as_str()).unwrap_or("");
        let integrity = v.get("integrity").and_then(|x| x.as_str()).unwrap_or("");
        let is_cors_ok = v
            .get("isCorsOrSameOrigin")
            .and_then(|x| x.as_bool())
            .unwrap_or(true);
        return match sri_extra::verify_http_message_signatures(
            &headers,
            &body_bytes,
            status,
            url,
            integrity,
            is_cors_ok,
        ) {
            Ok(()) => String::new(),
            Err(e) => e,
        };
    }
    if kind == "__csp_validate_required__" {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&policy_header) else {
            return crate::security::subsumption::validate_required_csp(&policy_header)
                .unwrap_or_default();
        };
        let parent_req = v.get("parentReq").and_then(|x| x.as_str()).unwrap_or("");
        let child_attr = v.get("childAttr").and_then(|x| x.as_str()).unwrap_or("");
        let target_url = v
            .get("targetUrl")
            .and_then(|x| x.as_str())
            .and_then(|s| Url::parse(s).ok());
        return crate::security::subsumption::cascade_required_csp(
            parent_req,
            child_attr,
            target_url.as_ref(),
        )
        .unwrap_or_default();
    }
    if kind == "__csp_embedded_check__" {
        return crate::security::subsumption::eval_embedded_enforcement_json(&policy_header);
    }
    if kind == "__csp_check_iframe__" {
        return crate::security::subsumption::check_iframe_csp_json(&policy_header);
    }
    if kind == "__integrity_policy_check__" {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&policy_header) else {
            return String::new();
        };
        let enforce = v.get("enforce").and_then(|x| x.as_str()).unwrap_or("");
        let report_only = v.get("reportOnly").and_then(|x| x.as_str()).unwrap_or("");
        let dest = v.get("dest").and_then(|x| x.as_str()).unwrap_or("");
        let url = v.get("url").and_then(|x| x.as_str()).unwrap_or("");
        let has_cors = v.get("hasCors").and_then(|x| x.as_bool()).unwrap_or(false);
        let integrity = v.get("integrity").and_then(|x| x.as_str()).unwrap_or("");
        let has_valid = has_valid_sri_metadata(integrity);
        let (blocked, enf_eps, ro_eps, enf_v, ro_v) = sri_extra::evaluate_integrity_policies(
            enforce,
            report_only,
            dest,
            url,
            has_cors,
            has_valid,
        );
        if !blocked && !enf_v && !ro_v {
            return String::new();
        }
        return serde_json::json!({
            "blocked": blocked,
            "enfViolated": enf_v,
            "roViolated": ro_v,
            "enfEndpoints": enf_eps,
            "roEndpoints": ro_eps,
        })
        .to_string();
    }
    if policy_header.trim().is_empty() {
        return String::new();
    }
    let mut csp = CspPolicyList::default();
    csp.add_header_value(&policy_header);
    if kind == "__policy_flags__" {
        let mut flags = 0i32;
        if csp.needs_eval_gate() {
            flags |= 1;
        }
        if csp.tt_sink_flags().0 {
            flags |= 2;
        }
        return flags.to_string();
    }
    if matches!(
        kind.as_str(),
        "__check_eval__" | "__check_wasm__" | "__check_tt_sink__" | "__check_tt_policy__"
    ) {
        let (source_file, line, col, actual_base) = split_callsite_prefix(&base_url);
        let doc_url = Url::parse(actual_base).ok();
        let ctx = ViolationCtx {
            doc_url: doc_url.as_ref(),
            doc_uri: actual_base,
            referrer: "",
            source_file,
            line,
            col,
        };
        match kind.as_str() {
            "__check_eval__" => {
                let (flag_s, sample) = target_url.split_once('\0').unwrap_or(("0", &target_url));
                let _ = csp.check_eval_and_record(ctx, false, flag_s == "1", sample);
            }
            "__check_wasm__" => {
                let _ = csp.check_eval_and_record(ctx, true, false, &target_url);
            }
            "__check_tt_sink__" => {
                let (sink, sample) = target_url.split_once('\0').unwrap_or((&target_url, ""));
                let _ = csp.record_tt_sink_violation(ctx, sink, sample);
            }
            _ => {
                let (dup_s, pname) = target_url.split_once('\0').unwrap_or(("0", &target_url));
                let _ = csp.check_tt_policy_create(ctx, pname, dup_s == "1");
            }
        }
        let violations = csp.take_violations();
        if violations.is_empty() {
            return String::new();
        }
        let items: Vec<serde_json::Value> = violations
            .into_iter()
            .map(|v| {
                serde_json::json!({
                    "effectiveDirective": v.effective_directive,
                    "violatedDirective": v.violated_directive,
                    "originalPolicy": v.original_policy,
                    "blockedURI": v.blocked_uri,
                    "sample": v.sample,
                    "urlHash": v.url_hash,
                    "evalHash": v.eval_hash,
                    "sourceFile": v.source_file,
                    "lineNumber": v.line_number,
                    "columnNumber": v.column_number,
                    "reportTo": v.report_to.unwrap_or_default(),
                    "reportUris": v.report_uris,
                })
            })
            .collect();
        return serde_json::Value::Array(items).to_string();
    }
    let Ok(target) = Url::parse(&target_url) else {
        return String::new();
    };
    let doc_url = Url::parse(&base_url).ok();
    let (base_kind, is_redirect) = match kind.strip_suffix(":redirect") {
        Some(k) => (k, true),
        None => (kind.as_str(), false),
    };
    if is_redirect {
        let ctx = ViolationCtx::simple(doc_url.as_ref(), &base_url, "");
        let _ = csp.check_url_and_record(ctx, base_kind, &target, None, true);
        let violations = csp.take_violations();
        if violations.is_empty() {
            return String::new();
        }
        let items: Vec<serde_json::Value> = violations
            .into_iter()
            .map(|v| {
                serde_json::json!({
                    "effectiveDirective": v.effective_directive,
                    "violatedDirective": v.violated_directive,
                    "originalPolicy": v.original_policy,
                    "reportTo": v.report_to.unwrap_or_default(),
                    "reportUris": v.report_uris,
                })
            })
            .collect();
        return serde_json::Value::Array(items).to_string();
    }
    let violations = csp.check_policy_violations(doc_url.as_ref(), base_kind, &target);
    if violations.is_empty() {
        return String::new();
    }
    let url_hash = if matches!(
        base_kind,
        "script" | "script-dynamic" | "script-elem" | "worker"
    ) && matches!(target.scheme(), "http" | "https")
    {
        format!(
            "url-sha256-{}",
            BASE64.encode(crate::security::HashAlgo::Sha256.digest(target.as_str().as_bytes()))
        )
    } else {
        String::new()
    };
    let items: Vec<serde_json::Value> = violations
        .into_iter()
        .map(|v| {
            serde_json::json!({
                "effectiveDirective": v.effective_directive,
                "violatedDirective": v.violated_directive,
                "originalPolicy": v.original_policy,
                "urlHash": url_hash,
                "reportTo": v.report_to.unwrap_or_default(),
                "reportUris": v.report_uris,
            })
        })
        .collect();
    serde_json::Value::Array(items).to_string()
}

#[diting_op]
#[string]
pub(super) fn op_csp_doc_report_only_check(
    state: &OpState,
    #[string] kind: String,
    #[string] target_url: String,
) -> String {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    if kind == "__record_script_meta__" {
        let mut parts = target_url.splitn(3, '\0');
        let resolved = parts.next().unwrap_or("").to_string();
        let integrity = parts.next().unwrap_or("").to_string();
        let raw_src = parts.next().unwrap_or("").to_string();
        if !resolved.is_empty() {
            gs.csp
                .borrow_mut()
                .record_script_meta(resolved, integrity, raw_src);
        }
        return String::new();
    }
    if kind == "__doc_sec_flags__" {
        let csp = gs.csp.borrow();
        let (e, r) = csp.integrity_policy_headers();
        let f =
            u8::from(!csp.is_empty() || !gs.csp_report_only_headers.borrow().0.trim().is_empty())
                | (u8::from(!csp.report_hash_targets().is_empty()) << 1)
                | (u8::from(!e.is_empty() || !r.is_empty()) << 2);
        return if f == 0 { String::new() } else { f.to_string() };
    }
    if kind == "__doc_integrity_policy__" {
        let csp = gs.csp.borrow();
        let (enforce, report_only) = csp.integrity_policy_headers();
        if enforce.is_empty() && report_only.is_empty() {
            return String::new();
        }
        let (ep, rt) = csp.reporting_headers();
        let doc_url = gs.document.url();
        return serde_json::json!({
            "enforce": enforce,
            "reportOnly": report_only,
            "ep": ep,
            "rt": rt,
            "docUrl": doc_url,
        })
        .to_string();
    }
    if kind == "__doc_report_hash__" {
        let csp = gs.csp.borrow();
        let targets = csp.report_hash_targets();
        if targets.is_empty() {
            return String::new();
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&target_url) else {
            return String::new();
        };
        let sub_url = v.get("url").and_then(|x| x.as_str()).unwrap_or("");
        let is_opaque = v.get("isOpaque").and_then(|x| x.as_bool()).unwrap_or(false);
        let body_bytes = if is_opaque {
            Vec::new()
        } else {
            decode_opt_body_bytes(&v)
        };
        let (ep_hdr, rt_hdr) = csp.reporting_headers();
        let doc_url_str = gs.document.url();
        let doc_url = Url::parse(&doc_url_str).ok();
        let mut posts = Vec::new();
        for (algo, ep_name) in targets {
            let Some(ep_url) =
                resolve_frame_report_to_endpoint(&ep_name, ep_hdr, rt_hdr, doc_url.as_ref())
            else {
                continue;
            };
            let hash_str = if is_opaque {
                String::new()
            } else {
                format!(
                    "{}-{}",
                    algo.csp_prefix(),
                    BASE64.encode(algo.digest(&body_bytes))
                )
            };
            posts.push(serde_json::json!({
                "endpoint": ep_url,
                "docUrl": doc_url_str,
                "subresourceUrl": sub_url,
                "hash": hash_str,
            }));
        }
        if posts.is_empty() {
            return String::new();
        }
        return serde_json::Value::Array(posts).to_string();
    }
    if kind == "__doc_server_timing__" {
        let raw = gs.csp.borrow().server_timing().to_string();
        if raw.trim().is_empty() {
            return String::new();
        }
        return parse_server_timing_json(&raw);
    }
    let (csp_ro, reporting_endpoints, report_to) = gs.csp_report_only_headers.borrow().clone();
    if csp_ro.trim().is_empty() {
        return String::new();
    }
    let Ok(target) = Url::parse(&target_url) else {
        return String::new();
    };
    let doc_url_str = gs.document.url();
    let doc_url = Url::parse(&doc_url_str).ok();
    let mut csp = CspPolicyList::default();
    csp.add_header_value(&csp_ro);
    let violations = csp.check_policy_violations(doc_url.as_ref(), &kind, &target);
    if violations.is_empty() {
        return String::new();
    }
    let items: Vec<serde_json::Value> = violations
        .into_iter()
        .map(|v| {
            serde_json::json!({
                "effectiveDirective": v.effective_directive,
                "violatedDirective": v.violated_directive,
                "originalPolicy": v.original_policy,
                "reportTo": v.report_to.unwrap_or_default(),
                "reportUris": v.report_uris,
            })
        })
        .collect();
    serde_json::json!({
        "docUrl": doc_url_str,
        "reportingEndpoints": reporting_endpoints,
        "reportTo": report_to,
        "violations": items,
    })
    .to_string()
}

fn parse_server_timing_json(raw: &str) -> String {
    let mut entries: Vec<serde_json::Value> = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let len = bytes.len();
    let skip_ws = |idx: &mut usize| {
        while *idx < len && matches!(bytes[*idx], b' ' | b'\t') {
            *idx += 1;
        }
    };
    while i < len {
        skip_ws(&mut i);
        if i >= len {
            break;
        }
        if bytes[i] == b',' {
            i += 1;
            continue;
        }
        let name_start = i;
        while i < len && !matches!(bytes[i], b';' | b',' | b' ' | b'\t') {
            i += 1;
        }
        let name = raw[name_start..i].trim();
        let mut duration: f64 = 0.0;
        let mut description = String::new();
        let mut seen_dur = false;
        let mut seen_desc = false;
        while i < len {
            skip_ws(&mut i);
            if i >= len || bytes[i] == b',' {
                if i < len && bytes[i] == b',' {
                    i += 1;
                }
                break;
            }
            if bytes[i] != b';' {
                while i < len && bytes[i] != b',' && bytes[i] != b';' {
                    i += 1;
                }
                continue;
            }
            i += 1; // skip ';'
            skip_ws(&mut i);
            let pk_start = i;
            while i < len && !matches!(bytes[i], b'=' | b';' | b',' | b' ' | b'\t') {
                i += 1;
            }
            let pk = raw[pk_start..i].trim();
            skip_ws(&mut i);
            if i >= len || bytes[i] != b'=' {
                continue;
            }
            i += 1; // skip '='
            skip_ws(&mut i);
            let pval = if i < len && bytes[i] == b'"' {
                i += 1;
                let mut out = String::new();
                while i < len {
                    let b = bytes[i];
                    if b == b'\\' && i + 1 < len {
                        out.push(bytes[i + 1] as char);
                        i += 2;
                    } else if b == b'"' {
                        i += 1;
                        break;
                    } else {
                        let ch = raw[i..].chars().next().unwrap();
                        out.push(ch);
                        i += ch.len_utf8();
                    }
                }
                out
            } else {
                let vs = i;
                while i < len && !matches!(bytes[i], b';' | b',') {
                    i += 1;
                }
                raw[vs..i].trim().to_string()
            };
            if pk.eq_ignore_ascii_case("dur") && !seen_dur {
                seen_dur = true;
                if let Ok(d) = pval.parse::<f64>() {
                    if d.is_finite() {
                        duration = d;
                    }
                }
            } else if pk.eq_ignore_ascii_case("desc") && !seen_desc {
                seen_desc = true;
                description = pval;
            }
        }
        if !name.is_empty() {
            entries.push(serde_json::json!({
                "name": name,
                "duration": duration,
                "description": description,
            }));
        }
    }
    if entries.is_empty() {
        String::new()
    } else {
        serde_json::Value::Array(entries).to_string()
    }
}

fn resolve_frame_report_to_endpoint(
    ep_name: &str,
    reporting_endpoints: &str,
    report_to_hdr: &str,
    base_url: Option<&Url>,
) -> Option<String> {
    if ep_name.is_empty() {
        return None;
    }
    let resolve = |raw: &str| -> Option<String> {
        let u = Url::parse(raw)
            .ok()
            .or_else(|| base_url.and_then(|b| b.join(raw).ok()))?;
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
        let wrapped = format!("[{report_to_hdr}]");
        if let Ok(serde_json::Value::Array(groups)) = serde_json::from_str(&wrapped) {
            for grp in groups {
                if grp.get("group").and_then(|v| v.as_str()) != Some(ep_name) {
                    continue;
                }
                if let Some(url_s) = grp
                    .get("endpoints")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .and_then(|e| e.get("url"))
                    .and_then(|v| v.as_str())
                {
                    if let Some(u) = resolve(url_s) {
                        return Some(u);
                    }
                }
            }
        }
    }
    None
}

/// Deliver `frame-ancestors` CSP reports asynchronously WITHOUT parent cookies
/// and with an empty `referrer` (CSP3 §5.3 + §6.1.4).
#[allow(clippy::too_many_arguments)]
fn deliver_frame_ancestors_reports(
    http_client: Option<std::sync::Arc<diting_net::HttpClient>>,
    proxy_url: Option<String>,
    frame_url: Option<&Url>,
    frame_url_str: &str,
    status_code: u16,
    disposition: &'static str,
    reporting_endpoints: &str,
    report_to_hdr: &str,
    violations: &[CspViolation],
) {
    if violations.is_empty() {
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let doc_uri = frame_url
        .map(strip_url_for_report)
        .unwrap_or_else(|| frame_url_str.to_string());
    let mut posts: Vec<(String, &'static str, String)> = Vec::new();
    for v in violations {
        if let Some(ep_name) = v.report_to.as_deref().filter(|s| !s.is_empty()) {
            if let Some(ep_url) = resolve_frame_report_to_endpoint(
                ep_name,
                reporting_endpoints,
                report_to_hdr,
                frame_url,
            ) {
                let payload = serde_json::json!([{
                    "age": 0,
                    "type": "csp-violation",
                    "url": doc_uri,
                    "user_agent": "",
                    "body": {
                        "documentURL": doc_uri,
                        "referrer": "",
                        "blockedURL": doc_uri,
                        "effectiveDirective": "frame-ancestors",
                        "originalPolicy": v.original_policy,
                        "sourceFile": serde_json::Value::Null,
                        "sample": "",
                        "disposition": disposition,
                        "statusCode": status_code,
                        "lineNumber": serde_json::Value::Null,
                        "columnNumber": serde_json::Value::Null,
                    }
                }])
                .to_string();
                posts.push((ep_url, "application/reports+json", payload));
                continue;
            }
        }
        if v.report_uris.is_empty() {
            continue;
        }
        let payload = serde_json::json!({
            "csp-report": {
                "document-uri": doc_uri,
                "referrer": "",
                "violated-directive": "frame-ancestors",
                "effective-directive": "frame-ancestors",
                "original-policy": v.original_policy,
                "disposition": disposition,
                "blocked-uri": doc_uri,
                "status-code": status_code,
                "script-sample": "",
            }
        })
        .to_string();
        for raw in &v.report_uris {
            let resolved = Url::parse(raw)
                .ok()
                .or_else(|| frame_url.and_then(|b| b.join(raw).ok()));
            if let Some(u) = resolved.filter(|u| matches!(u.scheme(), "http" | "https")) {
                posts.push((u.to_string(), "application/csp-report", payload.clone()));
            }
        }
    }
    let origin_hdr = frame_url
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|| "null".to_string());
    for (ep_url, content_type, body) in posts {
        let hc = http_client.clone();
        let proxy = proxy_url.clone();
        let origin_h = origin_hdr.clone();
        handle.spawn(async move {
            let Ok(parsed) = Url::parse(&ep_url) else {
                return;
            };
            if validate_fetch_url(&parsed).is_err() {
                return;
            }
            let client = match &hc {
                Some(c) => c.request_client(&ep_url).await,
                None => match select_request_client(&ep_url, proxy.as_deref()).await {
                    Ok(c) => c,
                    Err(_) => return,
                },
            };
            let _ = client
                .post(ep_url.as_str())
                .header("Content-Type", content_type)
                .header("Origin", origin_h.as_str())
                .body(body)
                .send()
                .await;
        });
    }
}

fn state_http_client_and_proxy(
    state: &OpState,
) -> (
    Option<std::sync::Arc<diting_net::HttpClient>>,
    Option<String>,
) {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let hc = gs.http_client.clone();
    let proxy = hc.as_ref().and_then(|c| c.proxy_url().map(str::to_string));
    (hc, proxy)
}

#[diting_op]
pub(super) fn op_csp_report_frame_ancestors(
    state: &OpState,
    #[string] frame_url: String,
    #[string] csp_ro_header: String,
    #[string] reporting_endpoints: String,
    #[string] report_to_hdr: String,
    status_code: u32,
    #[string] ancestors_json: String,
) {
    let status = (status_code & 0xFFFF) as u16;
    if !frame_url.is_empty()
        && (!reporting_endpoints.is_empty() || !report_to_hdr.is_empty() || status != 200)
    {
        let shared = state.borrow::<SharedState>().clone();
        shared.borrow().record_frame_report_meta(
            frame_url.clone(),
            reporting_endpoints.clone(),
            report_to_hdr.clone(),
            status,
        );
    }
    if csp_ro_header.trim().is_empty() {
        return;
    }
    let frame_u = Url::parse(&frame_url).ok();
    let ancestors: Vec<String> = serde_json::from_str(&ancestors_json).unwrap_or_default();
    let mut csp_ro = CspPolicyList::default();
    csp_ro.add_header_value(&csp_ro_header);
    let violations = csp_ro.check_frame_ancestors_violations(frame_u.as_ref(), &ancestors);
    if violations.is_empty() {
        return;
    }
    let (http_client, proxy_url) = state_http_client_and_proxy(state);
    deliver_frame_ancestors_reports(
        http_client,
        proxy_url,
        frame_u.as_ref(),
        &frame_url,
        if status == 0 { 200 } else { status },
        "report",
        &reporting_endpoints,
        &report_to_hdr,
        &violations,
    );
}

#[diting_op]
pub(super) fn op_csp_allows_framing(
    state: &OpState,
    #[string] csp_header: String,
    #[string] xfo_header: String,
    #[string] frame_url: String,
    #[string] ancestors_json: String,
) -> bool {
    let frame_u = Url::parse(&frame_url).ok();
    let ancestors: Vec<String> = serde_json::from_str(&ancestors_json).unwrap_or_default();
    let meta = state
        .borrow::<SharedState>()
        .borrow()
        .take_frame_report_meta(&frame_url);
    if !csp_header.trim().is_empty() {
        let mut csp = CspPolicyList::default();
        csp.add_header_value(&csp_header);
        let violations = csp.check_frame_ancestors_violations(frame_u.as_ref(), &ancestors);
        if !violations.is_empty() {
            let (http_client, proxy_url) = state_http_client_and_proxy(state);
            let (rep_ep, rep_to, status) =
                meta.unwrap_or_else(|| (String::new(), String::new(), 200));
            deliver_frame_ancestors_reports(
                http_client,
                proxy_url,
                frame_u.as_ref(),
                &frame_url,
                if status == 0 { 200 } else { status },
                "enforce",
                &rep_ep,
                &rep_to,
                &violations,
            );
            return false;
        }
        // CSP3 §6.1.4.2: when a CSP `frame-ancestors` directive is present,
        // `X-Frame-Options` is ignored.
        if csp.has_frame_ancestors() {
            return true;
        }
    }
    if !xfo_header.trim().is_empty() {
        return check_x_frame_options(&xfo_header, frame_u.as_ref(), &ancestors);
    }
    true
}

/// Redirect-safe CORS fetch for Worklet modules and Module Worker static imports.
/// Evaluates creator document CSP BEFORE the initial network request AND BEFORE
/// following every 3xx redirect hop (so blocked `swap-origin` redirects never
/// reach the blocked target URL).
#[allow(clippy::too_many_arguments)]
async fn op_csp_fetch_url_body(
    state: Rc<RefCell<OpState>>,
    url: String,
    csp_kind: String,
    credentials: String,
    headers_json: String,
    origin: String,
    referrer_pack: String,
) -> Result<String, String> {
    let fail_json = |csp_blocked: bool, status: u16, err: &str, final_url: &str| {
        Ok(serde_json::json!({
            "ok": false,
            "cspBlocked": csp_blocked,
            "status": status,
            "url": final_url,
            "contentType": "",
            "bodyBase64": "",
            "headers": {},
            "error": err,
        })
        .to_string())
    };
    let Ok(mut current_url) = Url::parse(&url) else {
        return fail_json(false, 0, "Invalid URL", &url);
    };
    let (doc_url_str, doc_referrer, http_client, proxy_url, cookie_jar, blocked_urls) = {
        let st = state.borrow();
        let shared = st.borrow::<SharedState>().clone();
        let gs = shared.borrow();
        let doc_u = gs.document.url();
        let doc_r = gs.document.referrer();
        let hc = gs.http_client.clone();
        let proxy = hc.as_ref().and_then(|c| c.proxy_url().map(str::to_string));
        let jar = gs.cookie_jar.clone();
        let blocked = gs.blocked_urls.clone();
        if !csp_kind.is_empty() && !gs.csp.borrow().is_empty() {
            let parsed_doc = Url::parse(&doc_u).ok();
            let ctx = ViolationCtx::simple(parsed_doc.as_ref(), &doc_u, &doc_r);
            let allowed =
                gs.csp
                    .borrow_mut()
                    .check_url_and_record(ctx, &csp_kind, &current_url, None, false);
            if !allowed {
                return fail_json(
                    true,
                    0,
                    "Blocked by Content Security Policy",
                    current_url.as_str(),
                );
            }
        }
        (doc_u, doc_r, hc, proxy, jar, blocked)
    };
    let doc_url = Url::parse(&doc_url_str).ok();
    let page_origin = if !origin.is_empty() {
        origin
    } else {
        doc_url
            .as_ref()
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_else(|| "null".to_string())
    };
    let creds = match credentials.as_str() {
        "omit" => FetchCredentials::Omit,
        "include" => FetchCredentials::Include,
        _ => FetchCredentials::SameOrigin,
    };
    let mut ref_segs = referrer_pack.split('\0');
    let ref_policy = ref_segs.next().unwrap_or("").to_string();
    let ref_init = ref_segs.next().unwrap_or("about:client").to_string();
    let extra_headers: HashMap<String, String> =
        serde_json::from_str(&headers_json).unwrap_or_default();

    let mut effective_origin = page_origin.clone();
    let mut cors_tainted = effective_origin == "null"
        || current_url.origin().ascii_serialization() != effective_origin;

    for _hop in 0..=FETCH_REDIRECT_LIMIT {
        if !matches!(current_url.scheme(), "http" | "https")
            || validate_fetch_url(&current_url).is_err()
            || blocked_urls
                .iter()
                .any(|pat| diting_net::url_pattern_matches(pat, current_url.as_str()))
        {
            return fail_json(false, 0, "Request URL blocked", current_url.as_str());
        }
        let client = match &http_client {
            Some(hc) => hc.request_client(current_url.as_str()).await,
            None => match select_request_client(current_url.as_str(), proxy_url.as_deref()).await {
                Ok(c) => c,
                Err(e) => return fail_json(false, 0, &e, current_url.as_str()),
            },
        };
        let mut req = client.get(current_url.as_str());
        for (k, v) in &extra_headers {
            if !k.starts_with("__diting_") {
                req = req.header(k.as_str(), v.as_str());
            }
        }
        req = req.header("Sec-Fetch-Mode", "cors");
        let cur_origin = current_url.origin().ascii_serialization();
        let is_cross = effective_origin == "null" || cur_origin != effective_origin;
        if is_cross {
            cors_tainted = true;
        }
        req = req.header("Origin", effective_origin.as_str());
        if let Some(du) = doc_url.as_ref() {
            let r = fetch_referer(&ref_policy, &ref_init, du, &current_url);
            if !r.is_empty() {
                req = req.header("Referer", r);
            }
        }
        let send_creds = match creds {
            FetchCredentials::Omit => false,
            FetchCredentials::Include => true,
            FetchCredentials::SameOrigin => {
                effective_origin != "null" && cur_origin == effective_origin
            }
        };
        if send_creds {
            if let Some(jar) = cookie_jar.as_ref() {
                let cookie_hdr = jar.get_cookie_header(&current_url);
                if !cookie_hdr.is_empty() {
                    req = req.header("Cookie", cookie_hdr);
                }
            }
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                return fail_json(
                    false,
                    0,
                    &format!("Network error: {e}"),
                    current_url.as_str(),
                )
            }
        };
        let status = resp.status().as_u16();
        let resp_headers = diting_net::collect_response_headers(resp.headers());
        let acao = combined_cors_header_value(resp.headers(), "access-control-allow-origin");
        let acac = combined_cors_header_value(resp.headers(), "access-control-allow-credentials");

        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = resp_headers.get("location").filter(|s| !s.is_empty()) {
                if cors_tainted && !cors_response_allows(creds, &effective_origin, &acao, &acac) {
                    return fail_json(false, 0, "CORS error on redirect", current_url.as_str());
                }
                let Ok(next_url) = current_url.join(loc) else {
                    return fail_json(false, 0, "Invalid redirect Location", current_url.as_str());
                };
                if !next_url.username().is_empty() || next_url.password().is_some() {
                    return fail_json(
                        false,
                        0,
                        "CORS redirect contains credentials",
                        next_url.as_str(),
                    );
                }
                if !csp_kind.is_empty() {
                    let allowed = {
                        let st = state.borrow();
                        let shared = st.borrow::<SharedState>().clone();
                        let gs = shared.borrow();
                        if gs.csp.borrow().is_empty() {
                            true
                        } else {
                            let ctx =
                                ViolationCtx::simple(doc_url.as_ref(), &doc_url_str, &doc_referrer);
                            gs.csp
                                .borrow_mut()
                                .check_url_and_record(ctx, &csp_kind, &next_url, None, true)
                        }
                    };
                    if !allowed {
                        return fail_json(
                            true,
                            0,
                            "Redirect blocked by Content Security Policy",
                            next_url.as_str(),
                        );
                    }
                }
                let next_origin = next_url.origin().ascii_serialization();
                if next_origin != cur_origin {
                    if cors_tainted && next_origin != effective_origin {
                        effective_origin = "null".to_string();
                    }
                    cors_tainted = true;
                }
                current_url = next_url;
                continue;
            }
        }

        if cors_tainted && !cors_response_allows(creds, &effective_origin, &acao, &acac) {
            return fail_json(false, 0, "CORS error", current_url.as_str());
        }
        let ct = resp_headers
            .get("content-type")
            .cloned()
            .unwrap_or_default();
        let bytes = match resp.bytes().await {
            Ok(b) => b.to_vec(),
            Err(e) => {
                return fail_json(
                    false,
                    status,
                    &format!("Body read error: {e}"),
                    current_url.as_str(),
                )
            }
        };
        return Ok(serde_json::json!({
            "ok": (200..=299).contains(&status),
            "cspBlocked": false,
            "status": status,
            "url": current_url.as_str(),
            "contentType": ct,
            "bodyBase64": BASE64.encode(&bytes),
            "headers": resp_headers,
            "error": "",
        })
        .to_string());
    }
    fail_json(false, 0, "Too many redirects", current_url.as_str())
}

fn op_csp_fetch_url_impl(info: *const v8::FunctionCallbackInfo) -> usize {
    let info = unsafe { &*info };
    let parts: v8::FunctionCallbackInfoParts<'_> = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let isolate = unsafe { v8::Isolate::ref_from_raw_isolate_ptr(&parts.isolate) };
    let mut scope_store = unsafe { v8::CallbackScope::new(info) };
    let scope = unsafe { std::pin::Pin::new_unchecked(&mut scope_store) };
    let mut scope = scope.init();
    let promise_id = to_i32_option(&args.get(0)).unwrap_or_default();
    let url = to_string(&mut scope, &args.get(1));
    let csp_kind = to_string(&mut scope, &args.get(2));
    let credentials = to_string(&mut scope, &args.get(3));
    let headers_json = to_string(&mut scope, &args.get(4));
    let origin = to_string(&mut scope, &args.get(5));
    let referrer_pack = to_string(&mut scope, &args.get(6));
    let opctx = unsafe {
        &*(v8::Local::<v8::External>::cast_unchecked(args.data()).value() as *const OpCtx)
    };
    let state = opctx.state.clone();
    let fut = async move {
        op_csp_fetch_url_body(
            state,
            url,
            csp_kind,
            credentials,
            headers_json,
            origin,
            referrer_pack,
        )
        .await
    };
    spawn_async_op(isolate, promise_id, fut);
    0
}

unsafe extern "C" fn op_csp_fetch_url_entry(info: *const v8::FunctionCallbackInfo) {
    op_csp_fetch_url_impl(info);
}

pub(super) fn op_csp_fetch_url_decl() -> OpDecl {
    let mut decl = OpDecl::new(
        "op_csp_fetch_url",
        6,
        op_csp_fetch_url_entry as _,
        op_csp_fetch_url_impl,
    );
    decl.is_async = true;
    decl
}

#[diting_op]
pub(super) fn op_sri_verify(
    #[string] payload: String,
    is_base64: bool,
    #[string] integrity: String,
) -> bool {
    if integrity.trim().is_empty() {
        return true;
    }
    if is_base64 {
        let Ok(bytes) = decode_b64_fast(&payload) else {
            return false;
        };
        verify_subresource_integrity(&bytes, &integrity)
    } else {
        verify_subresource_integrity(payload.as_bytes(), &integrity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_connect_csp_guard_decrements_on_drop_and_panic() {
        let before = SKIP_CONNECT_CSP_DEPTH.with(Cell::get);
        {
            let _g1 = SkipConnectCspGuard::enter();
            assert_eq!(SKIP_CONNECT_CSP_DEPTH.with(Cell::get), before + 1);
            let panicked = std::panic::catch_unwind(|| {
                let _g2 = SkipConnectCspGuard::enter();
                assert_eq!(SKIP_CONNECT_CSP_DEPTH.with(Cell::get), before + 2);
                panic!("unwind inside connect-skip guard");
            });
            assert!(panicked.is_err());
            assert_eq!(SKIP_CONNECT_CSP_DEPTH.with(Cell::get), before + 1);
        }
        assert_eq!(SKIP_CONNECT_CSP_DEPTH.with(Cell::get), before);
    }
}
