//! Dynamic `<audio>`, `<video>`, and `<track>` subresource loading for CDP
//! pages, routed through `Fetch.enable` interception and `Network.*` events.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use diting::diting_js::ops::InterceptedRequest;
use diting::diting_net::{HttpClient, InterceptResolution, ResourceType};

use super::{deliver, Hub, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

static MEDIA_NET_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) fn spawn_media_load(hub: SharedHub, target_id: String, params: Value) {
    let req_id = params
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let tag = params
        .get("tag")
        .and_then(Value::as_str)
        .unwrap_or("video")
        .to_string();
    let url = params
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if req_id.is_empty() || url.is_empty() {
        return;
    }
    tokio::spawn(async move {
        run_media_load(hub, target_id, req_id, tag, url).await;
    });
}

use super::now_secs;

fn broadcast_net(hub: &Hub, target: &str, method: &str, params: Value) {
    let mut out = Out::default();
    let sessions: Vec<(u64, Option<String>)> = hub
        .sessions
        .values()
        .filter(|slot| slot.on(target) && (slot.network_on || slot.fetch_on))
        .map(|slot| (slot.client, hub.level(Some(&slot.id))))
        .collect();
    if method == "Network.responseReceived" {
        if let Some(rid) = params.get("requestId").and_then(Value::as_str) {
            for slot in hub.sessions.values() {
                if slot.on(target) && slot.network_on {
                    if let Ok(mut seen) = slot.network_seen_ids.lock() {
                        seen.insert(rid.to_string());
                    }
                }
            }
        }
    }
    for (client, level) in sessions {
        deliver(hub, &mut out, 0, (client, level), method, params.clone());
    }
    for (outbox, frame) in out.spill {
        let _ = outbox.send(frame);
    }
}

async fn finish_js(engine: &str, req_id: &str, ok: bool, text: &str) {
    let id_lit = serde_json::to_string(req_id).unwrap_or_else(|_| "\"\"".into());
    let text_lit = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
    let script = format!(
        "if (typeof globalThis.__diting_media_done === 'function') globalThis.__diting_media_done({id_lit}, {ok}, {text_lit});"
    );
    let _ = send_command(engine, |reply| SessionCommand::Eval {
        script,
        timeout_ms: Some(2_000),
        reply,
    })
    .await;
}

async fn try_sw_media_load(
    engine: &str,
    url: &str,
) -> Option<Result<(u16, HashMap<String, String>, Vec<u8>), String>> {
    let url_lit = serde_json::to_string(url).ok()?;
    let script = format!(
        r#"(async () => {{
  if (typeof navigator === 'undefined' || !navigator.serviceWorker || !navigator.serviceWorker.controller || typeof fetch !== 'function') return null;
  try {{
    const resp = await fetch({url_lit}, {{ __diting_sw_only: true, mode: 'no-cors', credentials: 'same-origin' }});
    if (resp === null || resp === undefined) return null;
    const ab = await resp.arrayBuffer();
    const bytes = new Uint8Array(ab);
    let bin = '';
    const chunk = 0x8000;
    for (let i = 0; i < bytes.length; i += chunk) {{
      bin += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk));
    }}
    const hdrs = {{}};
    if (resp.headers && typeof resp.headers.forEach === 'function') {{
      resp.headers.forEach((v, k) => {{ hdrs[k] = v; }});
    }}
    return {{ ok: true, status: resp.status || 200, headers: hdrs, b64: btoa(bin) }};
  }} catch (e) {{
    return {{ ok: false, error: String(e && e.message || 'net::ERR_FAILED') }};
  }}
}})()"#
    );
    let (outcome, _, _, _) = send_command(engine, |reply| SessionCommand::EvalRemote {
        script,
        await_promise: true,
        return_by_value: true,
        timeout_ms: Some(5_000),
        reply,
    })
    .await
    .ok()?;
    let val = outcome.info.value?;
    let obj = val.as_object()?;
    if obj.get("ok").and_then(Value::as_bool) != Some(true) {
        let err = obj
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("net::ERR_FAILED")
            .to_string();
        return Some(Err(err));
    }
    let status = obj.get("status").and_then(Value::as_u64).unwrap_or(200) as u16;
    let mut headers = HashMap::new();
    if let Some(hmap) = obj.get("headers").and_then(Value::as_object) {
        for (k, v) in hmap {
            if let Some(s) = v.as_str() {
                headers.insert(k.to_ascii_lowercase(), s.to_string());
            }
        }
    }
    let b64 = obj.get("b64").and_then(Value::as_str).unwrap_or("");
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .unwrap_or_default();
    Some(Ok((status, headers, bytes)))
}

