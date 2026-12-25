//! Built-in Model Context Protocol (MCP) JSON-RPC 2.0 stdio server (`diting mcp`).
//!
//! Dispatches tool calls directly into Diting's in-process Axum [`Router`] via
//! [`tower::ServiceExt::oneshot`] — zero TCP port required, zero Node.js
//! wrapper, and full reuse of the engine's session manager, V8 isolates,
//! cookie jar, stealth TLS stack, and native WebMCP runtime.
//!
//! Transport contract: newline-delimited JSON-RPC 2.0 on stdin/stdout.
//! All tracing/diagnostics MUST go to stderr (wired in `main.rs`).

use std::sync::Arc;

use axum::{Router, body::Body};
use futures::future::join_all;
use http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Semaphore;
use tower::ServiceExt;

const SUPPORTED_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";
const MAX_BATCH_FETCH_URLS: usize = 32;
const DEFAULT_BATCH_FETCH_CONCURRENCY: usize = 4;
const MAX_BATCH_FETCH_CONCURRENCY: usize = 8;

const SERVER_INSTRUCTIONS: &str = "\
Diting is a single-binary Rust + V8 web & information engine for AI agents (zero Chromium). \
Prefer `diting_fetch` and `diting_search` for stateless reads; use `diting_session_create` + \
`diting_session_snapshot` / `diting_session_click` / `diting_session_input` for interactive pages; \
check `diting_webmcp_list` and `diting_webmcp_call` on WebMCP-enabled pages to invoke structured \
tools directly; and use `diting_flow_run` to replay distilled local JSON flows at zero LLM tokens.";

/// Run the MCP stdio loop against the in-process router until stdin hits EOF.
pub(crate) async fn run(app: Router) -> anyhow::Result<()> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(reply) = handle_line(&app, trimmed).await {
            let mut bytes = serde_json::to_vec(&reply)?;
            bytes.push(b'\n');
            stdout.write_all(&bytes).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}

/// Process one raw JSON-RPC 2.0 line. Returns `None` for notifications (no `id`).
pub(crate) async fn handle_line(app: &Router, line: &str) -> Option<Value> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Some(rpc_error(Value::Null, -32700, format!("Parse error: {e}")));
        }
    };
    if let Value::Array(batch) = msg {
        if batch.is_empty() {
            return Some(rpc_error(
                Value::Null,
                -32600,
                "Invalid Request: empty batch".to_string(),
            ));
        }
        let mut out = Vec::with_capacity(batch.len());
        for item in batch {
            if let Some(resp) = handle_message(app, item).await {
                out.push(resp);
            }
        }
        return if out.is_empty() {
            None
        } else {
            Some(Value::Array(out))
        };
    }
    handle_message(app, msg).await
}

async fn handle_message(app: &Router, msg: Value) -> Option<Value> {
    let Some(obj) = msg.as_object() else {
        return Some(rpc_error(
            Value::Null,
            -32600,
            "Invalid Request: expected JSON object".to_string(),
        ));
    };

    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        // Response frames from client (no `method`) or malformed objects:
        // ignore silently if notification-like, else return Invalid Request.
        return id.map(|req_id| {
            rpc_error(
                req_id,
                -32600,
                "Invalid Request: missing string 'method'".to_string(),
            )
        });
    };

    // Notifications carry no `id` and must never receive a reply.
    let req_id = id?;

    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            let negotiated = if SUPPORTED_VERSIONS.contains(&requested) {
                requested
            } else {
                DEFAULT_PROTOCOL_VERSION
            };
            Some(rpc_ok(
                req_id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": {
                            "listChanged": false
                        }
                    },
                    "serverInfo": {
                        "name": "diting",
                        "title": "Diting",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": SERVER_INSTRUCTIONS
                }),
            ))
        }
        "ping" => Some(rpc_ok(req_id, json!({}))),
        "tools/list" => Some(rpc_ok(req_id, json!({ "tools": tool_definitions() }))),
        "resources/list" => Some(rpc_ok(req_id, json!({ "resources": [] }))),
        "resources/templates/list" => Some(rpc_ok(req_id, json!({ "resourceTemplates": [] }))),
        "prompts/list" => Some(rpc_ok(req_id, json!({ "prompts": [] }))),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(rpc_error(
                    req_id,
                    -32602,
                    "Invalid params: missing tool 'name'".to_string(),
                ));
            };
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !args.is_object() {
                return Some(rpc_error(
                    req_id,
                    -32602,
                    "Invalid params: 'arguments' must be a JSON object".to_string(),
                ));
            }
            match dispatch_tool(app, name, args).await {
                ToolOutcome::Ok(text) => Some(rpc_ok(
                    req_id,
                    json!({
                        "content": [{ "type": "text", "text": text }],
                        "isError": false
                    }),
                )),
                ToolOutcome::ToolError(msg) => Some(rpc_ok(
                    req_id,
                    json!({
                        "content": [{ "type": "text", "text": msg }],
                        "isError": true
                    }),
                )),
                ToolOutcome::InvalidParams(msg) => Some(rpc_error(req_id, -32602, msg)),
            }
        }
        _ => Some(rpc_error(
            req_id,
            -32601,
            format!("Method not found: {method}"),
        )),
    }
}

