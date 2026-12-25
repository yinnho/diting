//! Streaming HTTP reverse proxy, introspection handlers (`GET /plugins`,
//! `GET /plugins/:id/docs`), and search-provider dispatch for Diting plugins.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Body as HttpBody, Bytes, Frame};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use uuid::Uuid;

use super::manifest::PluginRoute;
use super::supervisor::{
    HDR_BYPASS_PLUGIN, HDR_HOST_TOKEN, HDR_PLUGIN_TOKEN, InFlightGuard, PluginManager, PluginSlot,
};

/// Wraps a streamed plugin response body so a stalled upstream cannot hold open
/// connections past `route.timeout_secs`, while keeping `InFlightGuard` alive
/// until streaming finishes so `reap_idle` will not kill the plugin mid-response.
struct DeadlineBody {
    inner: hyper::body::Incoming,
    sleep: Pin<Box<tokio::time::Sleep>>,
    _in_flight: InFlightGuard,
}

impl HttpBody for DeadlineBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if self.sleep.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "plugin response body exceeded route timeout",
            ))));
        }
        match Pin::new(&mut self.inner).poll_frame(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Ok(frame))) => Poll::Ready(Some(Ok(frame))),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(std::io::Error::other(err)))),
        }
    }
}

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
    let in_flight = slot.acquire_in_flight();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(route.timeout_secs);
    let timeout_resp = || {
        (
            StatusCode::GATEWAY_TIMEOUT,
            Json(json!({
                "error": "plugin_timeout",
                "plugin": slot.spec.manifest.id,
                "timeout_secs": route.timeout_secs,
            })),
        )
            .into_response()
    };

    let port = match tokio::time::timeout_at(deadline, mgr.ensure_running(slot)).await {
        Ok(Ok(p)) => p,
        Ok(Err(err)) => return bad_gateway(&slot.spec.manifest.id, err),
        Err(_) => return timeout_resp(),
    };

    let stream =
        match tokio::time::timeout_at(deadline, TcpStream::connect(("127.0.0.1", port))).await {
            Ok(Ok(s)) => s,
            Ok(Err(err)) => {
                return bad_gateway(
                    &slot.spec.manifest.id,
                    format!("connect 127.0.0.1:{port}: {err}"),
                );
            }
            Err(_) => return timeout_resp(),
        };
    let io = TokioIo::new(stream);
    let (mut sender, conn) =
        match tokio::time::timeout_at(deadline, hyper::client::conn::http1::handshake(io)).await {
            Ok(Ok(pair)) => pair,
            Ok(Err(err)) => {
                return bad_gateway(
                    &slot.spec.manifest.id,
                    format!("http1 handshake failed: {err}"),
                );
            }
            Err(_) => return timeout_resp(),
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
    // Strip RFC 9110 §7.6.1 hop-by-hop headers plus any headers nominated by
    // the incoming Connection header and proxy credentials before forwarding.
    let conn_nominated: Vec<HeaderName> = parts
        .headers
        .get_all(HeaderName::from_static("connection"))
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .filter_map(|tok| HeaderName::from_bytes(tok.trim().as_bytes()).ok())
        .collect();
    for nominated in conn_nominated {
        parts.headers.remove(&nominated);
    }
    for hop in [
        "connection",
        "keep-alive",
        "proxy-connection",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailers",
        "transfer-encoding",
        "upgrade",
    ] {
        parts.headers.remove(HeaderName::from_static(hop));
    }
    // Never forward the host's master DITING_TOKEN bearer/query secret to an
    // out-of-process plugin — inspect EVERY Authorization header (not just the
    // first) so multi-header requests cannot smuggle the host token.
    let expected_host_tok = crate::auth::token_from_env().ok().flatten();
    if let Some(ref secret) = expected_host_tok {
        let kept_auth: Vec<HeaderValue> = parts
            .headers
            .get_all(axum::http::header::AUTHORIZATION)
            .iter()
            .filter(|v| {
                !v.to_str()
                    .ok()
                    .and_then(|s| s.split_once(' '))
                    .is_some_and(|(scheme, tok)| {
                        scheme.eq_ignore_ascii_case("bearer")
                            && crate::auth::token_eq(tok.trim(), secret)
                    })
            })
            .cloned()
            .collect();
        parts.headers.remove(axum::http::header::AUTHORIZATION);
        for hv in kept_auth {
            parts.headers.append(axum::http::header::AUTHORIZATION, hv);
        }
    }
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

    let cleaned_pq = strip_host_token_query(
        parts
            .uri
            .path_and_query()
            .map(|pq| pq.as_str())
            .unwrap_or("/"),
        expected_host_tok.as_deref(),
    );
    if let Ok(uri) = cleaned_pq.parse() {
        parts.uri = uri;
    }

    let out_req = hyper::Request::from_parts(parts, body);
    match tokio::time::timeout_at(deadline, sender.send_request(out_req)).await {
        Ok(Ok(resp)) => {
            let (mut resp_parts, resp_body) = resp.into_parts();
            // Strip RFC 9110 §7.6.1 hop-by-hop headers (plus Connection-nominated
            // headers) on the plugin's response before forwarding to the client.
            let resp_nominated: Vec<HeaderName> = resp_parts
                .headers
                .get_all(HeaderName::from_static("connection"))
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|s| s.split(','))
                .filter_map(|tok| HeaderName::from_bytes(tok.trim().as_bytes()).ok())
                .collect();
            for nominated in resp_nominated {
                resp_parts.headers.remove(&nominated);
            }
            for hop in [
                "connection",
                "keep-alive",
                "proxy-connection",
                "proxy-authenticate",
                "proxy-authorization",
                "te",
                "trailers",
                "transfer-encoding",
                "upgrade",
            ] {
                resp_parts.headers.remove(HeaderName::from_static(hop));
            }
            Response::from_parts(
                resp_parts,
                Body::new(DeadlineBody {
                    inner: resp_body,
                    sleep: Box::pin(tokio::time::sleep_until(deadline)),
                    _in_flight: in_flight,
                }),
            )
        }
        Ok(Err(err)) => bad_gateway(&slot.spec.manifest.id, format!("upstream error: {err}")),
        Err(_) => timeout_resp(),
    }
}