async fn context_http_client(hub: &SharedHub, target_id: &str) -> HttpClient {
    let (ctx_jar, ctx_proxy) = {
        let guard = hub.lock().await;
        match guard.pages.get(target_id) {
            Some(page) => (
                guard.context_jars.get(&page.context).cloned(),
                guard.context_proxies.get(&page.context).cloned(),
            ),
            None => (None, None),
        }
    };
    let jar = ctx_jar.unwrap_or_else(|| std::sync::Arc::new(diting::diting_net::CookieJar::new()));
    HttpClient::with_options(jar, ctx_proxy.as_deref())
}

async fn run_media_load(
    hub: SharedHub,
    target_id: String,
    req_id: String,
    tag: String,
    url: String,
) {
    let (engine, doc_url, loader, fetch_tx, page_extra_headers) = {
        let guard = hub.lock().await;
        let Some(page) = guard.pages.get(&target_id) else {
            return;
        };
        let pfx = &page.target_id[..page.target_id.len().min(8)];
        (
            page.engine_session.clone(),
            page.url.clone(),
            format!("{pfx}-ldr{}", page.loader),
            page.fetch.as_ref().map(|f| f.tx.clone()),
            page.extra_headers.clone(),
        )
    };

    let network_id = format!("media-{}", MEDIA_NET_SEQ.fetch_add(1, Ordering::Relaxed));
    let net_type = if tag == "track" { "TextTrack" } else { "Media" };
    let sec_fetch_dest = match tag.as_str() {
        "audio" => "audio",
        "track" => "track",
        _ => "video",
    };

    let mut req_headers: HashMap<String, String> = HashMap::new();
    req_headers.insert("sec-fetch-dest".to_string(), sec_fetch_dest.to_string());
    if !doc_url.is_empty() && doc_url.starts_with("http") {
        req_headers.insert("referer".to_string(), doc_url.clone());
    }

    let mut cur_url = url.clone();
    let mut cur_method = "GET".to_string();

    // 0. Service Worker interception first (Chromium dispatches controlled
    //    subresources to the controlling SW before the network-service hook).
    if let Some(sw_res) = try_sw_media_load(&engine, &cur_url).await {
        emit_request_if_needed(
            &hub,
            &target_id,
            &network_id,
            &loader,
            &doc_url,
            &cur_url,
            &cur_method,
            &req_headers,
            net_type,
        )
        .await;
        match sw_res {
            Ok((status, headers, body)) => {
                emit_response_and_finish(
                    &hub,
                    &target_id,
                    &network_id,
                    &loader,
                    &cur_url,
                    status,
                    &headers,
                    &body,
                    net_type,
                )
                .await;
                let ok = (200..400).contains(&status);
                let text = String::from_utf8_lossy(&body).into_owned();
                finish_js(&engine, &req_id, ok, &text).await;
            }
            Err(reason) => {
                emit_failed(&hub, &target_id, &network_id, net_type, &reason).await;
                finish_js(&engine, &req_id, false, "").await;
            }
        }
        return;
    }

    let mut headers_replaced = false;

    // 1. Request-stage Fetch.enable pause (if armed).
    if let Some(tx) = &fetch_tx {
        let (res_tx, res_rx) = tokio::sync::oneshot::channel();
        let req = InterceptedRequest {
            url: cur_url.clone(),
            method: cur_method.clone(),
            headers: req_headers.clone(),
            post_data: None,
            resource_type: net_type.to_string(),
            request_id: network_id.clone(),
            initial_url: None,
            redirect_hops: Vec::new(),
            response_status: None,
            response_headers: None,
            response_body: None,
            resolver: res_tx,
        };
        if tx.send(req).is_ok() {
            if let Ok(resolution) = res_rx.await {
                match resolution {
                    InterceptResolution::Fulfill {
                        status,
                        headers,
                        body,
                    } => {
                        emit_request_if_needed(
                            &hub,
                            &target_id,
                            &network_id,
                            &loader,
                            &doc_url,
                            &cur_url,
                            &cur_method,
                            &req_headers,
                            net_type,
                        )
                        .await;
                        emit_response_and_finish(
                            &hub,
                            &target_id,
                            &network_id,
                            &loader,
                            &cur_url,
                            status,
                            &headers,
                            &body,
                            net_type,
                        )
                        .await;
                        let ok = (200..400).contains(&status);
                        let text = String::from_utf8_lossy(&body).into_owned();
                        finish_js(&engine, &req_id, ok, &text).await;
                        return;
                    }
                    InterceptResolution::Fail { reason } => {
                        emit_request_if_needed(
                            &hub,
                            &target_id,
                            &network_id,
                            &loader,
                            &doc_url,
                            &cur_url,
                            &cur_method,
                            &req_headers,
                            net_type,
                        )
                        .await;
                        emit_failed(&hub, &target_id, &network_id, net_type, &reason).await;
                        finish_js(&engine, &req_id, false, "").await;
                        return;
                    }
                    InterceptResolution::Continue {
                        url: new_url,
                        method: new_method,
                        headers: new_headers,
                        ..
                    } => {
                        if let Some(u) = new_url {
                            cur_url = u;
                        }
                        if let Some(m) = new_method {
                            cur_method = m;
                        }
                        if let Some(h) = new_headers {
                            req_headers = h;
                            headers_replaced = true;
                        }
                    }
                    InterceptResolution::Auth { .. } => {}
                }
            }
        }
    }

    emit_request_if_needed(
        &hub,
        &target_id,
        &network_id,
        &loader,
        &doc_url,
        &cur_url,
        &cur_method,
        &req_headers,
        net_type,
    )
    .await;

    // 2. Real network fetch with exact `Sec-Fetch-Dest`. Only http/https are
    //    allowed (never cross-scheme `file://`), and SSRF validation obeys the
    //    workspace private-network policy rather than unconditionally bypassing it.
    let parsed = match url::Url::parse(&cur_url) {
        Ok(u) if matches!(u.scheme(), "http" | "https") => u,
        _ => {
            emit_failed(&hub, &target_id, &network_id, net_type, "InvalidURL").await;
            finish_js(&engine, &req_id, false, "").await;
            return;
        }
    };
    let client = context_http_client(&hub, &target_id).await;
    let mut extra = HashMap::new();
    if !headers_replaced {
        for (k, v) in &page_extra_headers {
            extra.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in &req_headers {
        extra.insert(k.clone(), v.clone());
    }
    extra.insert("sec-fetch-dest".to_string(), sec_fetch_dest.to_string());
    client.set_extra_headers(extra).await;
    let rt = if tag == "track" {
        ResourceType::TextTrack
    } else {
        ResourceType::Media
    };
    let fetched = client
        .fetch_with_callbacks(&parsed, None, rt, Some(doc_url.as_str()))
        .await;
    let resp = match fetched {
        Ok(r) => r,
        Err(e) => {
            emit_failed(&hub, &target_id, &network_id, net_type, &e.to_string()).await;
            finish_js(&engine, &req_id, false, "").await;
            return;
        }
    };

    let mut final_status = resp.status;
    let mut final_headers = resp.headers.clone();
    let mut final_body = resp.body.clone();

    // 3. Response-stage Fetch.enable pause (re-check live FetchSlot in case Fetch.disable ran).
    let live_tx = {
        let guard = hub.lock().await;
        guard
            .pages
            .get(&target_id)
            .and_then(|p| p.fetch.as_ref().map(|f| f.tx.clone()))
    };
    if let Some(tx) = live_tx {
        let (res_tx, res_rx) = tokio::sync::oneshot::channel();
        let req = InterceptedRequest {
            url: cur_url.clone(),
            method: cur_method.clone(),
            headers: req_headers.clone(),
            post_data: None,
            resource_type: net_type.to_string(),
            request_id: network_id.clone(),
            initial_url: None,
            redirect_hops: Vec::new(),
            response_status: Some(final_status),
            response_headers: Some(final_headers.clone()),
            response_body: Some(final_body.clone()),
            resolver: res_tx,
        };
        if tx.send(req).is_ok() {
            if let Ok(resolution) = res_rx.await {
                match resolution {
                    InterceptResolution::Fulfill {
                        status,
                        headers,
                        body,
                    } => {
                        final_status = status;
                        final_headers = headers;
                        final_body = body;
                    }
                    InterceptResolution::Fail { reason } => {
                        emit_failed(&hub, &target_id, &network_id, net_type, &reason).await;
                        finish_js(&engine, &req_id, false, "").await;
                        return;
                    }
                    InterceptResolution::Continue { .. } | InterceptResolution::Auth { .. } => {}
                }
            }
        }
    }

    emit_response_and_finish(
        &hub,
        &target_id,
        &network_id,
        &loader,
        &cur_url,
        final_status,
        &final_headers,
        &final_body,
        net_type,
    )
    .await;

    let ok = (200..400).contains(&final_status);
    let text = String::from_utf8_lossy(&final_body).into_owned();
    finish_js(&engine, &req_id, ok, &text).await;
}

#[allow(clippy::too_many_arguments)]
async fn emit_request_if_needed(
    hub: &SharedHub,
    target_id: &str,
    network_id: &str,
    loader: &str,
    doc_url: &str,
    url: &str,
    method: &str,
    headers: &HashMap<String, String>,
    net_type: &str,
) {
    let mut guard = hub.lock().await;
    let Some(page) = guard.pages.get_mut(target_id) else {
        return;
    };
    if !page.announced.insert(network_id.to_string()) {
        return;
    }
    page.announced_order.push_back(network_id.to_string());
    // A later Fetch response-stage pause must not announce hop 0 again.
    page.announced_req_hops.insert(network_id.to_string(), 1);
    let now = now_secs();
    broadcast_net(
        &guard,
        target_id,
        "Network.requestWillBeSent",
        json!({
            "requestId": network_id,
            "loaderId": loader,
            "documentURL": doc_url,
            "request": {
                "url": url,
                "method": method,
                "headers": headers,
                "initialPriority": "High",
                "referrerPolicy": "strict-origin-when-cross-origin",
                "mixedContentType": "none",
            },
            "timestamp": now,
            "wallTime": now,
            "initiator": { "type": "other" },
            "redirectHasExtraInfo": false,
            "type": net_type,
            "frameId": target_id,
            "hasUserGesture": false,
        }),
    );
}

#[allow(clippy::too_many_arguments)]
async fn emit_response_and_finish(
    hub: &SharedHub,
    target_id: &str,
    network_id: &str,
    loader: &str,
    url: &str,
    status: u16,
    headers: &HashMap<String, String>,
    body: &[u8],
    net_type: &str,
) {
    let body_len = body.len();
    let engine = {
        let guard = hub.lock().await;
        guard.pages.get(target_id).map(|p| p.engine_session.clone())
    };
    if let Some(engine) = engine {
        let content_type = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.clone());
        let stored = body.to_vec();
        let rid = network_id.to_string();
        let _ = send_command(&engine, |reply| SessionCommand::StoreResponseBody {
            request_id: rid,
            body: stored,
            content_type,
            reply,
        })
        .await;
    }
    let guard = hub.lock().await;
    if !guard.pages.contains_key(target_id) {
        return;
    }
    let mime = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.split(';').next().unwrap_or("").trim().to_string())
        .unwrap_or_else(|| "application/octet-stream".to_string());
    let now = now_secs();
    broadcast_net(
        &guard,
        target_id,
        "Network.responseReceived",
        json!({
            "requestId": network_id,
            "loaderId": loader,
            "timestamp": now,
            "type": net_type,
            "response": {
                "url": url,
                "status": status,
                "statusText": if status == 200 { "OK" } else { "" },
                "headers": headers,
                "mimeType": mime,
                "fromDiskCache": false,
                "fromServiceWorker": false,
                "encodedDataLength": body_len,
                "protocol": "http/1.1",
            },
            "hasExtraInfo": false,
            "frameId": target_id,
        }),
    );
    broadcast_net(
        &guard,
        target_id,
        "Network.loadingFinished",
        json!({
            "requestId": network_id,
            "timestamp": now,
            "encodedDataLength": body_len,
        }),
    );
}