enum ToolOutcome {
    Ok(String),
    ToolError(String),
    InvalidParams(String),
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error(id: Value, code: i64, message: String) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

fn valid_session_id(args: &Value) -> Result<&str, ToolOutcome> {
    let sid = args
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ToolOutcome::InvalidParams("missing required string 'session_id'".to_string())
        })?;
    if sid.len() > 128
        || !sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(ToolOutcome::InvalidParams(format!(
            "invalid 'session_id': {sid:?}"
        )));
    }
    Ok(sid)
}

async fn oneshot_json(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> Result<(StatusCode, Value), String> {
    let mut builder = Request::builder().method(method).uri(uri);
    let req_body = if let Some(payload) = body {
        builder = builder.header(http::header::CONTENT_TYPE, "application/json");
        let raw = serde_json::to_vec(&payload).map_err(|e| format!("encode request: {e}"))?;
        Body::from(raw)
    } else {
        Body::empty()
    };
    let req = builder
        .body(req_body)
        .map_err(|e| format!("build request {uri}: {e}"))?;

    let resp = app
        .clone()
        .oneshot(req)
        .await
        .map_err(|e| format!("router error: {e}"))?;
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .map_err(|e| format!("read response body: {e}"))?
        .to_bytes();
    let val = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    Ok((status, val))
}

fn finish_http(res: Result<(StatusCode, Value), String>) -> ToolOutcome {
    match res {
        Ok((status, val)) => {
            let text = match &val {
                Value::String(s) => s.clone(),
                other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
            };
            if status.is_success() {
                ToolOutcome::Ok(text)
            } else {
                ToolOutcome::ToolError(format!("HTTP {}: {text}", status.as_u16()))
            }
        }
        Err(e) => ToolOutcome::ToolError(e),
    }
}

async fn dispatch_fetch_batch(app: &Router, args: Value, urls_val: &Value) -> ToolOutcome {
    let Some(arr) = urls_val.as_array() else {
        return ToolOutcome::InvalidParams("'urls' must be an array of strings".to_string());
    };
    if arr.is_empty() || arr.len() > MAX_BATCH_FETCH_URLS {
        return ToolOutcome::InvalidParams(format!(
            "'urls' must contain between 1 and {MAX_BATCH_FETCH_URLS} non-empty strings"
        ));
    }
    let mut urls = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let Some(u) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return ToolOutcome::InvalidParams(format!("'urls[{idx}]' must be a non-empty string"));
        };
        urls.push(u.to_string());
    }
    let concurrency = args
        .get("concurrency")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, MAX_BATCH_FETCH_CONCURRENCY))
        .unwrap_or(DEFAULT_BATCH_FETCH_CONCURRENCY);
    let mut base = args.as_object().cloned().unwrap_or_default();
    base.remove("url");
    base.remove("urls");
    base.remove("concurrency");
    let base = Arc::new(base);
    let sem = Arc::new(Semaphore::new(concurrency));

    let futs = urls.into_iter().map(|u| {
        let sem = Arc::clone(&sem);
        let base = Arc::clone(&base);
        async move {
            let _permit = sem.acquire_owned().await.ok();
            let mut item = (*base).clone();
            item.insert("url".to_string(), Value::String(u.clone()));
            match oneshot_json(app, Method::POST, "/fetch", Some(Value::Object(item))).await {
                Ok((status, val)) if status.is_success() => json!({
                    "url": u,
                    "ok": true,
                    "status": status.as_u16(),
                    "data": val,
                }),
                Ok((status, val)) => json!({
                    "url": u,
                    "ok": false,
                    "status": status.as_u16(),
                    "error": val,
                }),
                Err(e) => json!({
                    "url": u,
                    "ok": false,
                    "error": e,
                }),
            }
        }
    });
    let results = join_all(futs).await;
    let ok_count = results
        .iter()
        .filter(|r| r.get("ok").and_then(Value::as_bool) == Some(true))
        .count();
    let payload = json!({
        "count": results.len(),
        "ok": ok_count,
        "failed": results.len() - ok_count,
        "results": results,
    });
    ToolOutcome::Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
}

