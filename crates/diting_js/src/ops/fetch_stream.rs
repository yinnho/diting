//! Streaming fetch response body transport (`__DITING_STREAM_READ` / `__DITING_STREAM_ABORT`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use diting_runtime::state::OpState;

use super::fetch_ops::{
    push_fetch_settlement, record_failed_fetch, record_fetch_network_event, rekey_js_network_row,
};
use super::fetch_types::{FetchHeadersArg, FetchOpResponse, FetchSettlement, FetchStreamReply};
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
    let msg = crate::worker_fetch::format_worker_req_cdp_event(
        wid,
        request_id,
        url,
        method,
        resource_type,
    );
    let gs = state.borrow::<SharedState>().clone();
    super::console::push_pending_console_call(
        &mut gs.borrow_mut(),
        "debug".to_string(),
        msg,
        String::new(),
    );
}

pub(crate) fn resolve_fetch_resource_type(
    custom_rt: Option<String>,
    preload_dest: Option<&str>,
) -> String {
    if let Some(rt) = custom_rt {
        return rt;
    }
    match preload_dest {
        Some("script") => "Script".to_string(),
        Some("style") => "Stylesheet".to_string(),
        Some("image") => "Image".to_string(),
        Some("font") => "Font".to_string(),
        _ => "Fetch".to_string(),
    }
}

pub(crate) fn resource_type_sec_fetch_dest(rt: &str) -> Option<&'static str> {
    if rt.eq_ignore_ascii_case("Script") {
        Some("script")
    } else if rt.eq_ignore_ascii_case("Stylesheet") {
        Some("style")
    } else if rt.eq_ignore_ascii_case("Document") {
        Some("iframe")
    } else if rt.eq_ignore_ascii_case("Font") {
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
        && !row
            .request_headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("sec-fetch-dest"))
    {
        row.request_headers
            .insert("sec-fetch-dest".to_string(), dest.to_string());
    }
}

