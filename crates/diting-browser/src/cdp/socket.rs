//! CDP WebSocket upgrade handlers, socket event loop, command dispatch,
//! and session event delivery helpers.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::ws_upgrade::{Message, WebSocket, WebSocketUpgrade};

use super::envelope::{self, event, fail};
use super::hub::{self, Attached, Hub, Out, SessionSlot};
use super::{
    Failure, SeedGate, SharedHub, UNKNOWN_SESSION, browser_id, page_method, page_of, page_side,
    target, workers,
};

const MAX_CDP_CLIENTS: usize = 256;
const MAX_CDP_WS_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_CDP_WS_FRAME_BYTES: usize = 16 * 1024 * 1024;

pub(super) async fn browser_ws(
    State(hub): State<SharedHub>,
    axum::Extension(seed): axum::Extension<SeedGate>,
    ws: WebSocketUpgrade,
    Path(id): Path<String>,
) -> Response {
    if id != browser_id() {
        return (StatusCode::NOT_FOUND, "unknown browser").into_response();
    }
    if hub.lock().await.clients.len() >= MAX_CDP_CLIENTS {
        return (StatusCode::SERVICE_UNAVAILABLE, "too many CDP clients").into_response();
    }
    target::ensure_initial_page(&hub, seed.as_deref()).await;
    ws.max_message_size(MAX_CDP_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_CDP_WS_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            let opened = {
                let mut g = hub.lock().await;
                (g.clients.len() < MAX_CDP_CLIENTS).then(|| g.open(None))
            };
            if let Some((client, home, inbox)) = opened {
                run_socket(hub, socket, client, home, inbox).await;
            }
        })
}

pub(super) async fn page_ws(
    State(hub): State<SharedHub>,
    ws: WebSocketUpgrade,
    Path(id): Path<String>,
) -> Response {
    let check = {
        let g = hub.lock().await;
        if !g.pages.contains_key(&id) {
            Err((StatusCode::NOT_FOUND, "unknown page"))
        } else if g.clients.len() >= MAX_CDP_CLIENTS {
            Err((StatusCode::SERVICE_UNAVAILABLE, "too many CDP clients"))
        } else {
            Ok(())
        }
    };
    if let Err(err_resp) = check {
        return err_resp.into_response();
    }
    ws.max_message_size(MAX_CDP_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_CDP_WS_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            let opened = {
                let mut g = hub.lock().await;
                (g.clients.len() < MAX_CDP_CLIENTS && g.pages.contains_key(&id))
                    .then(|| g.open(Some(id)))
            };
            if let Some((client, home, inbox)) = opened {
                run_socket(hub, socket, client, home, inbox).await;
            }
        })
}

/// One socket, browser or page. Commands come in from the socket, events
/// for it from other sockets come in through the inbox. A dropped outbox —
/// its page was closed, it ran `Browser.close` — ends the socket once what
/// is queued has gone out.
///
/// Each command's dispatch is spawned, not awaited in line: a paused
/// request makes the command that raised it (a navigate, an evaluate)
/// wait for the client's `Fetch.continueRequest` — which arrives on this
/// same socket, so the socket must keep reading while a command is in
/// flight. Engine ordering is unaffected: page commands reach the session
/// thread in the order they are sent, and the thread serializes them.
async fn run_socket(
    hub: SharedHub,
    mut socket: WebSocket,
    client: u64,
    home: Option<String>,
    mut inbox: mpsc::Receiver<String>,
) {
    let (results_tx, mut results_rx) = mpsc::channel::<Out>(1024);
    let mut dispatcher = envelope::SocketDispatcher::default();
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
                // Drain any events already queued in `inbox` (e.g. flushed via
                // `push.rs` before `flush_push_barrier` returned) so they always
                // precede the command's JSON-RPC response on the wire.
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
                hub::drain_spill(out.spill);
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
                    client,
                    home.clone(),
                    results_tx.clone(),
                    text,
                );
            }
        }
    }
    let (engine, cleanups, spill, disposed_contexts) = hub.lock().await.close_client(client);
    hub::drain_spill(spill);
    apply_detach_emulation_cleanups(cleanups).await;
    target::close_engine(hub.clone(), engine).await;
    diting::diting_js::ops::clear_storage_partition(&format!("cdp:{client}:"));
    for ctx in disposed_contexts {
        ctx.clear_storage();
    }
}

pub(super) async fn dispatch(hub: SharedHub, client: u64, home: Option<&str>, text: &str) -> Out {
    let envelope::Frame {
        id,
        session: named,
        method,
        params,
    } = match envelope::read(text) {
        Ok(frame) => frame,
        Err(out) => return out,
    };
    // A page websocket has the one session, its root level, and names no other.
    let session = match (&named, home) {
        (Some(_), Some(_)) => return refused(&id, None, -32001, UNKNOWN_SESSION),
        (Some(session), _) => Some(session.as_str()),
        (None, home) => home,
    };
    match dispatch_method(hub, client, &id, session, &method, &params).await {
        Ok(out) => out,
        Err(Failure::NotFound(method)) => {
            refused(&id, session, -32601, &format!("'{method}' wasn't found"))
        }
        Err(Failure::Invalid(message)) => refused(&id, session, -32602, &message),
        Err(Failure::Refused(message)) => refused(&id, session, -32000, &message),
        Err(Failure::Internal(message)) => refused(&id, session, -32603, &message),
        // Chrome's reply names no session for an id it does not know.
        Err(Failure::UnknownSession) => refused(&id, None, -32001, UNKNOWN_SESSION),
    }
}

