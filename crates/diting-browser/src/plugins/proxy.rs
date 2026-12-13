//! Streaming HTTP reverse proxy, introspection handlers (`GET /plugins`,
//! `GET /plugins/:id/docs`), and search-provider dispatch for Diting plugins.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use uuid::Uuid;

use super::manifest::PluginRoute;
use super::supervisor::{
    PluginManager, PluginSlot, HDR_BYPASS_PLUGIN, HDR_HOST_TOKEN, HDR_PLUGIN_TOKEN,
};

/// Axum middleware that intercepts requests matching a registered plugin route
/// and streams them to the plugin process. Requests carrying both a valid
/// `X-Diting-Host-Token` and `X-Diting-Bypass-Plugin: 1` skip plugin routing so
/// overriding plugins can safely delegate back to built-in handlers.
pub async fn proxy_middleware(
    State(mgr): State<Arc<PluginManager>>,
    req: Request,
    next: Next,
) -> Response {
    if mgr.slots.is_empty() {
        return next.run(req).await;
    }

    let bypass_requested = req
        .headers()
        .get(HDR_BYPASS_PLUGIN)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if bypass_requested {
        let host_tok = req
            .headers()
            .get(HDR_HOST_TOKEN)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if mgr.is_valid_host_token(host_tok) {
            return next.run(req).await;
        }
    }

    let method = req.method().as_str();
    let path = req.uri().path();
    let Some((slot, route)) = mgr.match_route(method, path) else {
        return next.run(req).await;
    };

    forward_to_plugin(&mgr, &slot, &route, req).await
}

fn bad_gateway(plugin_id: &str, detail: impl Into<String>) -> Response {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "error": "plugin_unavailable",
            "plugin": plugin_id,
            "detail": detail.into(),
        })),
    )
        .into_response()
}

async fn forward_to_plugin(
    mgr: &PluginManager,
    slot: &Arc<PluginSlot>,
    route: &PluginRoute,
    req: Request,
) -> Response {
    let port = match mgr.ensure_running(slot).await {
        Ok(p) => p,
        Err(err) => return bad_gateway(&slot.spec.manifest.id, err),
    };

    let stream = match TcpStream::connect(("127.0.0.1", port)).await {
        Ok(s) => s,
        Err(err) => {
            return bad_gateway(
                &slot.spec.manifest.id,
                format!("connect 127.0.0.1:{port}: {err}"),
            )
        }
    };
    let io = TokioIo::new(stream);
    let (mut sender, conn) = match hyper::client::conn::http1::handshake(io).await {
        Ok(pair) => pair,
        Err(err) => {
            return bad_gateway(
                &slot.spec.manifest.id,
                format!("http1 handshake failed: {err}"),
            )
        }
    };
    tokio::spawn(async move {
        if let Err(err) = conn.await {
            tracing::debug!("plugin proxy connection ended: {err}");
        }
    });

    let (mut parts, body) = req.into_parts();
    parts.headers.remove(HeaderName::from_static("host"));
    parts
        .headers
        .remove(HeaderName::from_static(HDR_HOST_TOKEN));
    parts
        .headers
        .remove(HeaderName::from_static(HDR_BYPASS_PLUGIN));
    if let Ok(hv) = HeaderValue::from_str(&format!("127.0.0.1:{port}")) {
        parts.headers.insert(HeaderName::from_static("host"), hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&slot.plugin_token) {
        parts
            .headers
            .insert(HeaderName::from_static(HDR_PLUGIN_TOKEN), hv);
    }
    let req_id = Uuid::new_v4().simple().to_string();
    if let Ok(hv) = HeaderValue::from_str(&req_id) {
        parts
            .headers
            .insert(HeaderName::from_static("x-diting-request-id"), hv);
    }

    let path_and_query = parts
        .uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    if let Ok(uri) = path_and_query.parse() {
        parts.uri = uri;
    }

    let out_req = hyper::Request::from_parts(parts, body);
    let timeout = Duration::from_secs(route.timeout_secs);
    match tokio::time::timeout(timeout, sender.send_request(out_req)).await {
        Ok(Ok(resp)) => {
            let (resp_parts, resp_body) = resp.into_parts();
            Response::from_parts(resp_parts, Body::new(resp_body))
        }
        Ok(Err(err)) => bad_gateway(&slot.spec.manifest.id, format!("upstream error: {err}")),
        Err(_) => (
            StatusCode::GATEWAY_TIMEOUT,
            Json(json!({
                "error": "plugin_timeout",
                "plugin": slot.spec.manifest.id,
                "timeout_secs": route.timeout_secs,
            })),
        )
            .into_response(),
    }
}

/// `GET /plugins`: transparent inventory of all loaded plugins.
pub async fn plugins_list_handler(State(mgr): State<Arc<PluginManager>>) -> impl IntoResponse {
    let mut list = Vec::with_capacity(mgr.slots.len());
    for slot in &mgr.slots {
        let status = slot.status_label().await;
        let last_exit_code = slot.last_exit_code_snapshot().await;
        let last_error = slot.last_error_snapshot().await;
        let restart_count = slot
            .restart_count
            .load(std::sync::atomic::Ordering::Relaxed);
        let m = &slot.spec.manifest;
        list.push(json!({
            "id": m.id,
            "version": m.version,
            "description": m.description,
            "protocol_version": m.protocol_version,
            "activation": m.activation,
            "status": status,
            "restart_count": restart_count,
            "last_exit_code": last_exit_code,
            "last_error": last_error,
            "binary_sha256": slot.spec.binary_sha256,
            "routes": m.routes,
            "search_providers": m.search_providers,
            "has_docs": slot.spec.readme_path.is_some(),
        }));
    }
    Json(json!({ "plugins": list }))
}

/// `GET /plugins/:id/docs`: read-only Markdown docs declared by a plugin.
pub async fn plugin_docs_handler(
    State(mgr): State<Arc<PluginManager>>,
    Path(id): Path<String>,
) -> Response {
    let Some(slot) = mgr.slots.iter().find(|s| s.spec.manifest.id == id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "plugin_not_found", "plugin": id })),
        )
            .into_response();
    };
    let Some(ref path) = slot.spec.readme_path else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "plugin_docs_not_found", "plugin": id })),
        )
            .into_response();
    };
    match tokio::fs::read_to_string(path).await {
        Ok(md) => (
            StatusCode::OK,
            [(
                HeaderName::from_static("content-type"),
                HeaderValue::from_static("text/markdown; charset=utf-8"),
            )],
            md,
        )
            .into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "plugin_docs_unreadable", "detail": err.to_string() })),
        )
            .into_response(),
    }
}