pub(crate) fn handle_sw_record_op(
    state: &Rc<RefCell<OpState>>,
    url: &str,
    method: &str,
    headers: &FetchHeadersArg,
    body_b64: &str,
) {
    const MAX_SW_URL_BYTES: usize = 8 * 1024;
    let url = if url.len() > MAX_SW_URL_BYTES {
        let mut cut = MAX_SW_URL_BYTES;
        while cut > 0 && !url.is_char_boundary(cut) {
            cut -= 1;
        }
        &url[..cut]
    } else {
        url
    };
    let rt = headers
        .header_ci("__diting_resource_type")
        .unwrap_or("Fetch");
    let explicit_dest = headers.header_ci("sec-fetch-dest").map(str::to_string);
    let dest = explicit_dest
        .as_deref()
        .or_else(|| resource_type_sec_fetch_dest(rt));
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
        return;
    }
    let status = headers.sw_status.unwrap_or(200);
    const MAX_SW_RECORD_B64_BYTES: usize = 4 * 1024 * 1024;
    let response_headers = headers.sw_headers.clone();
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
    let body_size = raw_bytes.len();
    let mut ev = FetchNetworkEvent {
        url: url.to_string(),
        method: "GET".to_string(),
        status,
        response_headers,
        request_headers,
        body_size,
        stored_text,
        raw_bytes,
        final_url: url.to_string(),
        redirects: Vec::new(),
        started,
        post_data: None,
    };
    let _ = record_fetch_network_event(&state.borrow(), &mut ev, false);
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
) -> FetchOpResponse {
    let body_b64 = super::fetch_ops::fetch_ops_preload::fast_base64_encode(&body);
    let body_size = body.len();
    let mut ev = FetchNetworkEvent {
        url: url.clone(),
        method,
        status,
        response_headers: headers.clone(),
        request_headers,
        body_size,
        stored_text: None,
        raw_bytes: body,
        final_url: url.clone(),
        redirects: Vec::new(),
        started,
        post_data,
    };
    let recorded = record_fetch_network_event(&state.borrow(), &mut ev, false);
    tag_row_worker_wid(&state.borrow(), &recorded, worker_wid);
    if let Some(pre) = intercept_row_id {
        rekey_js_network_row(&state.borrow(), &recorded, pre);
    }
    let resp = FetchOpResponse::fulfilled(status, body_b64, url, headers, redirect_mode);
    push_fetch_settlement(state, settle_key, FetchSettlement::ok(resp.clone()));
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
) -> FetchOpResponse {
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
    let resp = FetchOpResponse::blocked(url, Some(reason));
    push_fetch_settlement(state, settle_key, FetchSettlement::ok(resp.clone()));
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
) -> FetchOpResponse {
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

/// Snapshot of one live streaming fetch currently held open by a realm
/// (response headers already arrived so `in_flight` is 0, while the body reader
/// task or unconsumed `ReadableStream` remains alive on `bg-net-rt`).
#[derive(Debug, Clone, serde::Serialize)]
pub struct LiveFetchStreamInfo {
    pub id: u64,
    pub url: String,
    pub method: String,
    pub status: u16,
    pub started_ms: u64,
    pub received_bytes: usize,
    pub net_done: bool,
}

pub(crate) fn snapshot_live_streams(
    streams: &std::collections::HashMap<u64, Arc<LiveFetchStream>>,
) -> Vec<LiveFetchStreamInfo> {
    let mut out: Vec<LiveFetchStreamInfo> = streams
        .iter()
        .map(|(&id, s)| LiveFetchStreamInfo {
            id,
            url: s.url.clone(),
            method: s.method.clone(),
            status: s.status,
            started_ms: (s.started * 1000.0).max(0.0) as u64,
            received_bytes: s.received_bytes.load(Ordering::Relaxed),
            net_done: s.net_done.borrow().is_some(),
        })
        .collect();
    out.sort_by_key(|s| s.id);
    out
}

/// Abort after this many consecutive 0-byte chunks from a misbehaving peer or
/// proxy so a broken stream can never spin a `bg-net-rt` worker at 100% CPU.
const MAX_CONSECUTIVE_EMPTY_CHUNKS: usize = 64;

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
    http_cache: Option<Arc<diting_net::HttpCache>>,
    cache_meta: Option<StreamCacheMeta>,
) -> LiveFetchStream {
    let (aborted, mut abort_rx) = tokio::sync::watch::channel(false);
    let (net_done, _) = tokio::sync::watch::channel::<Option<usize>>(None);
    let net_done_tx = net_done.clone();
    let (tx, rx) = tokio::sync::mpsc::channel::<StreamChunkEvent>(32);
    tokio::spawn(async move {
        let _active_stream = super::fetch_ops::fetch_ops_xhr_bg::BgNetActiveGuard::enter_stream();
        let mut net_total: usize = 0;
        let mut consecutive_empty: usize = 0;
        loop {
            let next = tokio::select! {
                biased;
                _ = abort_rx.wait_for(|v| *v) => break,
                res = live.chunk() => res,
            };
            match next {
                Ok(Some(chunk)) => {
                    if chunk.is_empty() {
                        super::fetch_ops::fetch_ops_xhr_bg::record_bg_stream_empty_chunk();
                        consecutive_empty += 1;
                        if consecutive_empty >= MAX_CONSECUTIVE_EMPTY_CHUNKS {
                            super::fetch_ops::fetch_ops_xhr_bg::record_bg_stream_empty_abort();
                            net_done_tx.send_replace(Some(net_total));
                            let _ = tx
                                .send(StreamChunkEvent::Error(
                                    "fetch stream aborted after consecutive empty chunks"
                                        .to_string(),
                                    diting_net::NetFailure::Other,
                                ))
                                .await;
                            break;
                        }
                        tokio::task::yield_now().await;
                        continue;
                    }
                    consecutive_empty = 0;
                    super::fetch_ops::fetch_ops_xhr_bg::record_bg_stream_chunk(chunk.len());
                    net_total = net_total.saturating_add(chunk.len());
                    let send_ok = tokio::select! {
                        biased;
                        _ = abort_rx.wait_for(|v| *v) => false,
                        res = tx.send(StreamChunkEvent::Chunk(chunk)) => res.is_ok(),
                    };
                    if !send_ok {
                        net_done_tx.send_replace(Some(net_total));
                        break;
                    }
                }
                Ok(None) => {
                    net_done_tx.send_replace(Some(net_total));
                    let _ = tx.send(StreamChunkEvent::Done).await;
                    break;
                }
                Err(e) => {
                    net_done_tx.send_replace(Some(net_total));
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
        net_done,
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

const MAX_LIVE_FETCH_STREAMS: usize = 1024;
const MAX_EVICTED_FETCH_STREAMS: usize = 512;

pub(crate) fn register_live_stream(
    state: &Rc<RefCell<OpState>>,
    stream: LiveFetchStream,
    resp: &mut FetchOpResponse,
) {
    let (sid, evicted) = {
        let op_state = state.borrow();
        let shared = op_state.borrow::<SharedState>();
        let gs = shared.borrow();
        let mut streams = gs.fetch_streams.borrow_mut();
        let mut evicted = Vec::new();
        let mut evicted_ids = Vec::new();
        while streams.len() >= MAX_LIVE_FETCH_STREAMS {
            let Some(&oldest_id) = streams.keys().min() else {
                break;
            };
            if let Some(old) = streams.remove(&oldest_id) {
                evicted.push(old);
                evicted_ids.push(oldest_id);
            }
        }
        let id = gs.next_fetch_stream_id.get();
        gs.next_fetch_stream_id.set(id.wrapping_add(1).max(1));
        streams.insert(id, Arc::new(stream));
        drop(streams);
        if !evicted_ids.is_empty() {
            let mut ev_q = gs.evicted_fetch_streams.borrow_mut();
            for oid in evicted_ids {
                while ev_q.len() >= MAX_EVICTED_FETCH_STREAMS {
                    ev_q.pop_front();
                }
                ev_q.push_back(oid);
            }
        }
        (id, evicted)
    };
    for old in evicted {
        old.aborted.send_replace(true);
    }
    resp.stream_id = Some(sid);
}

pub(crate) async fn handle_stream_op(
    state: &Rc<RefCell<OpState>>,
    stream_id_str: &str,
    method: &str,
) -> Result<FetchStreamReply, diting_runtime::JsErrorBox> {
    let done_reply = || FetchStreamReply {
        done: Some(true),
        ..FetchStreamReply::default()
    };
    let aborted_reply = || FetchStreamReply {
        aborted: true,
        ..FetchStreamReply::default()
    };
    let Ok(sid) = stream_id_str.parse::<u64>() else {
        return Ok(done_reply());
    };

    if method == "__DITING_STREAM_ABORT" {
        let stream_opt = {
            let op_state = state.borrow();
            let shared = op_state.borrow::<SharedState>();
            let gs = shared.borrow();

            let removed = gs.fetch_streams.borrow_mut().remove(&sid);
            if removed.is_none() {
                let mut ev_q = gs.evicted_fetch_streams.borrow_mut();
                if let Some(pos) = ev_q.iter().position(|&id| id == sid) {
                    ev_q.remove(pos);
                }
            }
            removed
        };
        if let Some(stream) = stream_opt {
            stream.aborted.send_replace(true);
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
        return Ok(aborted_reply());
    }

    if method == "__DITING_STREAM_WAIT_DONE" {
        let stream_opt = {
            let op_state = state.borrow();
            let shared = op_state.borrow::<SharedState>();
            let gs = shared.borrow();

            gs.fetch_streams.borrow().get(&sid).cloned()
        };
        let Some(stream) = stream_opt else {
            return Ok(done_reply());
        };
        let mut done_rx = stream.net_done.subscribe();
        let mut abort_rx = stream.aborted.subscribe();
        if let Some(total) = *done_rx.borrow() {
            return Ok(FetchStreamReply {
                done: Some(true),
                total_bytes: Some(total),
                ..FetchStreamReply::default()
            });
        }
        if *abort_rx.borrow() {
            return Ok(aborted_reply());
        }
        tokio::select! {
            biased;
            _ = abort_rx.wait_for(|v| *v) => {
                return Ok(aborted_reply());
            }
            res = done_rx.wait_for(|v| v.is_some()) => {
                let total = res.ok().and_then(|g| *g);
                return Ok(FetchStreamReply {
                    done: Some(true),
                    total_bytes: total,
                    ..FetchStreamReply::default()
                });
            }
        }
    }

    // __DITING_STREAM_READ
    let (stream_opt, was_evicted) = {
        let op_state = state.borrow();
        let shared = op_state.borrow::<SharedState>();
        let gs = shared.borrow();

        let found = gs.fetch_streams.borrow().get(&sid).cloned();
        let evicted = if found.is_none() {
            let mut ev_q = gs.evicted_fetch_streams.borrow_mut();
            if let Some(pos) = ev_q.iter().position(|&id| id == sid) {
                ev_q.remove(pos);
                true
            } else {
                false
            }
        } else {
            false
        };
        (found, evicted)
    };
    let Some(stream) = stream_opt else {
        if was_evicted {
            return Ok(FetchStreamReply {
                error: Some("fetch stream evicted: too many concurrent live fetch streams".into()),
                ..FetchStreamReply::default()
            });
        }
        return Ok(done_reply());
    };

    let mut abort_rx = stream.aborted.subscribe();
    if *abort_rx.borrow() {
        return Ok(aborted_reply());
    }

    let (read_res, coalesced_done) = {
        let mut guard = stream.channel.lock().await;
        let Some(ch) = guard.as_mut() else {
            return Ok(done_reply());
        };
        let ev = if let Some(p) = ch.peeked.take() {
            Some(p)
        } else {
            tokio::select! {
                biased;
                _ = abort_rx.wait_for(|v| *v) => {
                    *guard = None;
                    return Ok(aborted_reply());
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
                stream.aborted.send_replace(true);
                remove_stream(state, sid);
                return Ok(FetchStreamReply {
                    error: Some(format!(
                        "fetch response body exceeded limit of {} bytes",
                        stream.body_limit
                    )),
                    ..FetchStreamReply::default()
                });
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
            Ok(FetchStreamReply {
                done: Some(coalesced_done),
                chunk: Some(chunk.to_vec()),
                ..FetchStreamReply::default()
            })
        }
        Ok(None) => {
            finalize_completed_stream(state, sid, &stream).await;
            Ok(done_reply())
        }
        Err(None) => {
            remove_stream(state, sid);
            Ok(aborted_reply())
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
            Ok(FetchStreamReply {
                error: Some(reason),
                ..FetchStreamReply::default()
            })
        }
    }
}

async fn finalize_completed_stream(
    state: &Rc<RefCell<OpState>>,
    sid: u64,
    stream: &LiveFetchStream,
) {
    remove_stream(state, sid);
    let mut bytes = stream.bytes.lock().await;
    let total_len = stream.received_bytes.load(Ordering::Acquire);
    stream.net_done.send_if_modified(|v| {
        if v.is_none() {
            *v = Some(total_len);
            true
        } else {
            false
        }
    });
    if let (Some(cache_arc), Some(meta)) = (&stream.http_cache, &stream.cache_meta)
        && bytes.len() == total_len
    {
        cache_arc.store_fetch(diting_net::FetchCacheStore {
            origin: &meta.origin,
            url: &meta.url,
            cookie_fp: meta.cookie_fp,
            method: &stream.method,
            effective_mode: &meta.effective_mode,
            status: stream.status,
            status_text: &meta.status_text,
            resp_headers: &stream.response_headers,
            req_headers: &meta.req_headers,
            body: &bytes,
            encoded_body_size: total_len,
            content_encoding: &meta.content_encoding,
            tao_passed: meta.tao_passed,
            next_hop_protocol: &meta.next_hop_protocol,
        });
    }
    if !stream.recorded.swap(true, Ordering::AcqRel) {
        let raw_bytes = std::mem::take(&mut *bytes);
        drop(bytes);
        let stored_text = diting_net::decode_devtools_body(
            &raw_bytes,
            stream
                .response_headers
                .get("content-type")
                .map(String::as_str),
        );
        let mut req_headers = stream.request_headers.clone();
        if let Some(wid) = stream.worker_wid.as_ref() {
            req_headers.insert("__diting_worker_wid".to_string(), wid.clone());
        }
        let mut ev = FetchNetworkEvent {
            url: stream.url.clone(),
            method: stream.method.clone(),
            status: stream.status,
            response_headers: stream.response_headers.clone(),
            request_headers: req_headers,
            body_size: total_len,
            stored_text,
            raw_bytes,
            final_url: stream.final_url.clone(),
            redirects: stream.redirects.clone(),
            started: stream.started,
            post_data: stream.post_data.clone(),
        };
        let recorded = record_fetch_network_event(&state.borrow(), &mut ev, false);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn fetch_stream_evicted_sid_returns_error_not_done() {
        let op_state = Rc::new(RefCell::new(OpState::new()));
        let shared: SharedState = Rc::new(RefCell::new(super::super::state::JsState::new()));
        shared
            .borrow()
            .evicted_fetch_streams
            .borrow_mut()
            .push_back(42);
        op_state.borrow_mut().put(shared);

        // Evicted stream ID must surface an explicit error rather than silent 0-byte done.
        let evicted_reply = handle_stream_op(&op_state, "42", "__DITING_STREAM_READ")
            .await
            .unwrap();
        assert!(
            evicted_reply
                .error
                .as_deref()
                .is_some_and(|e| e.contains("evicted")),
            "expected evicted error reply, got {evicted_reply:?}"
        );
        assert_eq!(evicted_reply.done, None);

        // Normally completed / unknown stream ID still returns clean done without error.
        let normal_reply = handle_stream_op(&op_state, "999", "__DITING_STREAM_READ")
            .await
            .unwrap();
        assert_eq!(normal_reply.done, Some(true));
        assert_eq!(normal_reply.error, None);

        // Reading the evicted ID a second time after consumption does not re-error.
        let second_reply = handle_stream_op(&op_state, "42", "__DITING_STREAM_READ")
            .await
            .unwrap();
        assert_eq!(second_reply.done, Some(true));
        assert_eq!(second_reply.error, None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn snapshot_live_streams_reports_open_stream_metadata() {
        let (aborted, _) = tokio::sync::watch::channel(false);
        let (net_done, _) = tokio::sync::watch::channel::<Option<usize>>(None);
        let (_tx, rx) = tokio::sync::mpsc::channel::<StreamChunkEvent>(4);
        let ls = Arc::new(LiveFetchStream {
            channel: tokio::sync::Mutex::new(Some(StreamChannelState { rx, peeked: None })),
            aborted,
            net_done,
            recorded: std::sync::atomic::AtomicBool::new(false),
            bytes: tokio::sync::Mutex::new(Vec::new()),
            received_bytes: std::sync::atomic::AtomicUsize::new(128),
            body_limit: 1024 * 1024,
            url: "https://shop.example/stream".to_string(),
            method: "GET".to_string(),
            status: 200,
            response_headers: std::collections::HashMap::new(),
            request_headers: std::collections::HashMap::new(),
            final_url: "https://shop.example/stream".to_string(),
            redirects: Vec::new(),
            started: 1_700_000_000.0,
            post_data: None,
            intercept_row_id: None,
            worker_wid: None,
            http_cache: None,
            cache_meta: None,
        });
        let mut map = std::collections::HashMap::new();
        map.insert(7, ls);
        let snap = snapshot_live_streams(&map);
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].id, 7);
        assert_eq!(snap[0].url, "https://shop.example/stream");
        assert_eq!(snap[0].status, 200);
        assert_eq!(snap[0].received_bytes, 128);
        assert!(!snap[0].net_done);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wait_done_resolves_when_net_done_sent_before_subscribe() {
        let op_state = Rc::new(RefCell::new(OpState::new()));
        let shared: SharedState = Rc::new(RefCell::new(super::super::state::JsState::new()));
        let (aborted, _) = tokio::sync::watch::channel(false);
        let (net_done, _) = tokio::sync::watch::channel::<Option<usize>>(None);
        let (_tx, rx) = tokio::sync::mpsc::channel::<StreamChunkEvent>(4);
        // Simulate fast/localhost response finishing before JS subscribes:
        // receiver_count() == 0, so `send_replace` MUST store the value.
        assert_eq!(net_done.receiver_count(), 0);
        net_done.send_replace(Some(595_000));
        let ls = Arc::new(LiveFetchStream {
            channel: tokio::sync::Mutex::new(Some(StreamChannelState { rx, peeked: None })),
            aborted,
            net_done,
            recorded: std::sync::atomic::AtomicBool::new(false),
            bytes: tokio::sync::Mutex::new(Vec::new()),
            received_bytes: std::sync::atomic::AtomicUsize::new(595_000),
            body_limit: 1024 * 1024,
            url: "http://127.0.0.1/manifest.json".to_string(),
            method: "GET".to_string(),
            status: 200,
            response_headers: std::collections::HashMap::new(),
            request_headers: std::collections::HashMap::new(),
            final_url: "http://127.0.0.1/manifest.json".to_string(),
            redirects: Vec::new(),
            started: 1_700_000_000.0,
            post_data: None,
            intercept_row_id: None,
            worker_wid: None,
            http_cache: None,
            cache_meta: None,
        });
        shared.borrow().fetch_streams.borrow_mut().insert(9, ls);
        op_state.borrow_mut().put(shared);

        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            handle_stream_op(&op_state, "9", "__DITING_STREAM_WAIT_DONE"),
        )
        .await
        .expect("__DITING_STREAM_WAIT_DONE must not deadlock when net_done fired with 0 receivers")
        .unwrap();
        assert_eq!(reply.done, Some(true));
        assert_eq!(reply.total_bytes, Some(595_000));
    }
}