async fn dispatch_tool(app: &Router, name: &str, args: Value) -> ToolOutcome {
    match name {
        "diting_health" => finish_http(oneshot_json(app, Method::GET, "/health", None).await),
        "diting_fetch" => {
            let has_url = args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            if let Some(urls_val) = args.get("urls").filter(|v| !v.is_null()).cloned() {
                if has_url {
                    return ToolOutcome::InvalidParams(
                        "provide either 'url' or 'urls', not both".to_string(),
                    );
                }
                return dispatch_fetch_batch(app, args, &urls_val).await;
            }
            if !has_url {
                return ToolOutcome::InvalidParams(
                    "missing required string 'url' (or non-empty array 'urls')".to_string(),
                );
            }
            finish_http(oneshot_json(app, Method::POST, "/fetch", Some(args)).await)
        }
        "diting_download" => {
            if args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .is_none_or(str::is_empty)
            {
                return ToolOutcome::InvalidParams("missing required string 'url'".to_string());
            }
            finish_http(oneshot_json(app, Method::POST, "/download", Some(args)).await)
        }
        "diting_search" => {
            if args
                .get("q")
                .and_then(Value::as_str)
                .map(str::trim)
                .is_none_or(str::is_empty)
            {
                return ToolOutcome::InvalidParams("missing required string 'q'".to_string());
            }
            finish_http(oneshot_json(app, Method::POST, "/search", Some(args)).await)
        }
        "diting_map" => {
            if args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .is_none_or(str::is_empty)
            {
                return ToolOutcome::InvalidParams("missing required string 'url'".to_string());
            }
            finish_http(oneshot_json(app, Method::POST, "/v1/map", Some(args)).await)
        }
        "diting_session_create" => {
            finish_http(oneshot_json(app, Method::POST, "/session/create", Some(args)).await)
        }
        "diting_session_navigate" => {
            let sid = match valid_session_id(&args) {
                Ok(s) => s,
                Err(e) => return e,
            };
            let Some(url) = args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ToolOutcome::InvalidParams("missing required string 'url'".to_string());
            };
            finish_http(
                oneshot_json(
                    app,
                    Method::POST,
                    &format!("/session/{sid}/navigate"),
                    Some(json!({ "url": url })),
                )
                .await,
            )
        }
        "diting_session_snapshot" => {
            let sid = match valid_session_id(&args) {
                Ok(s) => s,
                Err(e) => return e,
            };
            finish_http(
                oneshot_json(app, Method::GET, &format!("/session/{sid}/snapshot"), None).await,
            )
        }
        "diting_session_click" => {
            let sid = match valid_session_id(&args) {
                Ok(s) => s,
                Err(e) => return e,
            };
            let mut payload = serde_json::Map::new();
            if let Some(idx) = args.get("index") {
                payload.insert("index".into(), idx.clone());
            }
            if let Some(r) = args.get("ref") {
                payload.insert("ref".into(), r.clone());
            }
            if payload.is_empty() {
                return ToolOutcome::InvalidParams(
                    "provide either 'index' (integer) or 'ref' (e.g. 'e1')".to_string(),
                );
            }
            finish_http(
                oneshot_json(
                    app,
                    Method::POST,
                    &format!("/session/{sid}/click"),
                    Some(Value::Object(payload)),
                )
                .await,
            )
        }
        "diting_session_input" => {
            let sid = match valid_session_id(&args) {
                Ok(s) => s,
                Err(e) => return e,
            };
            let Some(text) = args.get("text").and_then(Value::as_str) else {
                return ToolOutcome::InvalidParams("missing required string 'text'".to_string());
            };
            let mut payload = serde_json::Map::new();
            payload.insert("text".into(), Value::String(text.to_string()));
            if let Some(idx) = args.get("index") {
                payload.insert("index".into(), idx.clone());
            }
            if let Some(r) = args.get("ref") {
                payload.insert("ref".into(), r.clone());
            }
            if let Some(ev) = args.get("events") {
                payload.insert("events".into(), ev.clone());
            }
            if !payload.contains_key("index") && !payload.contains_key("ref") {
                return ToolOutcome::InvalidParams(
                    "provide either 'index' (integer) or 'ref' (e.g. 'e1')".to_string(),
                );
            }
            finish_http(
                oneshot_json(
                    app,
                    Method::POST,
                    &format!("/session/{sid}/input"),
                    Some(Value::Object(payload)),
                )
                .await,
            )
        }
        "diting_session_eval" => {
            let sid = match valid_session_id(&args) {
                Ok(s) => s,
                Err(e) => return e,
            };
            let Some(script) = args.get("script").and_then(Value::as_str) else {
                return ToolOutcome::InvalidParams("missing required string 'script'".to_string());
            };
            let mut payload = json!({ "script": script });
            if let Some(ms) = args.get("timeout_ms").and_then(Value::as_u64) {
                payload["timeout_ms"] = json!(ms);
            }
            finish_http(
                oneshot_json(
                    app,
                    Method::POST,
                    &format!("/session/{sid}/eval"),
                    Some(payload),
                )
                .await,
            )
        }
        "diting_session_verdict" => {
            let sid = match valid_session_id(&args) {
                Ok(s) => s,
                Err(e) => return e,
            };
            finish_http(
                oneshot_json(app, Method::GET, &format!("/session/{sid}/verdict"), None).await,
            )
        }
        "diting_session_close" => {
            let sid = match valid_session_id(&args) {
                Ok(s) => s,
                Err(e) => return e,
            };
            finish_http(
                oneshot_json(app, Method::POST, &format!("/session/{sid}/close"), None).await,
            )
        }
        "diting_webmcp_list" => {
            let sid = match valid_session_id(&args) {
                Ok(s) => s,
                Err(e) => return e,
            };
            match crate::session::webmcp_bridge::list_tools(sid, true).await {
                Ok(val) => ToolOutcome::Ok(json!({ "result": val }).to_string()),
                Err(e) => ToolOutcome::ToolError(e.to_string()),
            }
        }
        "diting_webmcp_call" => {
            let sid = match valid_session_id(&args) {
                Ok(s) => s,
                Err(e) => return e,
            };
            let Some(tool_name) = args
                .get("tool_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ToolOutcome::InvalidParams(
                    "missing required string 'tool_name'".to_string(),
                );
            };
            let input = args.get("input").cloned().unwrap_or_else(|| json!({}));
            if !input.is_object() {
                return ToolOutcome::InvalidParams(
                    "'input' must be a JSON object when provided".to_string(),
                );
            }
            let timeout_ms = args
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(15_000)
                .clamp(500, 120_000);
            match crate::session::webmcp_bridge::call_tool(sid, tool_name, &input, timeout_ms).await
            {
                Ok(val) => ToolOutcome::Ok(json!({ "result": val }).to_string()),
                Err(e) => ToolOutcome::ToolError(e.to_string()),
            }
        }
        "diting_flow_run" => {
            if args.get("flow").is_none() && args.get("name").is_none() {
                return ToolOutcome::InvalidParams(
                    "provide either 'flow' (inline flow object) or 'name' (saved local flow name)"
                        .to_string(),
                );
            }
            finish_http(oneshot_json(app, Method::POST, "/flow/run", Some(args)).await)
        }
        _ => ToolOutcome::InvalidParams(format!("Unknown tool: {name}")),
    }
}

