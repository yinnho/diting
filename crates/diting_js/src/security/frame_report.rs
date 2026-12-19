//! W3C Reporting API (`Report-To` / `Reporting-Endpoints`) endpoint resolution
//! and HTTP wire payload builders for `frame-ancestors` CSP violation reports.

use url::Url;

use super::{strip_url_for_report, CspViolation};

/// Resolve a named reporting endpoint from `Reporting-Endpoints` (RFC 8941) or
/// legacy `Report-To` JSON group header.
pub(crate) fn resolve_report_to_endpoint(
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

/// Format HTTP POST `(endpoint_url, content_type, json_body)` tuples for
/// `frame-ancestors` CSP reports (CSP3 §5.3 + §6.1.4).
pub(crate) fn build_frame_ancestors_report_posts(
    frame_url: Option<&Url>,
    frame_url_str: &str,
    status_code: u16,
    disposition: &'static str,
    reporting_endpoints: &str,
    report_to_hdr: &str,
    violations: &[CspViolation],
) -> Vec<(String, &'static str, String)> {
    let doc_uri = frame_url
        .map(strip_url_for_report)
        .unwrap_or_else(|| frame_url_str.to_string());
    let mut posts: Vec<(String, &'static str, String)> = Vec::new();
    for v in violations {
        if let Some(ep_name) = v.report_to.as_deref().filter(|s| !s.is_empty()) {
            if let Some(ep_url) =
                resolve_report_to_endpoint(ep_name, reporting_endpoints, report_to_hdr, frame_url)
            {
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
    posts
}
