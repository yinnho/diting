//! Engine-side HTTP request step (`op: "http"`) for flows.
//!
//! Runs out-of-page so credentials never touch page JS or a session network
//! log, while riding the same posture as `/fetch`: per-domain quota gate,
//! shared SSRF deny-set, dynamic auto-proxy racing/failover (`diting_net::hedge`),
//! and a fresh cookie-less client per step with redirects disabled.

use base64::Engine as _;
use diting::diting_net::client::ssrf::{
    apply_auto_proxy_vet_to_plan, pre_vet_auto_proxy_host, AutoProxyVet,
};
use diting::diting_net::client::validate_url;
use diting::diting_net::hedge::{
    is_failover_worthy, plan_auto_hop, race_or_failover, record_hop_outcome, HopPlan,
};
use diting::diting_net::{self, CookieJar, HttpClient};
use serde_json::{json, Map, Value};
use std::str::FromStr;

use super::subst::{json_interpolate, substitute};

/// Execute one flow `op: "http"` step.
///
/// Takes RAW (pre-substitution) args: everything except `json` goes through
/// text substitution, while `json` gets whole-leaf value interpolation.
pub(super) async fn exec_http_step(a: &Value, vars: &Map<String, Value>) -> Result<Value, String> {
    let mut raw = a.clone();
    let json_arg = raw.as_object_mut().and_then(|m| m.remove("json"));
    let text = substitute(&raw, vars).map_err(|e| format!("http: {e}"))?;

    let url_str = super::str_arg(&text, "url", "http")?;
    let method_str = text
        .get("method")
        .and_then(|v| v.as_str())
        .unwrap_or("GET")
        .to_ascii_uppercase();
    let method = diting_net::wire::Method::from_str(&method_str)
        .map_err(|_| format!("http: unsupported method {method_str:?}"))?;
    crate::rate::check_domain(&url_str).map_err(|e| format!("http: {e}"))?;
    let url: url::Url = url_str
        .parse()
        .map_err(|e| format!("http: bad url {url_str:?}: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "http: unsupported scheme {:?} (only http/https)",
            url.scheme()
        ));
    }
    let allow_private = diting_net::env_allows_private_network();
    validate_url(&url, allow_private).map_err(|e| format!("http: {e}"))?;

    let step_timeout = std::time::Duration::from_millis(
        text.get("timeout_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(30_000)
            .clamp(1_000, 120_000),
    );
    let (body_bytes, content_type) = build_request_body(&text, json_arg, vars)?;
    let extra_headers: Vec<(String, String)> = text
        .get("headers")
        .and_then(|v| v.as_object())
        .map(|hs| {
            hs.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect()
        })
        .unwrap_or_default();

    let use_proxy = text
        .get("use_proxy")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let env_proxy = crate::config::proxy_from_env();
    let hop_plan = resolve_http_step_plan(
        &url,
        &method,
        use_proxy,
        env_proxy.as_deref(),
        allow_private,
    )
    .await?;

    let build_req = |rc: &diting_net::wire::Client| {
        let mut req = rc
            .request(method.clone(), url.clone())
            .timeout(step_timeout);
        if let Some(ref bytes) = body_bytes {
            req = req.body(bytes.clone());
        }
        if let Some(ref ct) = content_type {
            req = req.header(diting_net::wire::header::CONTENT_TYPE, ct.as_str());
        }
        for (k, v) in &extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        req
    };

    let mut resp = match hop_plan {
        HopPlan::Single { via_proxy } => {
            let rc = build_leg_client(
                &url_str,
                via_proxy.then_some(env_proxy.as_deref()).flatten(),
            )
            .await;
            build_req(&rc)
                .send()
                .await
                .map_err(|e| format!("http: send: {e}"))?
        }
        HopPlan::FailoverOnly { primary_via_proxy }
        | HopPlan::Hedge {
            primary_via_proxy, ..
        } => {
            let hedge_delay = match hop_plan {
                HopPlan::Hedge { hedge_delay, .. } => Some(hedge_delay),
                _ => None,
            };
            let primary_proxy = primary_via_proxy.then_some(env_proxy.as_deref()).flatten();
            let backup_proxy = (!primary_via_proxy)
                .then_some(env_proxy.as_deref())
                .flatten();
            let primary_rc = build_leg_client(&url_str, primary_proxy).await;
            let backup_rc = build_leg_client(&url_str, backup_proxy).await;
            let outcome = race_or_failover(
                primary_via_proxy,
                hedge_delay,
                build_req(&primary_rc).send(),
                || build_req(&backup_rc).send(),
                is_failover_worthy,
            )
            .await
            .map_err(|e| format!("http: send: {e}"))?;
            record_hop_outcome(url.as_str(), hop_plan, outcome.via_proxy, outcome.ttfb_ms);
            outcome.value
        }
    };

    // Start the body-read deadline AFTER response headers arrive so a failover
    // backup leg that connects after the primary timed out gets a full budget.
    let body_deadline = tokio::time::Instant::now() + step_timeout;
    let status = resp.status().as_u16();
    // Multi-value headers fold with ", " (the same folding rule the CDP face
    // picked up for obscura#913); keys lowercase as HTTP/2 sends them.
    let mut headers = Map::new();
    for (k, v) in resp.headers() {
        let key = k.as_str().to_string();
        let val = v.to_str().unwrap_or("").to_string();
        if let Some(Value::String(prev)) = headers.get_mut(&key) {
            prev.push_str(", ");
            prev.push_str(&val);
        } else {
            headers.insert(key, json!(val));
        }
    }
    // Streaming response cap (obscura#581 family discipline): abort while
    // streaming instead of buffering a runaway body whole before checking.
    const HTTP_STEP_MAX_BODY: usize = 8 * 1024 * 1024;
    let mut bytes = Vec::new();
    loop {
        let chunk_res = tokio::time::timeout_at(body_deadline, resp.chunk())
            .await
            .map_err(|_| "http: response body timed out".to_string())?;
        match chunk_res.map_err(|e| format!("http: read body: {e}"))? {
            Some(chunk) => {
                if bytes.len().saturating_add(chunk.len()) > HTTP_STEP_MAX_BODY {
                    return Err(format!(
                        "http: response body exceeds the {HTTP_STEP_MAX_BODY}-byte step cap"
                    ));
                }
                bytes.extend_from_slice(&chunk);
            }
            None => break,
        }
    }
    let body = String::from_utf8_lossy(&bytes).into_owned();
    let json = serde_json::from_str::<Value>(&body).ok();
    Ok(json!({
        "status": status,
        "headers": Value::Object(headers),
        "body": body,
        "json": json,
    }))
}

