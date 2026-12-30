//! Native W3C WebDriver BiDi WebSocket protocol face (`GET /session` standalone
//! and `GET /session/:sid` upgraded from Classic `POST /session` with
//! `webSocketUrl: true`) on the same port as REST, CDP, and WebDriver Classic.

pub(crate) mod browser_domain;
pub(crate) mod browsing_context;
pub(crate) mod browsing_context_frames;
pub(crate) mod classic_bridge;
pub(crate) mod dom_hooks_js;
pub(crate) mod downloads;
pub(crate) mod envelope;
pub(crate) mod hub;
pub(crate) mod input;
pub(crate) mod lifecycle;
pub(crate) mod log;
pub(crate) mod network;
pub(crate) mod popup;
pub(crate) mod push;
pub(crate) mod remote_value;
pub(crate) mod screencast;
pub(crate) mod script;
pub(crate) mod session_domain;
pub(crate) mod storage;

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Extension, Path};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use tokio::sync::{Mutex, RwLock, mpsc};

use crate::ws_upgrade::{Message, WebSocket, WebSocketUpgrade};

use envelope::{BidiError, BidiOut, BidiSocketDispatcher, err_frame, ok_frame, parse_frame};
pub(crate) use hub::BidiHub;
use hub::{BIDI_OUTBOX_CAPACITY, BidiClient, BidiClientPermit, BidiHubState};

pub(crate) const MAX_BIDI_CLIENTS: usize = 256;
const MAX_BIDI_WS_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_BIDI_WS_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Mount both Classic W3C WebDriver HTTP endpoints and native W3C WebDriver
/// BiDi WebSocket endpoints (`GET /session`, `GET /session/:sid`) sharing one
/// `BidiHub` bridge.
pub(crate) fn routes_with_webdriver() -> Router {
    let bidi_hub: BidiHub = Arc::new(Mutex::new(BidiHubState::default()));
    crate::webdriver::routes_with_bidi(bidi_hub)
}

/// `GET /session`: standalone W3C WebDriver BiDi WebSocket endpoint.
/// The client sends `session.status` / `session.new` over the socket.
pub(crate) async fn ws_standalone(
    Extension(hub): Extension<BidiHub>,
    ws: WebSocketUpgrade,
) -> Response {
    let permit = {
        let guard = hub.lock().await;
        BidiClientPermit::try_acquire(&guard, MAX_BIDI_CLIENTS)
    };
    let Some(permit) = permit else {
        return (StatusCode::SERVICE_UNAVAILABLE, "too many BiDi clients").into_response();
    };
    ws.max_message_size(MAX_BIDI_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_BIDI_WS_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            let client_id = hub.lock().await.alloc_client_id();
            let (outbox, inbox) = mpsc::channel(BIDI_OUTBOX_CAPACITY);
            let socket_sid = Arc::new(RwLock::new(None));
            run_bidi_socket(hub, socket, client_id, socket_sid, outbox, inbox).await;
        })
}

/// `GET /session/:sid`: attach a W3C WebDriver BiDi WebSocket client to a
/// Classic-upgraded (`webSocketUrl: true`) or existing BiDi session.
pub(crate) async fn ws_session(
    Extension(hub): Extension<BidiHub>,
    Path(sid): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    let check = {
        let guard = hub.lock().await;
        if !guard.sessions.contains_key(&sid) {
            Err((StatusCode::NOT_FOUND, "unknown BiDi session"))
        } else {
            BidiClientPermit::try_acquire(&guard, MAX_BIDI_CLIENTS)
                .ok_or((StatusCode::SERVICE_UNAVAILABLE, "too many BiDi clients"))
        }
    };
    let permit = match check {
        Ok(permit) => permit,
        Err(resp) => return resp.into_response(),
    };
    ws.max_message_size(MAX_BIDI_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_BIDI_WS_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            let (outbox, inbox) = mpsc::channel(BIDI_OUTBOX_CAPACITY);
            let attached = {
                let mut guard = hub.lock().await;
                if !guard.sessions.contains_key(&sid) {
                    None
                } else {
                    let cid = guard.alloc_client_id();
                    if let Some(session) = guard.sessions.get_mut(&sid) {
                        session.clients.insert(
                            cid,
                            BidiClient {
                                id: cid,
                                outbox: outbox.clone(),
                                subscriptions: HashMap::new(),
                            },
                        );
                        Some(cid)
                    } else {
                        None
                    }
                }
            };
            if let Some(client_id) = attached {
                let socket_sid = Arc::new(RwLock::new(Some(sid)));
                run_bidi_socket(hub, socket, client_id, socket_sid, outbox, inbox).await;
            }
        })
}

