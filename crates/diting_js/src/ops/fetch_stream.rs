//! Streaming fetch response body transport (`__DITING_STREAM_READ` / `__DITING_STREAM_ABORT`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use diting_runtime::state::OpState;

use super::fetch_ops::{
    push_fetch_settlement, record_failed_fetch, record_fetch_network_event, rekey_js_network_row,
};
use super::fetch_walk::{FetchFailure, FetchNetworkEvent};
use super::state::{
    LiveFetchStream, SharedState, StreamCacheMeta, StreamChannelState, StreamChunkEvent,
};

pub(crate) fn announce_worker_request(
    state: &OpState,
    wid: &str,
    request_id: &str,
    url: &str,
    method: &str,
    resource_type: &str,
) {
    let payload = serde_json::json!({
        "method": "__diting_worker_req",
        "params": {
            "wid": wid,
            "requestId": request_id,
            "url": url,
            "method": method,
            "type": resource_type,
        }
    });
    let msg = format!("\u{0}__diting_cdp_ev__:{payload}");
    let gs = state.borrow::<SharedState>().clone();
    super::console::push_pending_console_call(
        &mut gs.borrow_mut(),
        "debug".to_string(),
        msg,
        String::new(),
    );
}

pub(crate) fn resource_type_sec_fetch_dest(rt: &str) -> Option<&'static str> {
    if rt.eq_ignore_ascii_case("Font") {
        Some("font")
    } else if rt.eq_ignore_ascii_case("Image") {
        Some("image")
    } else if rt.eq_ignore_ascii_case("Media") {
        Some("audio")
    } else if rt.eq_ignore_ascii_case("TextTrack") {
        Some("track")
    } else {
        None
    }
}

pub(crate) fn tag_row_sec_fetch_dest(state: &OpState, request_id: &str, dest: Option<&str>) {
    let Some(dest) = dest else {
        return;
    };
    let gs = state.borrow::<SharedState>().clone();
    let mut guard = gs.borrow_mut();
    if let Some(row) = guard
        .js_network_events
        .iter_mut()
        .rev()
        .find(|r| r.request_id == request_id)
    {
        if !row
            .request_headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("sec-fetch-dest"))
        {
            row.request_headers
                .insert("sec-fetch-dest".to_string(), dest.to_string());
        }
    }
}

pub(crate) fn handle_sw_record_op(
    state: &Rc<RefCell<OpState>>,
    url: &str,
    method: &str,
    headers_json: &str,
    body_b64: &str,
) -> String {
    const MAX_SW_HEADERS_JSON_BYTES: usize = 256 * 1024;
    const MAX_SW_URL_BYTES: usize = 8 * 1024;
    const MAX_SW_HEADER_VAL_BYTES: usize = 16 * 1024;
    let url = if url.len() > MAX_SW_URL_BYTES {
        let mut cut = MAX_SW_URL_BYTES;
        while cut > 0 && !url.is_char_boundary(cut) {
            cut -= 1;
        }
        &url[..cut]
    } else {
        url
    };
    let meta: serde_json::Value = if headers_json.len() <= MAX_SW_HEADERS_JSON_BYTES {
        serde_json::from_str(headers_json).unwrap_or_default()
    } else {
        serde_json::Value::Null
    };
    let rt = meta
        .get("__diting_resource_type")
        .and_then(|v| v.as_str())
        .unwrap_or("Fetch");
    let dest = resource_type_sec_fetch_dest(rt);
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    if method == "__DITING_SW_FAIL" {
        let recorded = record_failed_fetch(
            &state.borrow(),
            &FetchFailure {
                url: url.to_string(),
                method: "GET".to_string(),
                reason: "net::ERR_FAILED".to_string(),
                kind: diting_net::NetFailure::Other,
                final_url: url.to_string(),
                redirects: Vec::new(),
                started,
            },
        );
        tag_row_sec_fetch_dest(&state.borrow(), &recorded, dest);
        return "{}".to_string();
    }
    let status = meta
        .get("__diting_sw_status")
        .and_then(|v| v.as_u64())
        .unwrap_or(200) as u16;
    const MAX_SW_HEADERS: usize = 256;
    const MAX_SW_RECORD_B64_BYTES: usize = 4 * 1024 * 1024;
    let mut response_headers = std::collections::HashMap::new();
    if let Some(obj) = meta.get("__diting_sw_headers").and_then(|v| v.as_object()) {
        for (k, v) in obj.iter().take(MAX_SW_HEADERS) {
            if let Some(s) = v.as_str() {
                if k.len() <= 256 && s.len() <= MAX_SW_HEADER_VAL_BYTES {
                    response_headers.insert(k.to_ascii_lowercase(), s.to_string());
                }
            }
        }
    }
    let mut request_headers = std::collections::HashMap::new();
    if let Some(d) = dest {
        request_headers.insert("sec-fetch-dest".to_string(), d.to_string());
    }
    let capped_b64 = if body_b64.len() <= MAX_SW_RECORD_B64_BYTES {
        body_b64
    } else {
        ""
    };
    let raw_bytes = BASE64.decode(capped_b64).unwrap_or_default();
    let stored_text = diting_net::decode_devtools_body(
        &raw_bytes,
        response_headers.get("content-type").map(String::as_str),
    );
    let ev = FetchNetworkEvent {
        url: url.to_string(),
        method: "GET".to_string(),
        status,
        response_headers,
        request_headers,
        body_size: raw_bytes.len(),
        stored_text,
        resp_body_base64: capped_b64.to_string(),
        final_url: url.to_string(),
        redirects: Vec::new(),
        started,
        post_data: None,
    };
    let _ = record_fetch_network_event(&state.borrow(), &ev);
    "{}".to_string()
}