fn tool_definitions() -> Value {
    let mut tools = match json!([
        {
            "name": "diting_health",
            "description": "Report Diting engine version, commit, embedded V8 version, RSS memory, and enabled build capabilities.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            },
            "annotations": {
                "title": "Engine Health",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "diting_fetch",
            "description": "Fetch one web page ('url') or a batch of up to 32 pages concurrently ('urls') with tiered rendering (fast HTTP or built-in V8 SPA execution, zero Chromium) and return clean Markdown, text, or HTML, with optional JS global extraction and XHR capture.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Target HTTP/HTTPS URL to fetch (provide either 'url' or 'urls')." },
                    "urls": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Batch of up to 32 HTTP/HTTPS URLs to fetch concurrently in input order (mutually exclusive with 'url')."
                    },
                    "concurrency": { "type": "integer", "description": "Max concurrent fetches when 'urls' is used (default 4, clamped to 1..=8)." },
                    "format": { "type": "string", "enum": ["markdown", "citations", "text", "html"], "description": "Output format (default: markdown; 'citations' folds inline links into numbered [text][1] references to cut body tokens)." },
                    "selector": { "type": "string", "description": "Optional CSS selector to scope extracted content." },
                    "exclude_selectors": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional CSS selectors whose matching subtrees are dropped before Markdown conversion (e.g. [\".sidebar\", \".ads\"])."
                    },
                    "reference_links": { "type": "boolean", "description": "Fold inline Markdown links into numbered [text][1] citations and return a deduplicated 'references' array." },
                    "chunks": { "type": "boolean", "description": "Also split returned Markdown into heading-aware RAG chunks ('chunks' array)." },
                    "chunk_max_chars": { "type": "integer", "description": "Max characters per chunk when chunks=true (default 2000)." },
                    "tables": { "type": "boolean", "description": "Also extract HTML <table> elements as structured JSON ('tables' array)." },
                    "render_tier": { "type": "string", "enum": ["auto", "http", "browser"], "description": "auto (default) upgrades from HTTP to V8 only if JS rendering is needed." },
                    "wait_until": { "type": "string", "enum": ["domcontentloaded", "load", "networkidle", "domstable", "done"], "description": "Explicit page readiness condition." },
                    "wait_secs": { "type": "integer", "description": "Optional explicit post-readiness settle wait in seconds (clamped to 60s)." },
                    "wait_ms": { "type": "integer", "description": "Optional explicit post-readiness settle wait in milliseconds (clamped to 60000ms; overrides wait_secs)." },
                    "timeout_ms": { "type": "integer", "description": "Overall deadline budget in milliseconds." },
                    "max_chars": { "type": "integer", "description": "Maximum characters returned (default 50000; 0 = unlimited)." },
                    "full_document": { "type": "boolean", "description": "Skip main-content landmark pruning and convert the full document (default false)." },
                    "sanitize": { "type": "boolean", "description": "Strip prompt-injection carriers from content (default true)." },
                    "auto_bypass_challenge": { "type": "boolean", "description": "Automatically wait out in-page JS/WAF interstitials when detected (default true)." },
                    "use_proxy": { "type": "boolean", "description": "Route traffic through DITING_PROXY if configured (default false)." },
                    "layout": { "type": "boolean", "description": "Force a layout pass and include page geometry in 'layout' (default false)." },
                    "disable_css": { "type": "boolean", "description": "Skip external stylesheet network fetches during browser-tier navigation (default false)." },
                    "viewport": {
                        "type": "object",
                        "description": "Optional browser viewport override ({width, height} in CSS px) for IntersectionObserver / virtualized lists.",
                        "properties": {
                            "width": { "type": "integer" },
                            "height": { "type": "integer" }
                        },
                        "required": ["width", "height"]
                    },
                    "resources": { "type": "boolean", "description": "Prefetch page image/media subresource metadata in 'resources' (default false)." },
                    "js_extract": {
                        "type": "object",
                        "description": "Optional JS expression evaluated after page settle.",
                        "properties": {
                            "expression": { "type": "string" },
                            "timeout_ms": { "type": "integer" }
                        },
                        "required": ["expression"]
                    },
                    "capture_xhr": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Capture background XHR/fetch bodies matching these URL substrings (empty array captures all)."
                    }
                }
            },
            "annotations": {
                "title": "Fetch Page",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            }
        },
        {
            "name": "diting_download",
            "description": "Stream-download an HTTP/HTTPS file (images, videos, archives, documents) to Diting's download directory and return its local path, content_type, size_bytes, and SHA-256.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Target HTTP/HTTPS URL to download." },
                    "filename": { "type": "string", "description": "Optional explicit output filename (default: Content-Disposition or URL tail)." },
                    "dir": { "type": "string", "description": "Optional relative subdirectory under Diting's download directory." },
                    "resume": { "type": "boolean", "description": "Resume an existing partial download via HTTP Range when supported (default false)." },
                    "use_proxy": { "type": "boolean", "description": "Route through DITING_PROXY if configured (default false)." },
                    "cookies": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional Set-Cookie-style strings scoped to the target host."
                    }
                },
                "required": ["url"]
            },
            "annotations": {
                "title": "Download File",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            }
        },
        {
            "name": "diting_search",
            "description": "Meta-search the web across 21 built-in engines (Google, Bing, DuckDuckGo, Baidu, GitHub, Reddit, arXiv, Wikipedia, etc.) with zero API keys required.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "q": { "type": "string", "description": "Search query string." },
                    "max_results": { "type": "integer", "description": "Maximum results to return (default 10)." },
                    "fetch_top": { "type": "integer", "description": "Optionally fetch full Markdown for the top N results (default 0)." },
                    "engines": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of engine names (e.g. [\"duckduckgo\", \"bing\"]). Empty uses all eligible engines."
                    },
                    "language": { "type": "string", "description": "Preferred language tag (e.g. 'en-US' or 'zh-CN')." },
                    "time_range": { "type": "string", "enum": ["day", "week", "month", "year"], "description": "Optional freshness filter." }
                },
                "required": ["q"]
            },
            "annotations": {
                "title": "Meta-Search Web",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            }
        },
        {
            "name": "diting_map",
            "description": "Discover all URLs on a website via robots.txt, sitemap.xml, and live page link extraction (Firecrawl /v1/map compatible) with optional substring filtering.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Seed HTTP/HTTPS URL of the site to map." },
                    "search": { "type": "string", "description": "Optional case-insensitive substring filter for discovered URLs." },
                    "limit": { "type": "integer", "description": "Maximum URLs to return (default 500, max 5000)." },
                    "ignoreSitemap": { "type": "boolean", "description": "Skip robots.txt / sitemap.xml discovery (default false)." },
                    "sitemapOnly": { "type": "boolean", "description": "Only read sitemaps without fetching the seed page (default false)." },
                    "includeSubdomains": { "type": "boolean", "description": "Include subdomains of the seed host (default false)." }
                },
                "required": ["url"]
            },
            "annotations": {
                "title": "Map Website URLs",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            }
        }
    ]) {
        Value::Array(items) => items,
        _ => Vec::new(),
    };
    if let Value::Array(rest) = json!([
        {
            "name": "diting_session_create",
            "description": "Create a stateful V8 browser session (persistent cookies, Web Storage, native WebMCP enabled) and optionally navigate to an initial URL.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Optional initial URL to navigate to." },
                    "ttl_secs": { "type": "integer", "description": "Idle TTL in seconds (60..3600, default 480)." },
                    "use_proxy": { "type": "boolean", "description": "Route traffic through DITING_PROXY if configured." }
                }
            },
            "annotations": {
                "title": "Create Browser Session",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            }
        },
        {
            "name": "diting_session_navigate",
            "description": "Navigate an existing session to a new URL while keeping cookies and session state.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Session ID returned by diting_session_create." },
                    "url": { "type": "string", "description": "Destination URL." }
                },
                "required": ["session_id", "url"]
            },
            "annotations": {
                "title": "Navigate Session",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            }
        },
        {
            "name": "diting_session_snapshot",
            "description": "Capture a compact, token-efficient interactive snapshot of the session page (visible text + numbered actionable refs like e1, e2 — no screenshots needed).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Session ID." }
                },
                "required": ["session_id"]
            },
            "annotations": {
                "title": "Snapshot Session DOM",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "diting_session_click",
            "description": "Click an interactive element in a session using its snapshot ref (e.g. 'e3') or numeric index.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Session ID." },
                    "ref": { "type": "string", "description": "Actionable element ref from diting_session_snapshot (e.g. 'e1')." },
                    "index": { "type": "integer", "description": "Numeric interactive element index from snapshot." }
                },
                "required": ["session_id"]
            },
            "annotations": {
                "title": "Click Element",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            }
        },
        {
            "name": "diting_session_input",
            "description": "Type text into an input, textarea, or contenteditable element identified by snapshot ref or index.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Session ID." },
                    "ref": { "type": "string", "description": "Actionable element ref from diting_session_snapshot (e.g. 'e2')." },
                    "index": { "type": "integer", "description": "Numeric interactive element index." },
                    "text": { "type": "string", "description": "Text to enter." },
                    "events": { "type": "string", "enum": ["full"], "description": "Optional 'full' for per-character keydown/keypress/input/keyup events." }
                },
                "required": ["session_id", "text"]
            },
            "annotations": {
                "title": "Type Input Text",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            }
        },
        {
            "name": "diting_session_eval",
            "description": "Evaluate JavaScript inside a live session's V8 isolate (automatically awaits Promises) and return the JSON result.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Session ID." },
                    "script": { "type": "string", "description": "JavaScript expression or async IIFE to evaluate." },
                    "timeout_ms": { "type": "integer", "description": "Evaluation timeout in milliseconds (default 5000, max 120000)." }
                },
                "required": ["session_id", "script"]
            },
            "annotations": {
                "title": "Evaluate Page JS",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            }
        },
        {
            "name": "diting_session_verdict",
            "description": "Inspect deterministic engine signals for a session (landed / login / captcha / challenge / empty, HTTP status, console errors) without running page scripts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Session ID." }
                },
                "required": ["session_id"]
            },
            "annotations": {
                "title": "Session Verdict",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "diting_session_close",
            "description": "Close an active browser session and release its V8 isolate and memory.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Session ID to close." }
                },
                "required": ["session_id"]
            },
            "annotations": {
                "title": "Close Session",
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "diting_webmcp_list",
            "description": "Discover native W3C WebMCP tools exposed by the current session page (both imperative document.modelContext.registerTool and declarative <form toolname> HTML forms).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Session ID navigated to a WebMCP-enabled page." }
                },
                "required": ["session_id"]
            },
            "annotations": {
                "title": "List Page WebMCP Tools",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "diting_webmcp_call",
            "description": "Invoke a discovered native W3C WebMCP tool directly on the current session page with typed JSON arguments and return its structured output.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Session ID." },
                    "tool_name": { "type": "string", "description": "WebMCP tool name from diting_webmcp_list." },
                    "input": { "type": "object", "description": "JSON arguments matching the tool's inputSchema." },
                    "timeout_ms": { "type": "integer", "description": "Invocation timeout in ms (default 15000)." }
                },
                "required": ["session_id", "tool_name"]
            },
            "annotations": {
                "title": "Call Page WebMCP Tool",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            }
        },
        {
            "name": "diting_flow_run",
            "description": "Replay a private local JSON flow deterministically at zero LLM tokens and return structured saved outputs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Saved local flow name from Diting's workflow directory." },
                    "flow": { "type": "object", "description": "Inline flow document JSON (alternative to 'name')." },
                    "vars": { "type": "object", "description": "Template variables substituted into the flow." },
                    "session_id": { "type": "string", "description": "Optional existing session ID to reuse." },
                    "max_steps": { "type": "integer", "description": "Optional step cap (1..100000)." }
                }
            },
            "annotations": {
                "title": "Run Local Flow",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            }
        }
    ]) {
        tools.extend(rest);
    }
    Value::Array(tools)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_router() -> Router {
        crate::build_core_router()
    }

    #[tokio::test]
    async fn mcp_initialize_ping_and_notifications() {
        let app = test_router();

        // Negotiate supported protocol version
        let init = handle_line(
            &app,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
        )
        .await
        .expect("initialize returns response");
        assert_eq!(init["id"], 1);
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(init["result"]["serverInfo"]["name"], "diting");
        assert_eq!(
            init["result"]["serverInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );

        // Notification must not produce a reply
        let notif = handle_line(
            &app,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        )
        .await;
        assert!(notif.is_none());

        // Ping returns empty object
        let ping = handle_line(&app, r#"{"jsonrpc":"2.0","id":"p1","method":"ping"}"#)
            .await
            .expect("ping returns response");
        assert_eq!(ping["id"], "p1");
        assert_eq!(ping["result"], json!({}));
    }

    #[tokio::test]
    async fn mcp_tools_list_health_and_guards() {
        let app = test_router();

        let list = handle_line(&app, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .await
            .expect("tools/list returns response");
        let tools = list["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 16);
        assert!(tools.iter().any(|t| t["name"] == "diting_fetch"));
        assert!(tools.iter().any(|t| t["name"] == "diting_download"));
        assert!(tools.iter().any(|t| t["name"] == "diting_webmcp_list"));
        assert!(tools.iter().any(|t| t["name"] == "diting_webmcp_call"));

        // In-process health tool call
        let health = handle_line(
            &app,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"diting_health","arguments":{}}}"#,
        )
        .await
        .expect("health tool call returns response");
        assert_eq!(health["result"]["isError"], false);
        let text = health["result"]["content"][0]["text"]
            .as_str()
            .expect("text content");
        let parsed: Value = serde_json::from_str(text).expect("valid health json");
        assert_eq!(parsed["status"], "ok");
        assert_eq!(parsed["engine"], "diting");

        // Path traversal session_id is rejected before reaching the router
        let bad_sid = handle_line(
            &app,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"diting_session_snapshot","arguments":{"session_id":"../accounts"}}}"#,
        )
        .await
        .expect("invalid session_id returns error");
        assert_eq!(bad_sid["error"]["code"], -32602);

        // Unknown tool returns -32602
        let unknown = handle_line(
            &app,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"does_not_exist","arguments":{}}}"#,
        )
        .await
        .expect("unknown tool returns error");
        assert_eq!(unknown["error"]["code"], -32602);

        // Parse error returns -32700
        let parse_err = handle_line(&app, "{not valid json")
            .await
            .expect("parse error");
        assert_eq!(parse_err["error"]["code"], -32700);
    }

    #[tokio::test]
    async fn mcp_session_webmcp_and_snapshot_roundtrip() {
        let _net = crate::server::test_util::net_env_guard();
        let html = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\r\n",
            "<!doctype html><html><body>",
            "<h1>WebMCP Store</h1>",
            "<form toolname='find_item' tooldescription='Find items'>",
            "<input name='query' type='text'>",
            "<button type='submit'>Search</button>",
            "</form>",
            "<script>",
            "document.modelContext.registerTool({",
            "  name: 'echo_msg',",
            "  description: 'Echo a message',",
            "  inputSchema: { type: 'object', properties: { text: { type: 'string' } } },",
            "  execute: async (input) => ({ echoed: input.text })",
            "});",
            "</script></body></html>"
        );
        let (port, _hits) = crate::server::test_util::recording_server(&[("GET /", html)]);
        let url = format!("http://127.0.0.1:{port}/");
        let app = test_router();

        // 1. Create session navigated to local WebMCP page
        let create_req = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "diting_session_create",
                "arguments": { "url": url }
            }
        });
        let created = handle_line(&app, &create_req.to_string())
            .await
            .expect("session create reply");
        assert_eq!(
            created["result"]["isError"], false,
            "create failed: {created}"
        );
        let created_json: Value = serde_json::from_str(
            created["result"]["content"][0]["text"]
                .as_str()
                .expect("text"),
        )
        .expect("json");
        let sid = created_json["session_id"]
            .as_str()
            .expect("session_id")
            .to_string();

        // 2. Discover both imperative + declarative WebMCP tools
        let list_req = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "diting_webmcp_list",
                "arguments": { "session_id": sid }
            }
        });
        let listed = handle_line(&app, &list_req.to_string())
            .await
            .expect("webmcp list reply");
        assert_eq!(listed["result"]["isError"], false, "list failed: {listed}");
        let list_body: Value = serde_json::from_str(
            listed["result"]["content"][0]["text"]
                .as_str()
                .expect("text"),
        )
        .expect("json");
        let names: Vec<&str> = list_body["result"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(
            names.contains(&"echo_msg"),
            "missing imperative tool: {names:?}"
        );
        assert!(
            names.contains(&"find_item"),
            "missing declarative form tool: {names:?}"
        );

        // 3. Call imperative async WebMCP tool
        let call_req = json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "diting_webmcp_call",
                "arguments": {
                    "session_id": sid,
                    "tool_name": "echo_msg",
                    "input": { "text": "hello mcp" }
                }
            }
        });
        let called = handle_line(&app, &call_req.to_string())
            .await
            .expect("webmcp call reply");
        assert_eq!(called["result"]["isError"], false, "call failed: {called}");
        let call_body: Value = serde_json::from_str(
            called["result"]["content"][0]["text"]
                .as_str()
                .expect("text"),
        )
        .expect("json");
        assert_eq!(call_body["result"]["echoed"], "hello mcp");

        // 4. Snapshot session
        let snap_req = json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "diting_session_snapshot",
                "arguments": { "session_id": sid }
            }
        });
        let snapped = handle_line(&app, &snap_req.to_string())
            .await
            .expect("snapshot reply");
        assert_eq!(
            snapped["result"]["isError"], false,
            "snapshot failed: {snapped}"
        );

        // 5. Close session cleanly
        let close_req = json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": {
                "name": "diting_session_close",
                "arguments": { "session_id": sid }
            }
        });
        let closed = handle_line(&app, &close_req.to_string())
            .await
            .expect("close reply");
        assert_eq!(closed["result"]["isError"], false, "close failed: {closed}");
    }

    #[tokio::test]
    async fn mcp_download_tool_roundtrip_and_guards() {
        let _net = crate::server::test_util::net_env_guard();
        let app = test_router();

        // Missing url returns -32602
        let missing = handle_line(
            &app,
            r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"diting_download","arguments":{}}}"#,
        )
        .await
        .expect("missing url reply");
        assert_eq!(missing["error"]["code"], -32602);

        // Minimal valid 1x1 PNG bytes served over local HTTP
        let png_bytes: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let body_vec = png_bytes.to_vec();
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await;
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body_vec.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&body_vec).await;
            }
        });

        let sub = format!("mcp-dl-test-{}", std::process::id());
        let dl_req = json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {
                "name": "diting_download",
                "arguments": {
                    "url": format!("http://127.0.0.1:{port}/pixel.png"),
                    "dir": sub
                }
            }
        });
        let reply = handle_line(&app, &dl_req.to_string())
            .await
            .expect("download reply");
        assert_eq!(
            reply["result"]["isError"], false,
            "download failed: {reply}"
        );
        let parsed: Value = serde_json::from_str(
            reply["result"]["content"][0]["text"]
                .as_str()
                .expect("text"),
        )
        .expect("json");
        assert_eq!(parsed["size_bytes"], png_bytes.len());
        assert_eq!(parsed["content_type"], "image/png");
        let saved_path = std::path::PathBuf::from(parsed["path"].as_str().expect("path"));
        assert_eq!(std::fs::read(&saved_path).unwrap(), png_bytes);
        let _ = std::fs::remove_file(&saved_path);
        if let Some(parent) = saved_path.parent() {
            let _ = std::fs::remove_dir(parent);
        }
        server.abort();
    }

    #[tokio::test]
    async fn mcp_fetch_batch_urls_preserves_order_and_guards() {
        let _net = crate::server::test_util::net_env_guard();
        let app = test_router();

        // Missing both url and urls -> -32602
        let missing = handle_line(
            &app,
            r#"{"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"name":"diting_fetch","arguments":{}}}"#,
        )
        .await
        .expect("missing reply");
        assert_eq!(missing["error"]["code"], -32602);

        // Empty urls array -> -32602
        let empty = handle_line(
            &app,
            r#"{"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":"diting_fetch","arguments":{"urls":[]}}}"#,
        )
        .await
        .expect("empty reply");
        assert_eq!(empty["error"]["code"], -32602);

        // Both url and urls -> -32602
        let both = handle_line(
            &app,
            r#"{"jsonrpc":"2.0","id":32,"method":"tools/call","params":{"name":"diting_fetch","arguments":{"url":"http://127.0.0.1/a","urls":["http://127.0.0.1/b"]}}}"#,
        )
        .await
        .expect("both reply");
        assert_eq!(both["error"]["code"], -32602);

        // Local HTTP server serving 3 distinct pages
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            for _ in 0..3 {
                if let Ok((mut sock, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 1024];
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let body = format!(
                            "<!doctype html><html><head><title>Doc {path}</title></head><body>\
                             <main><article><h1>Page {path}</h1>\
                             <p>Detailed article content for {path}. Diting fetches multiple URLs \
                             concurrently in one MCP tool call while preserving input order and \
                             isolating per-URL failures so agents avoid repetitive round-trips.</p>\
                             <p>Additional paragraph ensuring plain-HTTP tier-0 extraction has \
                             plenty of body text to pass the SPA shell heuristic cleanly.</p>\
                             </article></main></body></html>"
                        );
                        let resp = if path == "/missing" {
                            "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found".to_string()
                        } else {
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        };
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            }
        });

        let u1 = format!("http://127.0.0.1:{port}/one");
        let u2 = format!("http://127.0.0.1:{port}/missing");
        let u3 = format!("http://127.0.0.1:{port}/three");
        let req = json!({
            "jsonrpc": "2.0",
            "id": 33,
            "method": "tools/call",
            "params": {
                "name": "diting_fetch",
                "arguments": {
                    "urls": [u1, u2, u3],
                    "concurrency": 2,
                    "render_tier": "http"
                }
            }
        });
        let reply = handle_line(&app, &req.to_string())
            .await
            .expect("batch reply");
        assert_eq!(reply["result"]["isError"], false, "batch failed: {reply}");
        let parsed: Value = serde_json::from_str(
            reply["result"]["content"][0]["text"]
                .as_str()
                .expect("text"),
        )
        .expect("json");
        assert_eq!(parsed["count"], 3, "parsed: {parsed}");
        assert_eq!(parsed["ok"], 2, "parsed: {parsed}");
        assert_eq!(parsed["failed"], 1, "parsed: {parsed}");
        let items = parsed["results"].as_array().expect("results array");
        assert_eq!(items.len(), 3);
        assert!(items[0]["url"].as_str().unwrap().ends_with("/one"));
        assert_eq!(items[0]["ok"], true);
        assert!(
            items[0]["data"]["content"]
                .as_str()
                .unwrap()
                .contains("/one")
        );
        assert!(items[1]["url"].as_str().unwrap().ends_with("/missing"));
        assert_eq!(items[1]["ok"], false);
        assert!(items[2]["url"].as_str().unwrap().ends_with("/three"));
        assert_eq!(items[2]["ok"], true);
        assert!(
            items[2]["data"]["content"]
                .as_str()
                .unwrap()
                .contains("/three")
        );
        server.abort();
    }
}