async fn run_bidi_socket(
    hub: BidiHub,
    mut socket: WebSocket,
    client_id: u64,
    socket_sid: Arc<RwLock<Option<String>>>,
    outbox: mpsc::Sender<String>,
    mut inbox: mpsc::Receiver<String>,
) {
    let (results_tx, mut results_rx) = mpsc::channel::<BidiOut>(1024);
    let mut dispatcher = BidiSocketDispatcher::default();

    'outer: loop {
        tokio::select! {
            biased;
            frame = inbox.recv() => {
                let Some(frame) = frame else { break };
                if socket.send(Message::Text(frame.into())).await.is_err() {
                    break;
                }
            }
            out = results_rx.recv() => {
                let Some(out) = out else { continue };
                let mut open = true;
                while let Ok(frame) = inbox.try_recv() {
                    if socket.send(Message::Text(frame.into())).await.is_err() {
                        open = false;
                        break;
                    }
                }
                if !open {
                    break 'outer;
                }
                for frame in out.frames {
                    if socket.send(Message::Text(frame.into())).await.is_err() {
                        open = false;
                        break;
                    }
                }
                if !open || out.close_socket {
                    break 'outer;
                }
            }
            message = socket.recv() => {
                let text = match message {
                    Some(Ok(Message::Text(text))) => text.to_string(),
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = socket.send(Message::Pong(payload)).await;
                        continue;
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => continue,
                };
                dispatcher.submit(
                    hub.clone(),
                    client_id,
                    socket_sid.clone(),
                    outbox.clone(),
                    results_tx.clone(),
                    text,
                );
            }
        }
    }

    // Close `inbox` BEFORE acquiring `socket_sid.write()` so any concurrent
    // `session.new` either observes `outbox.is_closed() == true` and rolls back
    // immediately, or has already published its `sid` for teardown here (P1-12).
    drop(inbox);
    let sid_opt = socket_sid.write().await.take();
    if let Some(sid) = sid_opt {
        let should_teardown = {
            let mut guard = hub.lock().await;
            if let Some(session) = guard.sessions.get_mut(&sid) {
                session.clients.remove(&client_id);
                session.is_standalone && session.clients.is_empty()
            } else {
                false
            }
        };
        if should_teardown {
            hub::close_bidi_session(&hub, &sid).await;
        }
    }
}

/// Parse and dispatch one incoming W3C WebDriver BiDi JSON-RPC frame.
pub(crate) async fn dispatch(
    hub: BidiHub,
    client_id: u64,
    socket_sid: Arc<RwLock<Option<String>>>,
    outbox: mpsc::Sender<String>,
    text: &str,
) -> BidiOut {
    let frame = match parse_frame(text) {
        Ok(f) => f,
        Err(err_json) => return BidiOut::from_frame(err_json),
    };
    let domain = frame.method.split('.').next().unwrap_or("");
    match domain {
        "session" => {
            match session_domain::dispatch(
                &hub,
                client_id,
                &socket_sid,
                &outbox,
                &frame.method,
                &frame.params,
            )
            .await
            {
                Ok(val) => BidiOut::from_frame(ok_frame(frame.id, val)),
                Err(err) => BidiOut::from_frame(err_frame(Some(frame.id), &err)),
            }
        }
        "browser" => {
            match browser_domain::dispatch(
                &hub,
                client_id,
                &socket_sid,
                &frame.method,
                &frame.params,
            )
            .await
            {
                Ok((val, true)) => BidiOut::closing(ok_frame(frame.id, val)),
                Ok((val, false)) => BidiOut::from_frame(ok_frame(frame.id, val)),
                Err(err) => BidiOut::from_frame(err_frame(Some(frame.id), &err)),
            }
        }
        "browsingContext" | "script" | "network" | "storage" | "input" => {
            let sid = match socket_sid.read().await.clone() {
                Some(s) => s,
                None => {
                    return BidiOut::from_frame(err_frame(
                        Some(frame.id),
                        &BidiError::invalid_session_id("no active BiDi session"),
                    ));
                }
            };
            let res = match domain {
                "browsingContext" => {
                    browsing_context::dispatch(&hub, &sid, &frame.method, &frame.params).await
                }
                "script" => script::dispatch(&hub, &sid, &frame.method, &frame.params).await,
                "network" => network::dispatch(&hub, &sid, &frame.method, &frame.params).await,
                "storage" => storage::dispatch(&hub, &sid, &frame.method, &frame.params).await,
                "input" => input::dispatch(&hub, &sid, &frame.method, &frame.params).await,
                _ => Err(BidiError::unknown_command(format!(
                    "unknown command: {}",
                    frame.method
                ))),
            };
            match res {
                Ok(val) => BidiOut::from_frame(ok_frame(frame.id, val)),
                Err(err) => BidiOut::from_frame(err_frame(Some(frame.id), &err)),
            }
        }
        _ => BidiOut::from_frame(err_frame(
            Some(frame.id),
            &BidiError::unknown_command(format!("unknown command: {}", frame.method)),
        )),
    }
}

#[cfg(test)]
mod tests;