pub(super) async fn resolve_http_step_plan(
    url: &url::Url,
    method: &diting_net::wire::Method,
    use_proxy: bool,
    env_proxy: Option<&str>,
    allow_private: bool,
) -> Result<HopPlan, String> {
    if use_proxy {
        if env_proxy.is_none() {
            return Ok(HopPlan::Single { via_proxy: false });
        }
        if !allow_private {
            match pre_vet_auto_proxy_host(url, false).await {
                AutoProxyVet::Blocked(reason) => return Err(format!("http: {reason}")),
                AutoProxyVet::DeferredDns => {
                    return Err(
                        "http: SSRF blocked before proxy: local DNS could not verify target host (set DITING_ALLOW_PRIVATE_NETWORK=1 to override)"
                            .to_string(),
                    );
                }
                AutoProxyVet::Allowed => {}
            }
        }
        return Ok(HopPlan::Single { via_proxy: true });
    }

    let is_idempotent = matches!(
        *method,
        diting_net::wire::Method::GET | diting_net::wire::Method::HEAD
    );
    let plan = plan_auto_hop(url.as_str(), is_idempotent, env_proxy.is_some());
    if matches!(plan, HopPlan::Single { via_proxy: false }) {
        return Ok(plan);
    }
    let vet = pre_vet_auto_proxy_host(url, allow_private).await;
    apply_auto_proxy_vet_to_plan(plan, vet).map_err(|e| format!("http: {e}"))
}

