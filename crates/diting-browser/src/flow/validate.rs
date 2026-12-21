//! Security and input-size guards for flow navigation and session creation.

use serde_json::{json, Value};

const MAX_FLOW_COOKIES: usize = 512;
const MAX_FLOW_COOKIE_BYTES: usize = 8192;
const MAX_FLOW_STORAGE_BYTES: usize = 512 * 1024;

/// Enforce URL scheme/SSRF, robots.txt, and per-domain rate limits for a flow URL.
pub(super) async fn validate_nav_guards(url: &str, context: &str) -> Result<(), String> {
    crate::server::validate_nav_url(url, false).map_err(|e| format!("{context}: {e}"))?;
    crate::robots::assert_allowed(url)
        .await
        .map_err(|e| format!("{context}: {e}"))?;
    crate::rate::check_domain(url).map_err(|e| format!("{context}: {e}"))?;
    Ok(())
}

/// Validate a flow's `create` block (`url`, `cookies`, `storage`) and return
/// the validated `(cookies, storage)` pair or a structured failure payload.
pub(super) async fn validate_create_inputs(
    c: &Value,
) -> Result<(Vec<String>, Option<Value>), Value> {
    let fail = |reason: String| {
        json!({
            "status": "failed",
            "session_id": Value::Null,
            "failed_step": 0,
            "reason": reason,
            "steps_done": 0,
            "saved": {},
        })
    };
    if let Some(u) = c
        .get("url")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        if let Err(reason) = validate_nav_guards(u, "create.url").await {
            return Err(fail(reason));
        }
    }
    let cookies: Vec<String> = c
        .get("cookies")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if cookies.len() > MAX_FLOW_COOKIES
        || cookies.iter().any(|ck| {
            ck.len() > MAX_FLOW_COOKIE_BYTES || crate::server::validation::has_control_chars(ck)
        })
    {
        return Err(fail(
            "create.cookies: invalid or oversized cookies".to_string(),
        ));
    }
    let storage = c.get("storage").filter(|v| v.is_object()).cloned();
    if let Some(ref st) = storage {
        if serde_json::to_string(st)
            .map(|s| s.len() > MAX_FLOW_STORAGE_BYTES)
            .unwrap_or(true)
        {
            return Err(fail(
                "create.storage exceeds maximum allowed size".to_string(),
            ));
        }
    }
    Ok((cookies, storage))
}