fn strip_host_token_query(path_and_query: &str, host_secret: Option<&str>) -> String {
    let Some(secret) = host_secret else {
        return path_and_query.to_string();
    };
    let Some((path, query)) = path_and_query.split_once('?') else {
        return path_and_query.to_string();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            !pair
                .strip_prefix("token=")
                .is_some_and(|v| crate::auth::token_eq(v, secret))
        })
        .collect();
    if kept.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{}", kept.join("&"))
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
    const MAX_PLUGIN_DOCS_BYTES: u64 = 2 * 1024 * 1024;
    let Some(canon_path) = super::manifest::path_stays_within_dir_strict(&slot.spec.dir, path)
    else {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "plugin_docs_outside_dir", "plugin": id })),
        )
            .into_response();
    };
    use tokio::io::AsyncReadExt as _;
    let mut open_opts = tokio::fs::OpenOptions::new();
    open_opts.read(true);
    #[cfg(unix)]
    {
        open_opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = match open_opts.open(&canon_path).await {
        Ok(f) => f,
        Err(err) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "plugin_docs_unreadable", "detail": err.to_string() })),
            )
                .into_response();
        }
    };
    match file.metadata().await {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_PLUGIN_DOCS_BYTES => {}
        Ok(_) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": "plugin_docs_too_large", "plugin": id })),
            )
                .into_response();
        }
        Err(err) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "plugin_docs_unreadable", "detail": err.to_string() })),
            )
                .into_response();
        }
    }
    let mut buf = Vec::new();
    match file
        .take(MAX_PLUGIN_DOCS_BYTES + 1)
        .read_to_end(&mut buf)
        .await
    {
        Ok(_) if buf.len() as u64 > MAX_PLUGIN_DOCS_BYTES => (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "plugin_docs_too_large", "plugin": id })),
        )
            .into_response(),
        Ok(_) => match String::from_utf8(buf) {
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
        },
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
    let _in_flight = slot.acquire_in_flight();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let port = tokio::time::timeout_at(deadline, mgr.ensure_running(&slot))
        .await
        .map_err(|_| {
            format!(
                "plugin '{}' search startup timed out",
                slot.spec.manifest.id
            )
        })??;
    let stream = tokio::time::timeout_at(deadline, TcpStream::connect(("127.0.0.1", port)))
        .await
        .map_err(|_| {
            format!(
                "plugin '{}' search connect timed out",
                slot.spec.manifest.id
            )
        })?
        .map_err(|e| format!("connect plugin '{}': {e}", slot.spec.manifest.id))?;
    let io = TokioIo::new(stream);
    let (mut sender, conn) =
        tokio::time::timeout_at(deadline, hyper::client::conn::http1::handshake(io))
            .await
            .map_err(|_| {
                format!(
                    "plugin '{}' search handshake timed out",
                    slot.spec.manifest.id
                )
            })?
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

#[cfg(test)]
mod round48_tests {
    use super::strip_host_token_query;

    #[test]
    fn strip_host_token_query_only_removes_matching_host_secret() {
        assert_eq!(
            strip_host_token_query(
                "/ext?a=1&token=host-secret-1234&b=2",
                Some("host-secret-1234")
            ),
            "/ext?a=1&b=2"
        );
        assert_eq!(
            strip_host_token_query("/ext?token=host-secret-1234", Some("host-secret-1234")),
            "/ext"
        );
        // Unrelated plugin token param must stay intact.
        assert_eq!(
            strip_host_token_query("/ext?token=plugin-own-token", Some("host-secret-1234")),
            "/ext?token=plugin-own-token"
        );
    }
}