/// Dispatch a search query to a plugin implementing `POST /_plugin/search`.
pub async fn search_via_plugin(
    mgr: &PluginManager,
    provider: &str,
    query: &str,
    limit: usize,
    params: Value,
) -> Result<Value, String> {
    let slot = mgr
        .find_search_provider(provider)
        .ok_or_else(|| format!("no plugin provides search engine '{provider}'"))?;
    let port = mgr.ensure_running(&slot).await?;
    let stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|e| format!("connect plugin '{}': {e}", slot.spec.manifest.id))?;
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|e| format!("handshake plugin '{}': {e}", slot.spec.manifest.id))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let payload = serde_json::to_vec(&json!({
        "provider": provider,
        "query": query,
        "limit": limit,
        "params": params,
    }))
    .map_err(|e| e.to_string())?;
    let req = hyper::Request::builder()
        .method("POST")
        .uri("/_plugin/search")
        .header("host", format!("127.0.0.1:{port}"))
        .header("content-type", "application/json")
        .header(HDR_PLUGIN_TOKEN, &slot.plugin_token)
        .body(Full::new(Bytes::from(payload)))
        .map_err(|e| e.to_string())?;
    const MAX_PLUGIN_SEARCH_BODY_BYTES: usize = 16 * 1024 * 1024;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let resp = tokio::time::timeout_at(deadline, sender.send_request(req))
        .await
        .map_err(|_| format!("plugin '{}' search timed out", slot.spec.manifest.id))?
        .map_err(|e| format!("plugin '{}' search error: {e}", slot.spec.manifest.id))?;
    let status = resp.status();
    let bytes = tokio::time::timeout_at(
        deadline,
        Limited::new(resp.into_body(), MAX_PLUGIN_SEARCH_BODY_BYTES).collect(),
    )
    .await
    .map_err(|_| format!("plugin '{}' search body timed out", slot.spec.manifest.id))?
    .map_err(|e| format!("plugin '{}' search body error: {e}", slot.spec.manifest.id))?
    .to_bytes();
    if !status.is_success() {
        return Err(format!(
            "plugin '{}' search returned HTTP {status}",
            slot.spec.manifest.id
        ));
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("invalid search JSON: {e}"))
}
