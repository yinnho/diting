//! Streaming fetch response body transport (`__DITING_STREAM_READ` / `__DITING_STREAM_ABORT`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use diting_runtime::state::OpState;

use super::fetch_ops::{record_failed_fetch, record_fetch_network_event};
use super::fetch_walk::{FetchFailure, FetchNetworkEvent};
use super::state::{LiveFetchStream, SharedState};

pub(crate) fn register_live_stream(
    state: &Rc<RefCell<OpState>>,
    stream: LiveFetchStream,
    json: &mut String,
) {
    let sid = {
        let op_state = state.borrow();
        let shared = op_state.borrow::<SharedState>();
        let gs = shared.borrow();
        let id = gs.next_fetch_stream_id.get();
        gs.next_fetch_stream_id.set(id.wrapping_add(1).max(1));
        gs.fetch_streams.borrow_mut().insert(id, Arc::new(stream));
        id
    };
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
                record_failed_fetch(
                    &state.borrow(),
                    &FetchFailure {
                        url: stream.url.clone(),
                        method: stream.method.clone(),
                        reason: "net::ERR_ABORTED".to_string(),
                        kind: diting_net::NetFailure::Other,
                        final_url: stream.final_url.clone(),
                        redirects: stream.redirects.clone(),
                        started: stream.started,
                    },
                );
            }
            // Drop the underlying HTTP response to close the socket immediately.
            let mut guard = stream.resp.lock().await;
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

    let read_res = {
        let mut guard = stream.resp.lock().await;
        let Some(resp) = guard.as_mut() else {
            return Ok(r#"{"done":true}"#.to_string());
        };
        tokio::select! {
            biased;
            _ = abort_rx.wait_for(|v| *v) => {
                *guard = None;
                Err(None)
            }
            res = resp.chunk() => {
                match res {
                    Ok(Some(chunk)) => Ok(Some(chunk)),
                    Ok(None) => {
                        *guard = None;
                        Ok(None)
                    }
                    Err(e) => {
                        *guard = None;
                        Err(Some((e.to_string(), diting_net::classify_transport(&e))))
                    }
                }
            }
        }
    };

    match read_res {
        Ok(Some(chunk)) => {
            let mut acc = stream.bytes.lock().await;
            if acc.len().saturating_add(chunk.len()) > stream.body_limit {
                drop(acc);
                let _ = stream.aborted.send(true);
                remove_stream(state, sid);
                return Ok(serde_json::json!({
                    "error": format!("fetch response body exceeded limit of {} bytes", stream.body_limit),
                })
                .to_string());
            }
            acc.extend_from_slice(&chunk);
            Ok(serde_json::json!({
                "done": false,
                "bodyBase64": BASE64.encode(&chunk),
            })
            .to_string())
        }
        Ok(None) => {
            remove_stream(state, sid);
            if !stream.recorded.swap(true, Ordering::AcqRel) {
                let bytes = stream.bytes.lock().await;
                let stored_text = diting_net::decode_devtools_body(
                    &bytes,
                    stream
                        .response_headers
                        .get("content-type")
                        .map(String::as_str),
                );
                let b64 = BASE64.encode(&*bytes);
                let ev = FetchNetworkEvent {
                    url: stream.url.clone(),
                    method: stream.method.clone(),
                    status: stream.status,
                    response_headers: stream.response_headers.clone(),
                    request_headers: stream.request_headers.clone(),
                    body_size: bytes.len(),
                    stored_text,
                    resp_body_base64: b64,
                    final_url: stream.final_url.clone(),
                    redirects: stream.redirects.clone(),
                    started: stream.started,
                    post_data: stream.post_data.clone(),
                };
                let _ = record_fetch_network_event(&state.borrow(), &ev);
            }
            Ok(r#"{"done":true}"#.to_string())
        }
        Err(None) => {
            remove_stream(state, sid);
            Ok(r#"{"aborted":true}"#.to_string())
        }
        Err(Some((reason, kind))) => {
            remove_stream(state, sid);
            if !stream.recorded.swap(true, Ordering::AcqRel) {
                record_failed_fetch(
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
            }
            Ok(serde_json::json!({ "error": reason }).to_string())
        }
    }
}

fn remove_stream(state: &Rc<RefCell<OpState>>, sid: u64) {
    let op_state = state.borrow();
    let shared = op_state.borrow::<SharedState>();
    let gs = shared.borrow();
    gs.fetch_streams.borrow_mut().remove(&sid);
}
