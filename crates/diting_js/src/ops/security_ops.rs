//! Sync ops exposing `crate::security` (CSP, SRI, CORP, `X-Frame-Options`) to
//! native WebIDL shims (`fetch`, `XMLHttpRequest`, `WebSocket`, dynamic
//! `<script>`, dynamic `<link rel="stylesheet">`, `<style>`, `<iframe>`, and
//! dynamically inserted `<meta http-equiv="Content-Security-Policy">`).

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use diting_ops::diting_op;
use diting_runtime::state::OpState;
use url::Url;

use super::SharedState;
use crate::security::{check_x_frame_options, verify_subresource_integrity, CspPolicyList};

const MAX_CSP_META_BYTES: usize = 64 * 1024;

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
pub(super) fn op_csp_allows_url(
    state: &OpState,
    #[string] kind: String,
    #[string] url: String,
    #[string] nonce: String,
) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let csp = gs.csp.borrow();
    if csp.is_empty() {
        return true;
    }
    let Ok(target) = Url::parse(&url) else {
        return false;
    };
    let doc_url = Url::parse(&gs.document.url()).ok();
    let nonce_opt = (!nonce.is_empty()).then_some(nonce.as_str());
    match kind.as_str() {
        "script" => csp.allows_external_script(doc_url.as_ref(), &target, nonce_opt),
        "script-dynamic" => csp.allows_dynamic_script(doc_url.as_ref(), &target, nonce_opt),
        "style" => csp.allows_external_style(doc_url.as_ref(), &target, nonce_opt),
        "connect" => csp.allows_connect(doc_url.as_ref(), &target),
        "worker" => csp.allows_worker(doc_url.as_ref(), &target),
        _ => true,
    }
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
    let csp = gs.csp.borrow();
    if csp.is_empty() {
        return true;
    }
    let nonce_opt = (!nonce.is_empty()).then_some(nonce.as_str());
    match kind.as_str() {
        "script" => csp.allows_inline_script(&source, nonce_opt),
        "style" => csp.allows_inline_style(&source, nonce_opt),
        _ => true,
    }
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
