//! Sync ops exposing `crate::security` (CSP, SRI, CORP, `X-Frame-Options`,
//! violation reporting, eval/WASM gates, and Trusted Types CSP checks) to
//! native WebIDL shims (`fetch`, `XMLHttpRequest`, `WebSocket`, `EventSource`,
//! `sendBeacon`, dynamic `<script>`, `<link>`, `<style>`, `<iframe>`, `<meta>`,
//! `eval`/`Function`/`WebAssembly`, and `trustedTypes`).

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use diting_ops::diting_op;
use diting_runtime::state::OpState;
use url::Url;

use super::SharedState;
use crate::security::{
    check_x_frame_options, verify_subresource_integrity, CspPolicyList, ViolationCtx,
};

const MAX_CSP_META_BYTES: usize = 64 * 1024;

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
    if gs.csp.borrow().is_empty() {
        return true;
    }
    let doc_url_str = gs.document.url();
    let referrer = gs.document.referrer();
    let doc_url = Url::parse(&doc_url_str).ok();
    let target = match Url::parse(&url) {
        Ok(u) => u,
        Err(_) => match doc_url.as_ref().and_then(|du| du.join(&url).ok()) {
            Some(u) => u,
            None => return false,
        },
    };
    let (base_kind, is_redirect) = match kind.strip_suffix(":redirect") {
        Some(k) => (k, true),
        None => (kind.as_str(), false),
    };
    let nonce_opt = (!nonce.is_empty()).then_some(nonce.as_str());
    let ctx = ViolationCtx {
        doc_url: doc_url.as_ref(),
        doc_uri: &doc_url_str,
        referrer: &referrer,
        source_file: "",
        line: 0,
        col: 0,
    };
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
    let doc_url_str = gs.document.url();
    let referrer = gs.document.referrer();
    let doc_url = Url::parse(&doc_url_str).ok();
    let (source_file, line, col, actual_source) = split_callsite_prefix(&source);
    let nonce_opt = (!nonce.is_empty()).then_some(nonce.as_str());
    let ctx = ViolationCtx {
        doc_url: doc_url.as_ref(),
        doc_uri: &doc_url_str,
        referrer: &referrer,
        source_file,
        line,
        col,
    };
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
    let doc_url_str = gs.document.url();
    let referrer = gs.document.referrer();
    let doc_url = Url::parse(&doc_url_str).ok();
    let (source_file, line, col, actual_val) = split_callsite_prefix(&nonce_or_sample);
    let ctx = ViolationCtx {
        doc_url: doc_url.as_ref(),
        doc_uri: &doc_url_str,
        referrer: &referrer,
        source_file,
        line,
        col,
    };
    let mut csp = gs.csp.borrow_mut();
    if matches!(
        kind.as_str(),
        "script-attr" | "style-attr" | "inline-script" | "inline-style"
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
    let (base_kind, is_redirect) = match kind.strip_suffix(":redirect") {
        Some(k) => (k, true),
        None => (kind.as_str(), false),
    };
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
    let doc_url_str = gs.document.url();
    let referrer = gs.document.referrer();
    let doc_url = Url::parse(&doc_url_str).ok();
    let (source_file, line, col, actual_sample) = split_callsite_prefix(&sample);
    let ctx = ViolationCtx {
        doc_url: doc_url.as_ref(),
        doc_uri: &doc_url_str,
        referrer: &referrer,
        source_file,
        line,
        col,
    };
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
    let doc_url_str = gs.document.url();
    let referrer = gs.document.referrer();
    let doc_url = Url::parse(&doc_url_str).ok();
    let ctx = ViolationCtx {
        doc_url: doc_url.as_ref(),
        doc_uri: &doc_url_str,
        referrer: &referrer,
        source_file: &source_file,
        line,
        col,
    };
    let mut csp = gs.csp.borrow_mut();
    csp.record_tt_sink_violation(ctx, &sink_name, &value_sample)
}

#[diting_op]
pub(super) fn op_csp_tt_policy_check(
    state: &OpState,
    #[string] policy_name: String,
    is_dup: bool,
) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    if gs.csp.borrow().is_empty() {
        return true;
    }
    let doc_url_str = gs.document.url();
    let referrer = gs.document.referrer();
    let doc_url = Url::parse(&doc_url_str).ok();
    let (source_file, line, col, actual_name) = split_callsite_prefix(&policy_name);
    let ctx = ViolationCtx {
        doc_url: doc_url.as_ref(),
        doc_uri: &doc_url_str,
        referrer: &referrer,
        source_file,
        line,
        col,
    };
    let mut csp = gs.csp.borrow_mut();
    csp.check_tt_policy_create(ctx, actual_name, is_dup)
}

#[diting_op]
#[string]
pub(super) fn op_csp_check_policy(
    #[string] policy_header: String,
    #[string] base_url: String,
    #[string] kind: String,
    #[string] target_url: String,
) -> String {
    if policy_header.trim().is_empty() {
        return String::new();
    }
    let Ok(target) = Url::parse(&target_url) else {
        return String::new();
    };
    let doc_url = Url::parse(&base_url).ok();
    let mut csp = CspPolicyList::default();
    csp.add_header_value(&policy_header);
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

#[diting_op]
pub(super) fn op_csp_allows_framing(
    #[string] csp_header: String,
    #[string] xfo_header: String,
    #[string] frame_url: String,
    #[string] ancestors_json: String,
) -> bool {
    let frame_u = Url::parse(&frame_url).ok();
    let ancestors: Vec<String> = serde_json::from_str(&ancestors_json).unwrap_or_default();
    if !csp_header.trim().is_empty() {
        let mut csp = CspPolicyList::default();
        csp.add_header_value(&csp_header);
        if !csp.allows_frame_ancestors(frame_u.as_ref(), &ancestors) {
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
        let cleaned: String = payload
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        let Ok(bytes) = BASE64.decode(cleaned) else {
            return false;
        };
        verify_subresource_integrity(&bytes, &integrity)
    } else {
        verify_subresource_integrity(payload.as_bytes(), &integrity)
    }
}