pub(crate) fn tag_row_worker_wid(state: &OpState, request_id: &str, worker_wid: Option<&str>) {
    let Some(wid) = worker_wid else {
        return;
    };
    let gs = state.borrow::<SharedState>().clone();
    let mut guard = gs.borrow_mut();
    if let Some(row) = guard
        .js_network_events
        .iter_mut()
        .rev()
        .find(|r| r.request_id == request_id)
    {
        row.request_headers
            .insert("__diting_worker_wid".to_string(), wid.to_string());
    }
}

pub(crate) fn build_fulfilled_fetch_json(
    status: u16,
    body_b64: &str,
    url: &str,
    headers: &std::collections::HashMap<String, String>,
    redirect_mode: &str,
) -> String {
    if redirect_mode == "manual" && matches!(status, 301 | 302 | 303 | 307 | 308) {
        return serde_json::json!({
            "status": 0,
            "body": "",
            "bodyBase64": "",
            "url": url,
            "final_url": url,
            "redirected": false,
            "headers": {},
            "responseType": "opaqueredirect",
        })
        .to_string();
    }
    serde_json::json!({
        "status": status,
        "bodyBase64": body_b64,
        "url": url,
        "headers": headers,
    })
    .to_string()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish_fulfilled_fetch(
    state: &Rc<RefCell<OpState>>,
    settle_key: &str,
    intercept_row_id: Option<&str>,
    worker_wid: Option<&str>,
    redirect_mode: &str,
    url: String,
    method: String,
    status: u16,
    headers: std::collections::HashMap<String, String>,
    request_headers: std::collections::HashMap<String, String>,
    body: Vec<u8>,
    started: f64,
    post_data: Option<String>,
) -> String {
    let body_b64 = BASE64.encode(&body);
    let recorded = record_fetch_network_event(
        &state.borrow(),
        &FetchNetworkEvent {
            url: url.clone(),
            method,
            status,
            response_headers: headers.clone(),
            request_headers,
            body_size: body.len(),
            stored_text: None,
            resp_body_base64: body_b64.clone(),
            final_url: url.clone(),
            redirects: Vec::new(),
            started,
            post_data,
        },
    );
    tag_row_worker_wid(&state.borrow(), &recorded, worker_wid);
    if let Some(pre) = intercept_row_id {
        rekey_js_network_row(&state.borrow(), &recorded, pre);
    }
    let resp = build_fulfilled_fetch_json(status, &body_b64, &url, &headers, redirect_mode);
    push_fetch_settlement(state, settle_key, resp.clone());
    resp
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish_blocked_fetch_kind(
    state: &Rc<RefCell<OpState>>,
    settle_key: &str,
    intercept_row_id: Option<&str>,
    is_font: bool,
    worker_wid: Option<&str>,
    url: String,
    method: String,
    reason: String,
    kind: diting_net::NetFailure,
    started: f64,
) -> String {
    let recorded = record_failed_fetch(
        &state.borrow(),
        &FetchFailure {
            url: url.clone(),
            method,
            reason: reason.clone(),
            kind,
            final_url: url.clone(),
            redirects: Vec::new(),
            started,
        },
    );
    if is_font {
        let gs = state.borrow().borrow::<SharedState>().clone();
        let mut guard = gs.borrow_mut();
        if let Some(row) = guard
            .js_network_events
            .iter_mut()
            .rev()
            .find(|r| r.request_id == recorded)
        {
            row.request_headers
                .insert("sec-fetch-dest".to_string(), "font".to_string());
        }
    }
    tag_row_worker_wid(&state.borrow(), &recorded, worker_wid);
    if let Some(pre) = intercept_row_id {
        rekey_js_network_row(&state.borrow(), &recorded, pre);
    }
    let resp = serde_json::json!({
        "status": 0,
        "body": "",
        "url": url,
        "headers": {},
        "blocked": true,
        "error": reason,
    })
    .to_string();
    push_fetch_settlement(state, settle_key, resp.clone());
    resp
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish_blocked_fetch(
    state: &Rc<RefCell<OpState>>,
    settle_key: &str,
    intercept_row_id: Option<&str>,
    is_font: bool,
    worker_wid: Option<&str>,
    url: String,
    method: String,
    reason: String,
    started: f64,
) -> String {
    finish_blocked_fetch_kind(
        state,
        settle_key,
        intercept_row_id,
        is_font,
        worker_wid,
        url,
        method,
        reason,
        diting_net::NetFailure::Other,
        started,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_live_fetch_stream(
    mut live: diting_net::wire::Response,
    body_limit: usize,
    url: String,
    method: String,
    status: u16,
    response_headers: std::collections::HashMap<String, String>,
    request_headers: std::collections::HashMap<String, String>,
    final_url: String,
    redirects: Vec<diting_net::RedirectHop>,
    started: f64,
    post_data: Option<String>,
    intercept_row_id: Option<String>,
    http_cache: Option<Arc<std::sync::Mutex<super::http_cache::HttpCache>>>,
    cache_meta: Option<StreamCacheMeta>,
) -> LiveFetchStream {
    let (aborted, mut abort_rx) = tokio::sync::watch::channel(false);
    let (tx, rx) = tokio::sync::mpsc::channel::<StreamChunkEvent>(32);
    tokio::spawn(async move {
        loop {
            let next = tokio::select! {
                biased;
                _ = abort_rx.wait_for(|v| *v) => break,
                res = live.chunk() => res,
            };
            match next {
                Ok(Some(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    let send_ok = tokio::select! {
                        biased;
                        _ = abort_rx.wait_for(|v| *v) => false,
                        res = tx.send(StreamChunkEvent::Chunk(chunk.to_vec())) => res.is_ok(),
                    };
                    if !send_ok {
                        break;
                    }
                }
                Ok(None) => {
                    let _ = tx.send(StreamChunkEvent::Done).await;
                    break;
                }
                Err(e) => {
                    let _ = tx
                        .send(StreamChunkEvent::Error(
                            e.to_string(),
                            diting_net::classify_transport(&e),
                        ))
                        .await;
                    break;
                }
            }
        }
    });
    LiveFetchStream {
        channel: tokio::sync::Mutex::new(Some(StreamChannelState { rx, peeked: None })),
        aborted,
        recorded: std::sync::atomic::AtomicBool::new(false),
        bytes: tokio::sync::Mutex::new(Vec::new()),
        received_bytes: std::sync::atomic::AtomicUsize::new(0),
        body_limit,
        url,
        method,
        status,
        response_headers,
        request_headers,
        final_url,
        redirects,
        started,
        post_data,
        intercept_row_id,
        worker_wid: None,
        http_cache,
        cache_meta,
    }
}

const MAX_LIVE_FETCH_STREAMS: usize = 64;

pub(crate) fn register_live_stream(
    state: &Rc<RefCell<OpState>>,
    stream: LiveFetchStream,
    json: &mut String,
) {
    let (sid, evicted) = {
        let op_state = state.borrow();
        let shared = op_state.borrow::<SharedState>();
        let gs = shared.borrow();
        let mut streams = gs.fetch_streams.borrow_mut();
        let mut evicted = Vec::new();
        while streams.len() >= MAX_LIVE_FETCH_STREAMS {
            let Some(&oldest_id) = streams.keys().min() else {
                break;
            };
            if let Some(old) = streams.remove(&oldest_id) {
                evicted.push(old);
            }
        }
        let id = gs.next_fetch_stream_id.get();
        gs.next_fetch_stream_id.set(id.wrapping_add(1).max(1));
        streams.insert(id, Arc::new(stream));
        (id, evicted)
    };
    for old in evicted {
        let _ = old.aborted.send(true);
    }
    if let Ok(mut val) = serde_json::from_str::<serde_json::Value>(json) {
        if let Some(obj) = val.as_object_mut() {
            obj.insert("streamId".to_string(), serde_json::json!(sid));
            *json = val.to_string();
        }
    }
}

pub(crate) async fn handle_stream_op(
    state: &Rc<RefCell<OpState>>,
    stream_id_str: &str,
    method: &str,
) -> Result<String, deno_error::JsErrorBox> {
    let Ok(sid) = stream_id_str.parse::<u64>() else {
        return Ok(r#"{"done":true}"#.to_string());
    };

    if method == "__DITING_STREAM_ABORT" {
        let stream_opt = {
            let op_state = state.borrow();
            let shared = op_state.borrow::<SharedState>();
            let gs = shared.borrow();
            let out = gs.fetch_streams.borrow_mut().remove(&sid);
            out
        };
        if let Some(stream) = stream_opt {
            let _ = stream.aborted.send(true);
            if !stream.recorded.swap(true, Ordering::AcqRel) {
                let recorded = record_failed_fetch(
                    &state.borrow(),
                    &FetchFailure {
                        url: stream.url.clone(),
                        method: stream.method.clone(),
                        reason: "net::ERR_ABORTED".to_string(),
                        kind: diting_net::NetFailure::Aborted,
                        final_url: stream.final_url.clone(),
                        redirects: stream.redirects.clone(),
                        started: stream.started,
                    },
                );
                tag_row_worker_wid(&state.borrow(), &recorded, stream.worker_wid.as_deref());
                if let Some(pre) = stream.intercept_row_id.as_deref() {
                    rekey_js_network_row(&state.borrow(), &recorded, pre);
                }
            }
            // Drop the channel receiver to stop the background reader task & close the socket.
            let mut guard = stream.channel.lock().await;
            let _ = guard.take();
        }
        return Ok(r#"{"aborted":true}"#.to_string());
    }

    // __DITING_STREAM_READ
    let stream_opt = {
        let op_state = state.borrow();
        let shared = op_state.borrow::<SharedState>();
        let gs = shared.borrow();
        let out = gs.fetch_streams.borrow().get(&sid).cloned();
        out
    };
    let Some(stream) = stream_opt else {
        return Ok(r#"{"done":true}"#.to_string());
    };

    let mut abort_rx = stream.aborted.subscribe();
    if *abort_rx.borrow() {
        return Ok(r#"{"aborted":true}"#.to_string());
    }

    let (read_res, coalesced_done) = {
        let mut guard = stream.channel.lock().await;
        let Some(ch) = guard.as_mut() else {
            return Ok(r#"{"done":true}"#.to_string());
        };
        let ev = if let Some(p) = ch.peeked.take() {
            Some(p)
        } else {
            tokio::select! {
                biased;
                _ = abort_rx.wait_for(|v| *v) => {
                    *guard = None;
                    return Ok(r#"{"aborted":true}"#.to_string());
                }
                res = ch.rx.recv() => res,
            }
        };
        match ev {
            Some(StreamChunkEvent::Chunk(chunk)) => {
                let mut eof_after = false;
                match ch.rx.try_recv() {
                    Ok(StreamChunkEvent::Done) => {
                        eof_after = true;
                        *guard = None;
                    }
                    Ok(other) => {
                        ch.peeked = Some(other);
                    }
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                        eof_after = true;
                        *guard = None;
                    }
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {}
                }
                (Ok(Some(chunk)), eof_after)
            }
            Some(StreamChunkEvent::Done) | None => {
                *guard = None;
                (Ok(None), true)
            }
            Some(StreamChunkEvent::Error(reason, kind)) => {
                *guard = None;
                (Err(Some((reason, kind))), false)
            }
        }
    };

    match read_res {
        Ok(Some(chunk)) => {
            let new_total = stream
                .received_bytes
                .fetch_add(chunk.len(), Ordering::AcqRel)
                .saturating_add(chunk.len());
            if new_total > stream.body_limit {
                let _ = stream.aborted.send(true);
                remove_stream(state, sid);
                return Ok(serde_json::json!({
                    "error": format!("fetch response body exceeded limit of {} bytes", stream.body_limit),
                })
                .to_string());
            }
            // Cap per-stream DevTools retention buffer so 64 concurrent live
            // streams cannot pin 64 × 64 MiB = 4 GiB of host RAM while still
            // streaming the full response up to `body_limit` to JS.
            let devtools_cap =
                super::state::response_body_entry_limit().clamp(256 * 1024, 4 * 1024 * 1024);
            {
                let mut acc = stream.bytes.lock().await;
                if acc.len() < devtools_cap {
                    let take = (devtools_cap - acc.len()).min(chunk.len());
                    acc.extend_from_slice(&chunk[..take]);
                }
            }
            if coalesced_done {
                finalize_completed_stream(state, sid, &stream).await;
            }
            Ok(serde_json::json!({
                "done": coalesced_done,
                "bodyBase64": BASE64.encode(&chunk),
            })
            .to_string())
        }
        Ok(None) => {
            finalize_completed_stream(state, sid, &stream).await;
            Ok(r#"{"done":true}"#.to_string())
        }
        Err(None) => {
            remove_stream(state, sid);
            Ok(r#"{"aborted":true}"#.to_string())
        }
        Err(Some((reason, kind))) => {
            remove_stream(state, sid);
            if !stream.recorded.swap(true, Ordering::AcqRel) {
                let recorded = record_failed_fetch(
                    &state.borrow(),
                    &FetchFailure {
                        url: stream.url.clone(),
                        method: stream.method.clone(),
                        reason: reason.clone(),
                        kind,
                        final_url: stream.final_url.clone(),
                        redirects: stream.redirects.clone(),
                        started: stream.started,
                    },
                );
                tag_row_worker_wid(&state.borrow(), &recorded, stream.worker_wid.as_deref());
                if let Some(pre) = stream.intercept_row_id.as_deref() {
                    rekey_js_network_row(&state.borrow(), &recorded, pre);
                }
            }
            Ok(serde_json::json!({ "error": reason }).to_string())
        }
    }
}

async fn finalize_completed_stream(
    state: &Rc<RefCell<OpState>>,
    sid: u64,
    stream: &LiveFetchStream,
) {
    remove_stream(state, sid);
    let bytes = stream.bytes.lock().await;
    let total_len = stream.received_bytes.load(Ordering::Acquire);
    if let (Some(cache_arc), Some(meta)) = (&stream.http_cache, &stream.cache_meta) {
        if bytes.len() == total_len {
            if let Ok(mut cache) = cache_arc.lock() {
                cache.store(
                    &meta.origin,
                    &meta.url,
                    &stream.method,
                    &meta.effective_mode,
                    stream.status,
                    &meta.status_text,
                    &stream.response_headers,
                    &meta.req_headers,
                    &bytes,
                    total_len,
                    &meta.content_encoding,
                    meta.tao_passed,
                    &meta.next_hop_protocol,
                );
            }
            if meta.effective_mode != "no-store"
                && stream.method.eq_ignore_ascii_case("GET")
                && !matches!(stream.status, 301 | 302 | 303 | 307 | 308)
                && meta.content_encoding.is_empty()
            {
                if let (Some(hc), Ok(parsed_u)) =
                    (meta.http_client.as_ref(), url::Url::parse(&meta.url))
                {
                    let net_resp = diting_net::Response {
                        url: parsed_u,
                        status: stream.status,
                        headers: stream.response_headers.clone(),
                        body: bytes.clone(),
                        redirected_from: Vec::new(),
                        redirect_hops: Vec::new(),
                        request_headers: stream.request_headers.clone(),
                        from_cache: false,
                        via_proxy: false,
                    };
                    hc.fetch_cache_store(&meta.url, Some(&stream.request_headers), &net_resp);
                }
            }
        }
    }
    if !stream.recorded.swap(true, Ordering::AcqRel) {
        let stored_text = diting_net::decode_devtools_body(
            &bytes,
            stream
                .response_headers
                .get("content-type")
                .map(String::as_str),
        );
        let b64 = BASE64.encode(&*bytes);
        let mut req_headers = stream.request_headers.clone();
        if let Some(wid) = stream.worker_wid.as_ref() {
            req_headers.insert("__diting_worker_wid".to_string(), wid.clone());
        }
        let ev = FetchNetworkEvent {
            url: stream.url.clone(),
            method: stream.method.clone(),
            status: stream.status,
            response_headers: stream.response_headers.clone(),
            request_headers: req_headers,
            body_size: total_len,
            stored_text,
            resp_body_base64: b64,
            final_url: stream.final_url.clone(),
            redirects: stream.redirects.clone(),
            started: stream.started,
            post_data: stream.post_data.clone(),
        };
        let recorded = record_fetch_network_event(&state.borrow(), &ev);
        if let Some(pre) = stream.intercept_row_id.as_deref() {
            rekey_js_network_row(&state.borrow(), &recorded, pre);
        }
    }
}

fn remove_stream(state: &Rc<RefCell<OpState>>, sid: u64) {
    let op_state = state.borrow();
    let shared = op_state.borrow::<SharedState>();
    let gs = shared.borrow();
    gs.fetch_streams.borrow_mut().remove(&sid);
}