fn refused(id: &Value, session: Option<&str>, code: i64, message: &str) -> Out {
    Out::from_frames(vec![fail(id, session, code, message)])
}

pub(super) async fn dispatch_method(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    // A session is its socket's: an id minted on another socket names
    // nothing here.
    let route = {
        let hub = hub.lock().await;
        match session.filter(|session| {
            hub.sessions
                .get(*session)
                .is_some_and(|slot| slot.client == client)
        }) {
            None if session.is_some() => return Err(Failure::UnknownSession),
            None => 0u8,
            Some(session) => {
                let slot = &hub.sessions[session];
                match &slot.attached {
                    Attached::Worker(_) => 2u8,
                    Attached::Page(_)
                        if !browser_domain(method) || method == "Target.setAutoAttach" =>
                    {
                        1u8
                    }
                    _ => 0u8,
                }
            }
        }
    };
    match (route, session) {
        (2, Some(session)) => workers::dispatch(hub, client, id, session, method, params).await,
        (1, Some(session)) => {
            let res = page_method(hub.clone(), id, session, method, params).await;
            if let Ok(ref out) = res {
                hub.lock().await.record_object_ids_in_out(session, out);
            }
            res
        }
        _ => target::browser_method(hub, client, id, session, method, params).await,
    }
}

/// `Browser.*` and `Target.*` are answered at the level they arrive on.
fn browser_domain(method: &str) -> bool {
    method.starts_with("Browser.") || method.starts_with("Target.")
}

pub(super) async fn apply_detach_emulation_cleanups(cleanups: Vec<hub::DetachCleanup>) {
    hub::apply_detach_cleanups(cleanups).await;
}

pub(super) async fn flush_push_barrier(hub: &SharedHub, session: &str) {
    let push_tx = {
        let guard = hub.lock().await;
        page_of(&guard, session)
            .ok()
            .and_then(|p| p.push_tx.clone())
    };
    if let Some(tx) = push_tx {
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        if tx
            .send(crate::session::SessionEvent::Barrier(std::sync::Arc::new(
                std::sync::Mutex::new(Some(done_tx)),
            )))
            .await
            .is_ok()
        {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), done_rx).await;
        }
    }
}

/// Synchronize the push event channel (never the session actor) when file
/// chooser interception is armed so any `Page.fileChooserOpened` emitted during
/// an input/DOM command lands strictly ahead of the command's reply without
/// blocking behind a post-click page navigation.
pub(super) async fn flush_file_chooser_barrier(hub: &SharedHub, session: &str) {
    let armed = {
        let guard = hub.lock().await;
        page_of(&guard, session).is_ok_and(|p| p.intercept_file_chooser)
    };
    if armed {
        flush_push_barrier(hub, session).await;
    }
}

/// Console events first, then the document.write load — for every session
/// of the page that runs the domain. Playwright's setContent clears
/// lifecycle when the debug tag arrives and then waits for `load`. A load
/// that lands first is wiped by that clear.
pub(super) fn side_frames(hub: &mut Hub, local: u64, session: &str, side: &Value, out: &mut Out) {
    if let Ok(target) = page_of(hub, session).map(|p| p.target_id.clone()) {
        page_side::page_side_frames(hub, local, &target, side, out);
    }
}

/// An event for one place: the socket a command came in on, or another
/// socket's outbox. The session it is written for is `None` on a root
/// level.
pub(super) fn deliver(
    hub: &Hub,
    out: &mut Out,
    local: u64,
    to: (u64, Option<String>),
    method: &str,
    params: Value,
) {
    if let Some(sid) = to.1.as_deref()
        && let Some(slot) = hub.sessions.get(sid)
        && !slot.flat
    {
        let inner = event(None, method, params);
        let parent = hub.parent_level(slot);
        let wrapped = event(
            parent.1.as_deref(),
            "Target.receivedMessageFromTarget",
            json!({
                "sessionId": slot.id,
                "message": inner,
                "targetId": slot.attached.id(),
            }),
        );
        if parent.0 == local {
            out.frames.push(wrapped);
        } else if let Some(c) = hub.clients.get(&parent.0) {
            out.spill.push((c.outbox.clone(), wrapped));
        }
        return;
    }
    let frame = event(to.1.as_deref(), method, params);
    if to.0 == local {
        out.frames.push(frame);
    } else if let Some(slot) = hub.clients.get(&to.0) {
        out.spill.push((slot.outbox.clone(), frame));
    }
}

/// An event for every session attached to `target` that `wants` it —
/// whatever socket it is on.
pub(super) fn to_sessions(
    hub: &Hub,
    out: &mut Out,
    local: u64,
    target: &str,
    wants: impl Fn(&SessionSlot) -> bool,
    method: &str,
    params: impl Fn() -> Value,
) {
    for slot in hub.sessions.values() {
        if !slot.on(target) || !wants(slot) {
            continue;
        }
        deliver(
            hub,
            out,
            local,
            (slot.client, hub.level(Some(&slot.id))),
            method,
            params(),
        );
    }
}

/// The socket a session speaks on: where its events go, and the one a
/// command from it keeps its frames on.
pub(super) fn local_of(hub: &Hub, session: &str) -> u64 {
    hub.sessions.get(session).map_or(0, |slot| slot.client)
}