async fn emit_failed(
    hub: &SharedHub,
    target_id: &str,
    network_id: &str,
    net_type: &str,
    reason: &str,
) {
    let guard = hub.lock().await;
    if !guard.pages.contains_key(target_id) {
        return;
    }
    let (err_text, canceled) = if reason.starts_with("net::") {
        (reason.to_string(), reason == "net::ERR_ABORTED")
    } else if reason.eq_ignore_ascii_case("Aborted") {
        ("net::ERR_ABORTED".to_string(), true)
    } else if reason.eq_ignore_ascii_case("BlockedByClient") {
        ("net::ERR_BLOCKED_BY_CLIENT".to_string(), false)
    } else {
        ("net::ERR_FAILED".to_string(), false)
    };
    broadcast_net(
        &guard,
        target_id,
        "Network.loadingFailed",
        json!({
            "requestId": network_id,
            "timestamp": now_secs(),
            "type": net_type,
            "errorText": err_text,
            "canceled": canceled,
        }),
    );
}

/// Fetch parser-discovered media/image/track subresources asynchronously after
/// `DOMContentLoaded` so paused or slow subresources never block `Page.navigate`
/// and `Page.stopLoading` can cancel them cleanly. Once all items settle (and
/// the navigation was neither superseded nor stopped), transitions
/// `document.readyState` to `"complete"`, dispatches `window` `load`, and emits
/// the deferred `Page.loadEventFired` / `Page.frameStoppedLoading`.
pub(super) fn spawn_parser_media_loads(
    hub: SharedHub,
    target_id: String,
    nav_loader: u64,
    items: Vec<(String, String)>,
) {
    if items.is_empty() {
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let (engine, doc_url, loader, fetch_tx, page_extra_headers) = {
            let guard = hub.lock().await;
            let Some(page) = guard.pages.get(&target_id) else {
                return;
            };
            if page.loader != nav_loader || page.deferred_load_loader != Some(nav_loader) {
                return;
            }
            let pfx = &page.target_id[..page.target_id.len().min(8)];
            (
                page.engine_session.clone(),
                page.url.clone(),
                format!("{pfx}-ldr{}", page.loader),
                page.fetch.as_ref().map(|f| f.tx.clone()),
                page.extra_headers.clone(),
            )
        };

        let futs = items.into_iter().map(|(url, net_type)| {
            let hub = hub.clone();
            let target_id = target_id.clone();
            let doc_url = doc_url.clone();
            let loader = loader.clone();
            let fetch_tx = fetch_tx.clone();
            let page_extra_headers = page_extra_headers.clone();
            async move {
                run_parser_media_item(
                    hub,
                    target_id,
                    doc_url,
                    loader,
                    fetch_tx,
                    page_extra_headers,
                    url,
                    net_type,
                )
                .await;
            }
        });
        futures::future::join_all(futs).await;

        let still_active = {
            let guard = hub.lock().await;
            guard.pages.get(&target_id).is_some_and(|p| {
                p.loader == nav_loader && p.deferred_load_loader == Some(nav_loader)
            })
        };
        if !still_active {
            return;
        }
        let _ = send_command(&engine, |reply| SessionCommand::Eval {
            script: "globalThis.__documentReadyState__ = 'complete';\n\
                     try { window.dispatchEvent(new Event('load', {bubbles:false,cancelable:false})); } catch(e) {}"
                .to_string(),
            timeout_ms: Some(5_000),
            reply,
        })
        .await;

        let mut out = Out::default();
        {
            let mut guard = hub.lock().await;
            if guard.pages.get(&target_id).is_some_and(|p| {
                p.loader == nav_loader && p.deferred_load_loader == Some(nav_loader)
            }) {
                super::navigation::emit_deferred_load(&mut guard, &target_id, 0, &mut out);
            }
        }
        for (outbox, frame) in out.spill {
            let _ = outbox.send(frame);
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn run_parser_media_item(
    hub: SharedHub,
    target_id: String,
    doc_url: String,
    loader: String,
    fetch_tx: Option<tokio::sync::mpsc::UnboundedSender<InterceptedRequest>>,
    page_extra_headers: HashMap<String, String>,
    url: String,
    net_type: String,
) {
    let network_id = format!("media-{}", MEDIA_NET_SEQ.fetch_add(1, Ordering::Relaxed));
    let (sec_fetch_dest, rt) = match net_type.as_str() {
        "Image" => ("image", ResourceType::Image),
        "TextTrack" => ("track", ResourceType::TextTrack),
        _ => ("video", ResourceType::Media),
    };

    let mut req_headers: HashMap<String, String> = HashMap::new();
    req_headers.insert("sec-fetch-dest".to_string(), sec_fetch_dest.to_string());
    if !doc_url.is_empty() && doc_url.starts_with("http") {
        req_headers.insert("referer".to_string(), doc_url.clone());
    }

    let mut cur_url = url;
    let mut cur_method = "GET".to_string();
    let mut headers_replaced = false;

    if let Some(tx) = &fetch_tx {
        let (res_tx, res_rx) = tokio::sync::oneshot::channel();
        let req = InterceptedRequest {
            url: cur_url.clone(),
            method: cur_method.clone(),
            headers: req_headers.clone(),
            post_data: None,
            resource_type: net_type.clone(),
            request_id: network_id.clone(),
            initial_url: None,
            redirect_hops: Vec::new(),
            response_status: None,
            response_headers: None,
            response_body: None,
            resolver: res_tx,
        };
        if tx.send(req).is_ok() {
            if let Ok(resolution) = res_rx.await {
                match resolution {
                    InterceptResolution::Fulfill {
                        status,
                        headers,
                        body,
                    } => {
                        emit_request_if_needed(
                            &hub,
                            &target_id,
                            &network_id,
                            &loader,
                            &doc_url,
                            &cur_url,
                            &cur_method,
                            &req_headers,
                            &net_type,
                        )
                        .await;
                        emit_response_and_finish(
                            &hub,
                            &target_id,
                            &network_id,
                            &loader,
                            &cur_url,
                            status,
                            &headers,
                            &body,
                            &net_type,
                        )
                        .await;
                        return;
                    }
                    InterceptResolution::Fail { reason } => {
                        emit_request_if_needed(
                            &hub,
                            &target_id,
                            &network_id,
                            &loader,
                            &doc_url,
                            &cur_url,
                            &cur_method,
                            &req_headers,
                            &net_type,
                        )
                        .await;
                        emit_failed(&hub, &target_id, &network_id, &net_type, &reason).await;
                        return;
                    }
                    InterceptResolution::Continue {
                        url: new_url,
                        method: new_method,
                        headers: new_headers,
                        ..
                    } => {
                        if let Some(u) = new_url {
                            cur_url = u;
                        }
                        if let Some(m) = new_method {
                            cur_method = m;
                        }
                        if let Some(h) = new_headers {
                            req_headers = h;
                            headers_replaced = true;
                        }
                    }
                    InterceptResolution::Auth { .. } => {}
                }
            }
        }
    }

    emit_request_if_needed(
        &hub,
        &target_id,
        &network_id,
        &loader,
        &doc_url,
        &cur_url,
        &cur_method,
        &req_headers,
        &net_type,
    )
    .await;

    let parsed = match url::Url::parse(&cur_url) {
        Ok(u) if matches!(u.scheme(), "http" | "https") => u,
        _ => {
            emit_failed(&hub, &target_id, &network_id, &net_type, "InvalidURL").await;
            return;
        }
    };
    let client = context_http_client(&hub, &target_id).await;
    let mut extra = HashMap::new();
    if !headers_replaced {
        for (k, v) in &page_extra_headers {
            extra.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in &req_headers {
        extra.insert(k.clone(), v.clone());
    }
    extra.insert("sec-fetch-dest".to_string(), sec_fetch_dest.to_string());
    client.set_extra_headers(extra).await;
    let fetched = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.fetch_with_callbacks(&parsed, None, rt, Some(doc_url.as_str())),
    )
    .await;
    let resp = match fetched {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            emit_failed(&hub, &target_id, &network_id, &net_type, &e.to_string()).await;
            return;
        }
        Err(_) => {
            emit_failed(
                &hub,
                &target_id,
                &network_id,
                &net_type,
                "net::ERR_TIMED_OUT",
            )
            .await;
            return;
        }
    };

    let mut final_status = resp.status;
    let mut final_headers = resp.headers.clone();
    let mut final_body = resp.body.clone();

    let live_tx = {
        let guard = hub.lock().await;
        guard
            .pages
            .get(&target_id)
            .and_then(|p| p.fetch.as_ref().map(|f| f.tx.clone()))
    };
    if let Some(tx) = live_tx {
        let (res_tx, res_rx) = tokio::sync::oneshot::channel();
        let req = InterceptedRequest {
            url: cur_url.clone(),
            method: cur_method.clone(),
            headers: req_headers.clone(),
            post_data: None,
            resource_type: net_type.clone(),
            request_id: network_id.clone(),
            initial_url: None,
            redirect_hops: Vec::new(),
            response_status: Some(final_status),
            response_headers: Some(final_headers.clone()),
            response_body: Some(final_body.clone()),
            resolver: res_tx,
        };
        if tx.send(req).is_ok() {
            if let Ok(resolution) = res_rx.await {
                match resolution {
                    InterceptResolution::Fulfill {
                        status,
                        headers,
                        body,
                    } => {
                        final_status = status;
                        final_headers = headers;
                        final_body = body;
                    }
                    InterceptResolution::Fail { reason } => {
                        emit_failed(&hub, &target_id, &network_id, &net_type, &reason).await;
                        return;
                    }
                    InterceptResolution::Continue { .. } | InterceptResolution::Auth { .. } => {}
                }
            }
        }
    }

    emit_response_and_finish(
        &hub,
        &target_id,
        &network_id,
        &loader,
        &cur_url,
        final_status,
        &final_headers,
        &final_body,
        &net_type,
    )
    .await;
}

/// If `html` contains an external `<link rel="stylesheet" href="http...">`
/// followed by additional markup (a parser-pausing body stylesheet), split it
/// into `(prefix_including_link, resolved_href, tail_html)`.
pub(super) fn split_blocking_body_stylesheet(
    html: &str,
    base_url: &str,
) -> Option<(String, String, String)> {
    let lower = html.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel_idx) = lower[pos..].find("<link") {
        let start = pos + rel_idx;
        let after = lower.as_bytes().get(start + 5).copied();
        if !matches!(after, Some(b' ' | b'\t' | b'\n' | b'\r' | b'/')) {
            pos = start + 5;
            continue;
        }
        let end = start + lower[start..].find('>')? + 1;
        let tag = &html[start..end];
        let tag_lower = &lower[start..end];
        pos = end;
        let is_sheet = extract_attr(tag, tag_lower, "rel").is_some_and(|r| {
            r.split_ascii_whitespace()
                .any(|t| t.eq_ignore_ascii_case("stylesheet"))
        });
        if !is_sheet || tag_lower.contains("disabled") {
            continue;
        }
        let Some(href) = extract_attr(tag, tag_lower, "href") else {
            continue;
        };
        let resolved = if href.starts_with("http://") || href.starts_with("https://") {
            href.to_string()
        } else {
            url::Url::parse(base_url)
                .ok()
                .and_then(|b| b.join(&href).ok())
                .filter(|u| matches!(u.scheme(), "http" | "https"))
                .map(|u| u.to_string())?
        };
        let tail = &html[end..];
        let tail_check = tail
            .replace("</body>", "")
            .replace("</BODY>", "")
            .replace("</html>", "")
            .replace("</HTML>", "");
        if tail_check.trim().is_empty() {
            continue;
        }
        return Some((html[..end].to_string(), resolved, tail.to_string()));
    }
    None
}

fn extract_attr(tag: &str, tag_lower: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let idx = tag_lower.find(&needle)?;
    let rest = tag[idx + needle.len()..].trim_start();
    if let Some(q) = rest.as_bytes().first().copied() {
        if q == b'"' || q == b'\'' {
            let inner = &rest[1..];
            let end = inner.find(q as char)?;
            return Some(inner[..end].to_string());
        }
    }
    let end = rest
        .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
        .unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

pub(super) fn spawn_body_stylesheet_resume(
    hub: SharedHub,
    target_id: String,
    engine: String,
    fid: String,
    loader: String,
    stylesheet_url: String,
    tail_html: String,
) {
    tokio::spawn(async move {
        let css_text = if let Ok(parsed) = url::Url::parse(&stylesheet_url) {
            if matches!(parsed.scheme(), "http" | "https") {
                let client = context_http_client(&hub, &target_id).await;
                match tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    client.fetch_with_callbacks(&parsed, None, ResourceType::Stylesheet, None),
                )
                .await
                {
                    Ok(Ok(resp)) if (200..300).contains(&resp.status) => {
                        Some(String::from_utf8_lossy(&resp.body).into_owned())
                    }
                    _ => None,
                }
            } else {
                None
            }
        } else {
            None
        };

        let cleaned_tail = tail_html
            .replace("</body>", "")
            .replace("</BODY>", "")
            .replace("</html>", "")
            .replace("</HTML>", "");
        let css_lit = serde_json::to_string(&css_text.unwrap_or_default())
            .unwrap_or_else(|_| "\"\"".to_string());
        let tail_lit = serde_json::to_string(&cleaned_tail).unwrap_or_else(|_| "\"\"".to_string());
        let script = format!(
            "(function(){{\
                var css = {css_lit};\
                if (css) {{\
                    var st = document.createElement('style');\
                    st.textContent = css;\
                    (document.head || document.documentElement).appendChild(st);\
                }}\
                var tail = {tail_lit};\
                if (tail && document.body) {{\
                    var tmp = document.createElement('div');\
                    tmp.innerHTML = tail;\
                    while (tmp.firstChild) document.body.appendChild(tmp.firstChild);\
                }}\
                try {{ delete document.readyState; }} catch (e) {{}}\
            }})()"
        );
        let _ = send_command(&engine, |reply| SessionCommand::Eval {
            script,
            timeout_ms: Some(2_000),
            reply,
        })
        .await;

        let ts = now_secs();
        let guard = hub.lock().await;
        if !guard.pages.contains_key(&target_id) {
            return;
        }
        let mut out = Out::default();
        let sessions: Vec<(u64, Option<String>, bool, bool)> = guard
            .sessions
            .values()
            .filter(|slot| slot.on(&target_id) && slot.page_on)
            .map(|slot| {
                (
                    slot.client,
                    guard.level(Some(&slot.id)),
                    slot.page_on,
                    slot.lifecycle_on,
                )
            })
            .collect();
        for (client, level, page_on, lifecycle_on) in sessions {
            if page_on {
                deliver(
                    &guard,
                    &mut out,
                    0,
                    (client, level.clone()),
                    "Page.domContentEventFired",
                    json!({ "timestamp": ts }),
                );
                if lifecycle_on {
                    deliver(
                        &guard,
                        &mut out,
                        0,
                        (client, level.clone()),
                        "Page.lifecycleEvent",
                        json!({ "frameId": fid, "loaderId": loader, "name": "DOMContentLoaded", "timestamp": ts }),
                    );
                }
                deliver(
                    &guard,
                    &mut out,
                    0,
                    (client, level.clone()),
                    "Page.loadEventFired",
                    json!({ "timestamp": ts }),
                );
                if lifecycle_on {
                    deliver(
                        &guard,
                        &mut out,
                        0,
                        (client, level),
                        "Page.lifecycleEvent",
                        json!({ "frameId": fid, "loaderId": loader, "name": "load", "timestamp": ts }),
                    );
                }
            }
        }
        for (outbox, frame) in out.spill {
            let _ = outbox.send(frame);
        }
    });
}