async fn build_leg_client(url_str: &str, proxy: Option<&str>) -> diting_net::wire::Client {
    let mut client =
        HttpClient::with_full_options(std::sync::Arc::new(CookieJar::new()), proxy, false);
    client.emulate_chrome = true;
    if proxy.is_some() {
        client.request_client(url_str).await
    } else {
        client.direct_request_client().await
    }
}

fn build_request_body(
    text: &Value,
    json_arg: Option<Value>,
    vars: &Map<String, Value>,
) -> Result<(Option<Vec<u8>>, Option<String>), String> {
    const MAX_HTTP_REQ_BODY: usize = 32 * 1024 * 1024;
    if let Some(jv) = json_arg {
        let body_val = json_interpolate(&jv, vars).map_err(|e| format!("http: {e}"))?;
        let body_text =
            serde_json::to_string(&body_val).map_err(|e| format!("http: json body: {e}"))?;
        if body_text.len() > MAX_HTTP_REQ_BODY {
            return Err(format!(
                "http: json body exceeds {MAX_HTTP_REQ_BODY}-byte cap"
            ));
        }
        return Ok((
            Some(body_text.into_bytes()),
            Some("application/json".to_string()),
        ));
    }
    if let Some(parts) = text.get("multipart").and_then(|v| v.as_array()) {
        const MAX_MULTIPART_PARTS: usize = 64;
        const MAX_MULTIPART_BODY: usize = 32 * 1024 * 1024;
        if parts.is_empty() {
            return Err("http: multipart must be a non-empty array".into());
        }
        if parts.len() > MAX_MULTIPART_PARTS {
            return Err(format!(
                "http: multipart has {} parts (max {MAX_MULTIPART_PARTS})",
                parts.len()
            ));
        }
        let escape_param = |s: &str| {
            s.replace('\r', "%0D")
                .replace('\n', "%0A")
                .replace('\0', "%00")
                .replace('"', "%22")
        };
        let boundary = format!("diting-flow-{}", uuid::Uuid::new_v4().simple());
        let mut body: Vec<u8> = Vec::new();
        for (i, p) in parts.iter().enumerate() {
            let name = p
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("http: multipart part {i} has no name"))?;
            let bytes: Vec<u8> = if let Some(b64) = p.get("content_base64").and_then(|v| v.as_str())
            {
                base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| format!("http: multipart part {i} ({name:?}): bad base64: {e}"))?
            } else if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                t.as_bytes().to_vec()
            } else {
                return Err(format!(
                    "http: multipart part {i} ({name:?}) has neither content_base64 nor text"
                ));
            };
            let part_ct = p
                .get("content_type")
                .and_then(|v| v.as_str())
                .unwrap_or("application/octet-stream");
            if part_ct.contains(['\r', '\n', '\0']) {
                return Err(format!(
                    "http: multipart part {i} ({name:?}) content_type contains CR/LF or NUL"
                ));
            }
            let safe_name = escape_param(name);
            let mut head =
                format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{safe_name}\"");
            if let Some(f) = p.get("filename").and_then(|v| v.as_str()) {
                let safe_f = escape_param(f);
                head.push_str(&format!("; filename=\"{safe_f}\""));
            }
            head.push_str(&format!("\r\nContent-Type: {part_ct}\r\n\r\n"));
            if body
                .len()
                .saturating_add(head.len())
                .saturating_add(bytes.len())
                .saturating_add(boundary.len() + 16)
                > MAX_MULTIPART_BODY
            {
                return Err(format!(
                    "http: multipart body exceeds {MAX_MULTIPART_BODY}-byte cap"
                ));
            }
            body.extend_from_slice(head.as_bytes());
            body.extend_from_slice(&bytes);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        return Ok((
            Some(body),
            Some(format!("multipart/form-data; boundary={boundary}")),
        ));
    }
    if let Some(b) = text.get("body").and_then(|v| v.as_str()) {
        if b.len() > MAX_HTTP_REQ_BODY {
            return Err(format!("http: body exceeds {MAX_HTTP_REQ_BODY}-byte cap"));
        }
        return Ok((Some(b.as_bytes().to_vec()), None));
    }
    Ok((None, None))
}
