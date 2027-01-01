//! Real-time `/live` human-takeover WebSocket route (`GET /session/:id/live/ws`).
//!
//! Streams differential dirty-rect PNG frames using the 24-byte little-endian
//! binary header `[seq, dirty_x, dirty_y, dirty_w, dirty_h, render_ms, png...]`
//! alongside JSON `meta` status updates, and forwards live pointer/drag/touch/
//! wheel/key/text input directly into the session's V8 realm via
//! [`SessionCommand::LiveInput`].
//!
//! Zero `unsafe` (R3). Self-contained inside `routers/` (never imports another
//! face, R1b).

use axum::extract::Path;
use axum::response::{IntoResponse, Response};

use crate::session::{self, SessionCommand};
use crate::ws_upgrade::{WebSocketUpgrade, WebSocketUpgradeRejection};

use super::sessions::session_err;

#[cfg(any(feature = "screenshot", test))]
use diting::diting_js::{
    NativeInputOp, NativeKeyEvent, NativeKeyKind, NativeMouseEvent, NativeMouseKind,
    NativeTouchKind, NativeTouchPoint,
};

#[cfg(feature = "screenshot")]
use crate::ws_upgrade::{Message, WebSocket};
#[cfg(feature = "screenshot")]
use serde::Deserialize;
#[cfg(any(feature = "screenshot", test))]
use serde_json::json;
#[cfg(feature = "screenshot")]
use std::collections::HashMap;
#[cfg(feature = "screenshot")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "screenshot")]
use std::sync::{Arc, LazyLock, Mutex};
#[cfg(any(feature = "screenshot", test))]
use std::time::{Duration, Instant};

/// Maximum concurrent `/session/:id/live/ws` viewers across the entire process (P1-15).
#[cfg(any(feature = "screenshot", test))]
const MAX_LIVE_WS_GLOBAL: usize = 32;
/// Maximum concurrent `/session/:id/live/ws` viewers attached to one session (P1-15).
#[cfg(any(feature = "screenshot", test))]
const MAX_LIVE_WS_PER_SESSION: usize = 8;
/// Bounded per-viewer outbound queue capacity to prevent slow viewers from causing OOM.
#[cfg(feature = "screenshot")]
const LIVE_VIEWER_QUEUE_CAPACITY: usize = 64;

/// Fast post-input visual feedback interval (~60 Hz ceiling when settling).
#[cfg(feature = "screenshot")]
const BURST_POLL_INTERVAL: Duration = Duration::from_millis(16);
/// Minimum interval between frame captures while continuous drag moves stream in (~30 FPS).
#[cfg(feature = "screenshot")]
const DRAG_FRAME_MIN_INTERVAL: Duration = Duration::from_millis(33);
/// Active live-feedback poll interval (~25 FPS; 0 PNG encode when static).
#[cfg(feature = "screenshot")]
const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(40);
/// Idle duration without input or pixel changes before backing off to 5 Hz.
#[cfg(feature = "screenshot")]
const IDLE_BACKOFF_AFTER: Duration = Duration::from_millis(1500);
/// Idle heartbeat check interval (5 Hz; 0 PNG encode when unchanged).
#[cfg(feature = "screenshot")]
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Maximum accepted inbound WS control message size (1 MiB).
#[cfg(feature = "screenshot")]
const MAX_WS_MESSAGE_BYTES: usize = 1024 * 1024;

/// `GET /session/:id/live/ws` — real-time dirty-rect PNG stream + live input
/// passthrough for `/live` human takeover.
pub(crate) async fn session_live_ws_handler(
    Path(id): Path<String>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    // Verify session liveness read-only BEFORE upgrading so unknown/expired
    // sessions return HTTP 404 and dormant shells return HTTP 409 without
    // waking them.
    if let Err(err) =
        session::send_command_readonly(&id, |reply| SessionCommand::Url { reply }).await
    {
        return session_err(err).into_response();
    }

    #[cfg(not(feature = "screenshot"))]
    {
        let _ = ws;
        (
            axum::http::StatusCode::NOT_IMPLEMENTED,
            axum::Json(serde_json::json!({
                "error": "live WebSocket streaming requires the `screenshot` feature",
                "error_kind": "not_implemented",
            })),
        )
            .into_response()
    }

    #[cfg(feature = "screenshot")]
    {
        let ws = match ws {
            Ok(upgrade) => upgrade,
            Err(rejection) => return rejection.into_response(),
        };
        let (guard, rx) = match try_reserve_live_viewer(&id) {
            Ok(pair) => pair,
            Err(msg) => {
                return (
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    axum::Json(serde_json::json!({
                        "error": msg,
                        "error_kind": "too_many_connections",
                    })),
                )
                    .into_response();
            }
        };
        ws.max_message_size(MAX_WS_MESSAGE_BYTES)
            .on_upgrade(move |socket| run_live_ws(socket, id, guard, rx))
    }
}

#[cfg(feature = "screenshot")]
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum LiveClientOp {
    Mouse {
        phase: String,
        x: f64,
        y: f64,
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        buttons: Option<u64>,
        #[serde(default)]
        click_count: Option<u64>,
        #[serde(default)]
        modifiers: u64,
    },
    Touch {
        phase: String,
        x: f64,
        y: f64,
        #[serde(default)]
        id: Option<i64>,
    },
    Wheel {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        #[serde(default)]
        #[allow(dead_code)]
        modifiers: u64,
    },
    Key {
        phase: String,
        key: String,
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        modifiers: i64,
    },
    TextInput {
        text: String,
    },
    Refresh,
}

#[cfg(feature = "screenshot")]
#[derive(Clone, Debug, PartialEq)]
struct LiveMetaSnapshot {
    url: String,
    width: u32,
    height: u32,
    mobile: bool,
    challenge_active: bool,
    challenge_box: Option<[f32; 4]>,
}

#[cfg(feature = "screenshot")]
#[derive(Clone)]
struct LiveFramePacket {
    dirty_x: u32,
    dirty_y: u32,
    dirty_w: u32,
    dirty_h: u32,
    render_ms: u32,
    is_full: bool,
    png: Arc<Vec<u8>>,
}

#[cfg(feature = "screenshot")]
#[derive(Clone)]
enum LiveHubMsg {
    Meta(LiveMetaSnapshot),
    Frame(LiveFramePacket),
    Error {
        code: &'static str,
        message: String,
        fatal: bool,
    },
}

#[cfg(feature = "screenshot")]
struct LiveViewerSlot {
    tx: tokio::sync::mpsc::Sender<LiveHubMsg>,
    synced: bool,
    last_meta: Option<LiveMetaSnapshot>,
}

#[cfg(feature = "screenshot")]
struct LiveHubInner {
    viewers: HashMap<u64, LiveViewerSlot>,
    poller_task: Option<tokio::task::JoinHandle<()>>,
}

/// Per-session broadcast hub owning the single `LiveFrameDiff` poller so
/// multiple `/session/:id/live/ws` viewers never destructively steal each
/// other's `BandDiffState` dirty rectangles (P1-15).
#[cfg(feature = "screenshot")]
struct LiveSessionHub {
    session_id: String,
    inner: Mutex<LiveHubInner>,
    full_reset_requested: AtomicBool,
    input_burst: AtomicBool,
    activity_notify: tokio::sync::Notify,
}

#[cfg(feature = "screenshot")]
#[derive(Default)]
struct LiveWsRegistry {
    total_viewers: usize,
    next_viewer_id: u64,
    sessions: HashMap<String, Arc<LiveSessionHub>>,
}

#[cfg(feature = "screenshot")]
static LIVE_WS_REGISTRY: LazyLock<Mutex<LiveWsRegistry>> =
    LazyLock::new(|| Mutex::new(LiveWsRegistry::default()));

/// RAII viewer registration guard: decrements global + per-session viewer
/// counts and stops the per-session poller when the last viewer leaves.
#[cfg(feature = "screenshot")]
struct LiveViewerGuard {
    session_id: String,
    viewer_id: u64,
    hub: Arc<LiveSessionHub>,
    registry: &'static Mutex<LiveWsRegistry>,
}

#[cfg(feature = "screenshot")]
impl LiveViewerGuard {
    fn activate_poller(&self) {
        let mut inner = self.hub.inner.lock().unwrap_or_else(|e| e.into_inner());
        let needs_sync = inner
            .viewers
            .get(&self.viewer_id)
            .is_some_and(|v| !v.synced);
        if needs_sync {
            self.hub.full_reset_requested.store(true, Ordering::Release);
        }
        let need_spawn = inner.poller_task.as_ref().is_none_or(|h| h.is_finished());
        if need_spawn {
            let hub_bg = Arc::clone(&self.hub);
            inner.poller_task = Some(tokio::spawn(run_session_live_poller(hub_bg)));
        }
        drop(inner);
        self.hub.activity_notify.notify_one();
    }

    fn note_input_activity(&self) {
        self.hub.input_burst.store(true, Ordering::Release);
        self.hub.activity_notify.notify_one();
    }

    fn request_refresh(&self) {
        {
            let mut inner = self.hub.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(slot) = inner.viewers.get_mut(&self.viewer_id) {
                slot.synced = false;
            }
        }
        self.hub.full_reset_requested.store(true, Ordering::Release);
        self.hub.activity_notify.notify_one();
    }
}

#[cfg(feature = "screenshot")]
impl Drop for LiveViewerGuard {
    fn drop(&mut self) {
        // Strict lock order: registry -> hub.inner.
        let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        let mut inner = self.hub.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.viewers.remove(&self.viewer_id).is_some() {
            reg.total_viewers = reg.total_viewers.saturating_sub(1);
        }
        if inner.viewers.is_empty() {
            if let Some(task) = inner.poller_task.take() {
                task.abort();
            }
            drop(inner);
            if reg
                .sessions
                .get(&self.session_id)
                .is_some_and(|existing| Arc::ptr_eq(existing, &self.hub))
            {
                reg.sessions.remove(&self.session_id);
            }
        }
    }
}

#[cfg(feature = "screenshot")]
fn try_reserve_live_viewer_in(
    registry: &'static Mutex<LiveWsRegistry>,
    session_id: &str,
    max_per_session: usize,
    max_global: usize,
) -> Result<(LiveViewerGuard, tokio::sync::mpsc::Receiver<LiveHubMsg>), String> {
    let mut reg = registry.lock().unwrap_or_else(|e| e.into_inner());
    if reg.total_viewers >= max_global {
        return Err(format!(
            "too many active live WebSocket viewers (max {max_global} global)"
        ));
    }
    let hub = reg
        .sessions
        .entry(session_id.to_string())
        .or_insert_with(|| {
            Arc::new(LiveSessionHub {
                session_id: session_id.to_string(),
                inner: Mutex::new(LiveHubInner {
                    viewers: HashMap::new(),
                    poller_task: None,
                }),
                full_reset_requested: AtomicBool::new(true),
                input_burst: AtomicBool::new(false),
                activity_notify: tokio::sync::Notify::new(),
            })
        })
        .clone();
    let mut inner = hub.inner.lock().unwrap_or_else(|e| e.into_inner());
    if inner.viewers.len() >= max_per_session {
        let empty = inner.viewers.is_empty();
        drop(inner);
        if empty {
            reg.sessions.remove(session_id);
        }
        return Err(format!(
            "too many live WebSocket viewers for session (max {max_per_session} per session)"
        ));
    }
    reg.next_viewer_id = reg.next_viewer_id.wrapping_add(1).max(1);
    let viewer_id = reg.next_viewer_id;
    reg.total_viewers += 1;
    let (tx, rx) = tokio::sync::mpsc::channel(LIVE_VIEWER_QUEUE_CAPACITY);
    inner.viewers.insert(
        viewer_id,
        LiveViewerSlot {
            tx,
            synced: false,
            last_meta: None,
        },
    );
    hub.full_reset_requested.store(true, Ordering::Release);
    drop(inner);
    drop(reg);
    hub.activity_notify.notify_one();
    Ok((
        LiveViewerGuard {
            session_id: session_id.to_string(),
            viewer_id,
            hub,
            registry,
        },
        rx,
    ))
}

#[cfg(feature = "screenshot")]
fn try_reserve_live_viewer(
    session_id: &str,
) -> Result<(LiveViewerGuard, tokio::sync::mpsc::Receiver<LiveHubMsg>), String> {
    try_reserve_live_viewer_in(
        &LIVE_WS_REGISTRY,
        session_id,
        MAX_LIVE_WS_PER_SESSION,
        MAX_LIVE_WS_GLOBAL,
    )
}

#[cfg(feature = "screenshot")]
enum BroadcastOutcome {
    FrameSent,
    Unchanged,
    Stop,
}

#[cfg(feature = "screenshot")]
async fn poll_and_broadcast_once(hub: &LiveSessionHub, reset: bool) -> BroadcastOutcome {
    let payload = match session::send_command_readonly(&hub.session_id, |reply| {
        SessionCommand::LiveFrameDiff { reset, reply }
    })
    .await
    {
        Ok(frame) => frame,
        Err(err) => {
            let fatal =
                is_fatal_session_error(&err) || matches!(err, session::SessionError::Dormant(_));
            let code = session_error_code(&err);
            let msg = err.to_string();
            let inner = hub.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut any_alive = false;
            for slot in inner.viewers.values() {
                if !slot.tx.is_closed() {
                    any_alive = true;
                    let _ = slot.tx.try_send(LiveHubMsg::Error {
                        code,
                        message: msg.clone(),
                        fatal,
                    });
                }
            }
            return if fatal || !any_alive {
                BroadcastOutcome::Stop
            } else {
                BroadcastOutcome::Unchanged
            };
        }
    };

    let meta = LiveMetaSnapshot {
        url: payload.url,
        width: payload.width,
        height: payload.height,
        mobile: payload.mobile,
        challenge_active: payload.challenge_active,
        challenge_box: payload.challenge_box,
    };
    let frame_pkt = if !payload.unchanged && !payload.png.is_empty() {
        let is_full = payload.dirty_x == 0
            && payload.dirty_y == 0
            && payload.dirty_w == payload.width
            && payload.dirty_h == payload.height;
        Some(LiveFramePacket {
            dirty_x: payload.dirty_x,
            dirty_y: payload.dirty_y,
            dirty_w: payload.dirty_w,
            dirty_h: payload.dirty_h,
            render_ms: payload.render_ms,
            is_full,
            png: Arc::new(payload.png),
        })
    } else {
        None
    };

    let mut need_followup_full = false;
    let mut any_alive = false;
    {
        let mut inner = hub.inner.lock().unwrap_or_else(|e| e.into_inner());
        for slot in inner.viewers.values_mut() {
            if slot.tx.is_closed() {
                continue;
            }
            any_alive = true;
            if slot.last_meta.as_ref() != Some(&meta) {
                match slot.tx.try_send(LiveHubMsg::Meta(meta.clone())) {
                    Ok(()) => {
                        slot.last_meta = Some(meta.clone());
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                        slot.synced = false;
                        need_followup_full = true;
                        continue;
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => continue,
                }
            }
            if let Some(ref pkt) = frame_pkt {
                if !slot.synced && !pkt.is_full {
                    need_followup_full = true;
                    continue;
                }
                match slot.tx.try_send(LiveHubMsg::Frame(pkt.clone())) {
                    Ok(()) => {
                        if pkt.is_full {
                            slot.synced = true;
                        }
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                        // Slow viewer dropped a frame: mark unsynced so it
                        // recovers cleanly on a full frame instead of applying
                        // later dirty rects over stale pixels.
                        slot.synced = false;
                        need_followup_full = true;
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {}
                }
            } else if !slot.synced {
                need_followup_full = true;
            }
        }
    }
    if need_followup_full {
        hub.full_reset_requested.store(true, Ordering::Release);
    }
    if !any_alive {
        BroadcastOutcome::Stop
    } else if frame_pkt.is_some() {
        BroadcastOutcome::FrameSent
    } else {
        BroadcastOutcome::Unchanged
    }
}

#[cfg(feature = "screenshot")]
async fn run_session_live_poller(hub: Arc<LiveSessionHub>) {
    let initial_reset = hub.full_reset_requested.swap(false, Ordering::AcqRel);
    if matches!(
        poll_and_broadcast_once(&hub, initial_reset).await,
        BroadcastOutcome::Stop
    ) {
        return;
    }

    let now = Instant::now();
    let mut last_frame_poll_at = now;
    let mut last_activity_at = now;
    let mut fast_burst_pending = false;

    loop {
        let has_viewers = {
            let inner = hub.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.viewers.values().any(|v| !v.tx.is_closed())
        };
        if !has_viewers {
            break;
        }

        let reset_now = hub.full_reset_requested.load(Ordering::Acquire);
        let interval = if reset_now {
            Duration::ZERO
        } else if fast_burst_pending {
            BURST_POLL_INTERVAL
        } else if last_activity_at.elapsed() < IDLE_BACKOFF_AFTER {
            ACTIVE_POLL_INTERVAL
        } else {
            IDLE_POLL_INTERVAL
        };
        let next_poll_at = last_frame_poll_at + interval;

        let poll_now = if reset_now {
            true
        } else {
            let notified = hub.activity_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if hub.full_reset_requested.load(Ordering::Acquire) {
                true
            } else if hub.input_burst.swap(false, Ordering::AcqRel) {
                last_activity_at = Instant::now();
                fast_burst_pending = true;
                last_frame_poll_at.elapsed() >= DRAG_FRAME_MIN_INTERVAL
            } else {
                tokio::select! {
                    biased;
                    _ = &mut notified => {
                        if hub.full_reset_requested.load(Ordering::Acquire) {
                            true
                        } else if hub.input_burst.swap(false, Ordering::AcqRel) {
                            last_activity_at = Instant::now();
                            fast_burst_pending = true;
                            last_frame_poll_at.elapsed() >= DRAG_FRAME_MIN_INTERVAL
                        } else {
                            false
                        }
                    }
                    _ = tokio::time::sleep_until(next_poll_at.into()) => {
                        fast_burst_pending = false;
                        true
                    }
                }
            }
        };

        if !poll_now {
            continue;
        }
        let reset = hub.full_reset_requested.swap(false, Ordering::AcqRel);
        if reset {
            fast_burst_pending = false;
            last_activity_at = Instant::now();
        }
        let out = poll_and_broadcast_once(&hub, reset).await;
        last_frame_poll_at = Instant::now();
        match out {
            BroadcastOutcome::FrameSent => {
                last_activity_at = Instant::now();
            }
            BroadcastOutcome::Unchanged => {}
            BroadcastOutcome::Stop => break,
        }
    }
}

#[cfg(feature = "screenshot")]
async fn run_live_ws(
    mut socket: WebSocket,
    session_id: String,
    guard: LiveViewerGuard,
    mut rx: tokio::sync::mpsc::Receiver<LiveHubMsg>,
) {
    let mut seq: u32 = 0;
    let mut held_buttons: u64 = 0;
    let mut touch_state = LiveTouchState::default();
    guard.activate_poller();

    loop {
        tokio::select! {
            biased;
            maybe_hub = rx.recv() => {
                let Some(hub_msg) = maybe_hub else { break };
                match hub_msg {
                    LiveHubMsg::Meta(meta) => {
                        let meta_txt = json!({
                            "event": "meta",
                            "session": session_id,
                            "url": meta.url,
                            "width": meta.width,
                            "height": meta.height,
                            "mobile": meta.mobile,
                            "challenge_active": meta.challenge_active,
                            "challenge_box": meta.challenge_box,
                        })
                        .to_string();
                        if socket.send(Message::Text(meta_txt.into())).await.is_err() {
                            break;
                        }
                    }
                    LiveHubMsg::Frame(pkt) => {
                        seq = seq.wrapping_add(1);
                        let bin = encode_binary_frame(
                            seq,
                            pkt.dirty_x,
                            pkt.dirty_y,
                            pkt.dirty_w,
                            pkt.dirty_h,
                            pkt.render_ms,
                            &pkt.png,
                        );
                        if socket.send(Message::Binary(bin.into())).await.is_err() {
                            break;
                        }
                    }
                    LiveHubMsg::Error { code, message, fatal } => {
                        let ok = send_ws_error(&mut socket, &session_id, code, &message).await;
                        if fatal || !ok {
                            break;
                        }
                    }
                }
            }
            maybe_msg = socket.recv() => {
                match maybe_msg {
                    Some(Ok(Message::Text(text))) => {
                        match handle_client_text(
                            &mut socket,
                            &session_id,
                            &text,
                            &mut held_buttons,
                            &mut touch_state,
                        ).await {
                            InputAction::Close => break,
                            InputAction::Ignored => {}
                            InputAction::RefreshNow => {
                                guard.request_refresh();
                            }
                            InputAction::Dispatched => {
                                guard.note_input_activity();
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_) | Message::Binary(_) | Message::Frame(_))) => {}
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                }
            }
        }
    }
    drop(guard);
}

#[cfg(feature = "screenshot")]
enum InputAction {
    Dispatched,
    RefreshNow,
    Ignored,
    Close,
}

#[cfg(feature = "screenshot")]
async fn handle_client_text(
    socket: &mut WebSocket,
    session_id: &str,
    raw: &str,
    held_buttons: &mut u64,
    touch_state: &mut LiveTouchState,
) -> InputAction {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return InputAction::Ignored;
    }
    let op: LiveClientOp = match serde_json::from_str(trimmed) {
        Ok(parsed) => parsed,
        Err(err) => {
            let _ = send_ws_error(
                socket,
                session_id,
                "invalid_command",
                &format!("invalid JSON command: {err}"),
            )
            .await;
            return InputAction::Ignored;
        }
    };

    let native_ops: Vec<NativeInputOp> = match op {
        LiveClientOp::Refresh => return InputAction::RefreshNow,
        LiveClientOp::Mouse {
            phase,
            x,
            y,
            button,
            buttons,
            click_count,
            modifiers,
        } => {
            let Some(ev) = build_mouse_op(
                &phase,
                x,
                y,
                button.as_deref(),
                buttons,
                click_count,
                modifiers,
                held_buttons,
            ) else {
                return InputAction::Ignored;
            };
            vec![ev]
        }
        LiveClientOp::Touch { phase, x, y, id } => {
            let Some(ev) = build_touch_op(&phase, x, y, id, touch_state) else {
                return InputAction::Ignored;
            };
            vec![ev]
        }
        LiveClientOp::Wheel { x, y, dx, dy, .. } => {
            if !x.is_finite() || !y.is_finite() || !dx.is_finite() || !dy.is_finite() {
                return InputAction::Ignored;
            }
            vec![NativeInputOp::Wheel { x, y, dx, dy }]
        }
        LiveClientOp::Key {
            phase,
            key,
            code,
            text,
            modifiers,
        } => {
            let Some(evs) =
                build_key_ops(&phase, &key, code.as_deref(), text.as_deref(), modifiers)
            else {
                return InputAction::Ignored;
            };
            evs
        }
        LiveClientOp::TextInput { text } => {
            if text.is_empty() {
                return InputAction::Ignored;
            }
            vec![NativeInputOp::InsertText { text }]
        }
    };

    for native_op in native_ops {
        if let Err(err) = session::send_command(session_id, |reply| SessionCommand::LiveInput {
            op: native_op,
            reply,
        })
        .await
        {
            let fatal = is_fatal_session_error(&err);
            let code = session_error_code(&err);
            let _ = send_ws_error(socket, session_id, code, &err.to_string()).await;
            if fatal {
                return InputAction::Close;
            }
        }
    }
    InputAction::Dispatched
}

#[cfg(feature = "screenshot")]
fn is_fatal_session_error(err: &session::SessionError) -> bool {
    matches!(
        err,
        session::SessionError::NotFound(_)
            | session::SessionError::Expired(_)
            | session::SessionError::ThreadDied(_)
    )
}

#[cfg(feature = "screenshot")]
fn session_error_code(err: &session::SessionError) -> &'static str {
    match err {
        session::SessionError::NotFound(_) | session::SessionError::Expired(_) => "not_found",
        session::SessionError::Dormant(_) => "dormant",
        session::SessionError::ThreadDied(_) => "session_died",
        session::SessionError::Eval(_) => "eval_error",
        session::SessionError::Command(_) => "command_error",
    }
}

#[cfg(feature = "screenshot")]
async fn send_ws_error(
    socket: &mut WebSocket,
    session_id: &str,
    code: &str,
    message: &str,
) -> bool {
    let txt = json!({
        "event": "error",
        "session": session_id,
        "code": code,
        "message": message,
    })
    .to_string();
    socket.send(Message::Text(txt.into())).await.is_ok()
}

/// Encode a 24-byte little-endian dirty-rect header followed by raw PNG bytes:
/// `[seq, dirty_x, dirty_y, dirty_w, dirty_h, render_ms, png_bytes...]`.
#[cfg(any(feature = "screenshot", test))]
fn encode_binary_frame(
    seq: u32,
    dirty_x: u32,
    dirty_y: u32,
    dirty_w: u32,
    dirty_h: u32,
    render_ms: u32,
    png: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(24 + png.len());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&dirty_x.to_le_bytes());
    out.extend_from_slice(&dirty_y.to_le_bytes());
    out.extend_from_slice(&dirty_w.to_le_bytes());
    out.extend_from_slice(&dirty_h.to_le_bytes());
    out.extend_from_slice(&render_ms.to_le_bytes());
    out.extend_from_slice(png);
    out
}

/// Self-contained mouse wire-command parser maintaining `held_buttons` per WS
/// connection (`left = 1`, `right = 2`, `middle = 4`).
#[cfg(any(feature = "screenshot", test))]
#[allow(clippy::too_many_arguments)]
fn build_mouse_op(
    phase: &str,
    x: f64,
    y: f64,
    button: Option<&str>,
    explicit_buttons: Option<u64>,
    click_count: Option<u64>,
    modifiers: u64,
    held_buttons: &mut u64,
) -> Option<NativeInputOp> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let kind = match phase.trim().to_ascii_lowercase().as_str() {
        "down" => NativeMouseKind::Down,
        "move" => NativeMouseKind::Move,
        "up" => NativeMouseKind::Up,
        _ => return None,
    };
    let (button_code, mask) = match button
        .unwrap_or("left")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "left" => (0u8, 1u64),
        "right" => (2u8, 2u64),
        "middle" => (1u8, 4u64),
        "back" => (3u8, 8u64),
        "forward" => (4u8, 16u64),
        "none" => (0u8, 0u64),
        _ => (0u8, 1u64),
    };
    let (ev_button, ev_buttons, ev_clicks) = match kind {
        NativeMouseKind::Down => {
            *held_buttons |= mask;
            if let Some(b) = explicit_buttons {
                *held_buttons = b;
            }
            (button_code, *held_buttons, click_count.unwrap_or(1))
        }
        NativeMouseKind::Move => {
            if let Some(b) = explicit_buttons {
                *held_buttons = b;
            }
            (0, *held_buttons, click_count.unwrap_or(0))
        }
        NativeMouseKind::Up => {
            *held_buttons &= !mask;
            if let Some(b) = explicit_buttons {
                *held_buttons = b;
            }
            (button_code, *held_buttons, click_count.unwrap_or(1))
        }
    };
    Some(NativeInputOp::Mouse(NativeMouseEvent {
        kind,
        x,
        y,
        button_code: ev_button,
        buttons: ev_buttons,
        click_count: ev_clicks,
        modifiers,
    }))
}

#[cfg(any(feature = "screenshot", test))]
#[derive(Debug, Default)]
struct LiveTouchState {
    next_id: i64,
    active: Option<ActiveTouchStroke>,
}

#[cfg(any(feature = "screenshot", test))]
#[derive(Debug, Clone)]
struct ActiveTouchStroke {
    id: i64,
    rng: u64,
    radius_x: f64,
    radius_y: f64,
    rotation_angle: f64,
    force: f64,
    last_x: f64,
    last_y: f64,
}

#[cfg(any(feature = "screenshot", test))]
impl ActiveTouchStroke {
    fn next_u64(rng: &mut u64) -> u64 {
        let mut z = *rng;
        z ^= z >> 12;
        z ^= z << 25;
        z ^= z >> 27;
        *rng = z;
        z.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Uniform pseudo-random value in `[-1.0, 1.0]`.
    fn next_signed(rng: &mut u64) -> f64 {
        let bits = Self::next_u64(rng) >> 11;
        let unit = (bits as f64) * (1.0 / ((1u64 << 53) as f64));
        unit * 2.0 - 1.0
    }

    fn start(id: i64, x: f64, y: f64) -> Self {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        let mut h = RandomState::new().build_hasher();
        h.write_i64(id);
        h.write_u64(x.to_bits());
        h.write_u64(y.to_bits());
        let mut rng = h.finish() ^ 0x9e37_79b9_7f4a_7c15;
        if rng == 0 {
            rng = 0xd1b5_4a32_d192_ed03;
        }
        let radius_x = (13.6 + 1.9 * Self::next_signed(&mut rng)).clamp(11.0, 18.0);
        let radius_y = (radius_x + 0.7 + 1.2 * Self::next_signed(&mut rng)).clamp(11.0, 18.0);
        let rotation_angle =
            (((9.0 + 7.5 * Self::next_signed(&mut rng)).clamp(0.0, 28.0)) * 10.0).round() / 10.0;
        let force = (((0.50 + 0.08 * Self::next_signed(&mut rng)).clamp(0.38, 0.62)) * 1000.0)
            .round()
            / 1000.0;
        Self {
            id,
            rng,
            radius_x,
            radius_y,
            rotation_angle,
            force,
            last_x: x,
            last_y: y,
        }
    }

    fn step_move(&mut self, x: f64, y: f64) {
        let dist = (x - self.last_x).hypot(y - self.last_y);
        let vel_bias = (dist * 0.012).min(0.45);
        let prev_rx = self.radius_x;
        let ux = Self::next_signed(&mut self.rng);
        let drift_x =
            ux.signum() * (0.08 + 0.32 * ux.abs()) + vel_bias * 0.6 + (14.4 - self.radius_x) * 0.08;
        let mut next_rx = (self.radius_x + drift_x).clamp(11.0, 18.0);
        if (next_rx - prev_rx).abs() < 0.04 {
            next_rx = if prev_rx > 14.5 {
                prev_rx - 0.12
            } else {
                prev_rx + 0.12
            };
        }
        self.radius_x = (next_rx * 100.0).round() / 100.0;

        let uy = Self::next_signed(&mut self.rng);
        let drift_y =
            uy.signum() * (0.08 + 0.34 * uy.abs()) + vel_bias * 0.5 + (14.9 - self.radius_y) * 0.08;
        self.radius_y = ((self.radius_y + drift_y).clamp(11.0, 18.0) * 100.0).round() / 100.0;

        let rot_step = Self::next_signed(&mut self.rng) * 0.9;
        self.rotation_angle =
            (((self.rotation_angle + rot_step).clamp(0.0, 35.0)) * 10.0).round() / 10.0;

        let target_force = 0.78 + 0.11 * Self::next_signed(&mut self.rng);
        let jitter = 0.035 * Self::next_signed(&mut self.rng);
        let next_f = self.force + (target_force - self.force) * 0.5 + jitter;
        self.force = (next_f.clamp(0.60, 0.95) * 1000.0).round() / 1000.0;

        self.last_x = x;
        self.last_y = y;
    }

    fn finish(&mut self) {
        let relax_x = 0.35 + 0.35 * Self::next_signed(&mut self.rng).abs();
        let relax_y = 0.35 + 0.35 * Self::next_signed(&mut self.rng).abs();
        self.radius_x = ((self.radius_x - relax_x).clamp(11.0, 18.0) * 100.0).round() / 100.0;
        self.radius_y = ((self.radius_y - relax_y).clamp(11.0, 18.0) * 100.0).round() / 100.0;
        self.force = 0.0;
    }
}

#[cfg(any(feature = "screenshot", test))]
fn build_touch_op(
    phase: &str,
    x: f64,
    y: f64,
    explicit_id: Option<i64>,
    touch_state: &mut LiveTouchState,
) -> Option<NativeInputOp> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let kind = match phase.trim().to_ascii_lowercase().as_str() {
        "down" => NativeTouchKind::Start,
        "move" => NativeTouchKind::Move,
        "up" => NativeTouchKind::End,
        "cancel" => NativeTouchKind::Cancel,
        _ => return None,
    };
    let pt = match kind {
        NativeTouchKind::Start => {
            let id = explicit_id.unwrap_or_else(|| {
                let id = touch_state.next_id;
                touch_state.next_id += 1;
                id
            });
            let stroke = ActiveTouchStroke::start(id, x, y);
            let p = NativeTouchPoint {
                id: stroke.id,
                x,
                y,
                radius_x: stroke.radius_x,
                radius_y: stroke.radius_y,
                rotation_angle: stroke.rotation_angle,
                force: stroke.force,
            };
            touch_state.active = Some(stroke);
            p
        }
        NativeTouchKind::Move => {
            let stroke = touch_state.active.get_or_insert_with(|| {
                let id = explicit_id.unwrap_or_else(|| {
                    let id = touch_state.next_id;
                    touch_state.next_id += 1;
                    id
                });
                ActiveTouchStroke::start(id, x, y)
            });
            stroke.step_move(x, y);
            NativeTouchPoint {
                id: stroke.id,
                x,
                y,
                radius_x: stroke.radius_x,
                radius_y: stroke.radius_y,
                rotation_angle: stroke.rotation_angle,
                force: stroke.force,
            }
        }
        NativeTouchKind::End | NativeTouchKind::Cancel => {
            let mut stroke = touch_state.active.take().unwrap_or_else(|| {
                let id = explicit_id.unwrap_or_else(|| {
                    let id = touch_state.next_id;
                    touch_state.next_id += 1;
                    id
                });
                ActiveTouchStroke::start(id, x, y)
            });
            stroke.finish();
            NativeTouchPoint {
                id: stroke.id,
                x,
                y,
                radius_x: stroke.radius_x,
                radius_y: stroke.radius_y,
                rotation_angle: stroke.rotation_angle,
                force: 0.0,
            }
        }
    };
    Some(NativeInputOp::Touch {
        kind,
        points: vec![pt],
    })
}

#[cfg(any(feature = "screenshot", test))]
fn build_key_ops(
    phase: &str,
    key: &str,
    code_opt: Option<&str>,
    text_opt: Option<&str>,
    modifiers: i64,
) -> Option<Vec<NativeInputOp>> {
    let make = |kind: NativeKeyKind| {
        let is_up = matches!(kind, NativeKeyKind::KeyUp);
        let has_cmd_mod = (modifiers & 0b0111) != 0;
        let (norm_key, derived_code, vk, derived_text) = derive_key_spec(key);
        let code = code_opt
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(derived_code);
        let text = if is_up {
            String::new()
        } else if let Some(explicit) = text_opt.filter(|s| !s.is_empty()) {
            explicit.to_string()
        } else if has_cmd_mod {
            String::new()
        } else {
            derived_text
        };
        NativeInputOp::Key(NativeKeyEvent {
            kind,
            key: norm_key,
            code,
            text,
            modifiers,
            vk,
            repeat: false,
            commands: Vec::new(),
        })
    };
    match phase.trim().to_ascii_lowercase().as_str() {
        "down" => Some(vec![make(NativeKeyKind::KeyDown)]),
        "up" => Some(vec![make(NativeKeyKind::KeyUp)]),
        "" | "press" => Some(vec![
            make(NativeKeyKind::KeyDown),
            make(NativeKeyKind::KeyUp),
        ]),
        _ => None,
    }
}

#[cfg(any(feature = "screenshot", test))]
fn derive_key_spec(key: &str) -> (String, String, i64, String) {
    match key {
        "ArrowUp" => ("ArrowUp".into(), "ArrowUp".into(), 38, String::new()),
        "ArrowDown" => ("ArrowDown".into(), "ArrowDown".into(), 40, String::new()),
        "ArrowLeft" => ("ArrowLeft".into(), "ArrowLeft".into(), 37, String::new()),
        "ArrowRight" => ("ArrowRight".into(), "ArrowRight".into(), 39, String::new()),
        "Enter" | "\r" | "\n" => ("Enter".into(), "Enter".into(), 13, "\r".into()),
        "Escape" | "Esc" => ("Escape".into(), "Escape".into(), 27, String::new()),
        "Backspace" => ("Backspace".into(), "Backspace".into(), 8, String::new()),
        "Tab" => ("Tab".into(), "Tab".into(), 9, String::new()),
        " " | "Space" | "Spacebar" => (" ".into(), "Space".into(), 32, " ".into()),
        "Delete" => ("Delete".into(), "Delete".into(), 46, String::new()),
        "Home" => ("Home".into(), "Home".into(), 36, String::new()),
        "End" => ("End".into(), "End".into(), 35, String::new()),
        "PageUp" => ("PageUp".into(), "PageUp".into(), 33, String::new()),
        "PageDown" => ("PageDown".into(), "PageDown".into(), 34, String::new()),
        "Shift" => ("Shift".into(), "ShiftLeft".into(), 16, String::new()),
        "Control" => ("Control".into(), "ControlLeft".into(), 17, String::new()),
        "Alt" => ("Alt".into(), "AltLeft".into(), 18, String::new()),
        "Meta" => ("Meta".into(), "MetaLeft".into(), 91, String::new()),
        other => {
            let mut chars = other.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                if ch.is_ascii_alphabetic() {
                    let upper = ch.to_ascii_uppercase();
                    return (
                        other.to_string(),
                        format!("Key{upper}"),
                        upper as i64,
                        other.to_string(),
                    );
                }
                if ch.is_ascii_digit() {
                    return (
                        other.to_string(),
                        format!("Digit{ch}"),
                        ch as i64,
                        other.to_string(),
                    );
                }
                let text = if ch.is_control() {
                    String::new()
                } else {
                    other.to_string()
                };
                return (other.to_string(), String::new(), 0, text);
            }
            (other.to_string(), other.to_string(), 0, String::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_held_buttons_bitmask_tracks_down_move_up() {
        let mut held = 0u64;
        let down = build_mouse_op("down", 10.0, 20.0, Some("left"), None, None, 0, &mut held)
            .expect("down");
        assert_eq!(held, 1);
        assert!(matches!(
            down,
            NativeInputOp::Mouse(NativeMouseEvent {
                kind: NativeMouseKind::Down,
                button_code: 0,
                buttons: 1,
                click_count: 1,
                ..
            })
        ));
        let mv = build_mouse_op("move", 30.0, 40.0, None, None, None, 0, &mut held).expect("move");
        assert_eq!(held, 1);
        assert!(matches!(
            mv,
            NativeInputOp::Mouse(NativeMouseEvent {
                kind: NativeMouseKind::Move,
                buttons: 1,
                ..
            })
        ));
        let up =
            build_mouse_op("up", 30.0, 40.0, Some("left"), None, None, 0, &mut held).expect("up");
        assert_eq!(held, 0);
        assert!(matches!(
            up,
            NativeInputOp::Mouse(NativeMouseEvent {
                kind: NativeMouseKind::Up,
                buttons: 0,
                ..
            })
        ));
    }

    #[test]
    fn binary_frame_header_encodes_24_le_bytes_plus_png() {
        let png = b"\x89PNG\r\n\x1a\ntest";
        let frame = encode_binary_frame(2, 16, 24, 120, 80, 7, png);
        assert_eq!(frame.len(), 24 + png.len());
        assert_eq!(u32::from_le_bytes(frame[0..4].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(frame[4..8].try_into().unwrap()), 16);
        assert_eq!(u32::from_le_bytes(frame[8..12].try_into().unwrap()), 24);
        assert_eq!(u32::from_le_bytes(frame[12..16].try_into().unwrap()), 120);
        assert_eq!(u32::from_le_bytes(frame[16..20].try_into().unwrap()), 80);
        assert_eq!(u32::from_le_bytes(frame[20..24].try_into().unwrap()), 7);
        assert_eq!(&frame[24..], png);
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn live_ws_streams_dirty_rect_png_and_forwards_realtime_mouse_drag_and_drop() {
        use futures_util::{SinkExt as _, StreamExt as _};
        use tokio_tungstenite::tungstenite::Message as WsMsg;
        use tower::ServiceExt as _;

        // 1. Unknown session ID must return HTTP 404 (not 500).
        let missing_resp = crate::build_core_router()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/session/nonexistent-live-ws-id/live/ws")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            missing_resp.status(),
            axum::http::StatusCode::NOT_FOUND,
            "unknown session must return HTTP 404"
        );

        // 2. Boot an ephemeral Axum server with `build_core_router()`.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, crate::build_core_router()).await;
        });

        // Also confirm a real WS client handshake to an unknown session gets HTTP 404.
        let bad_ws_url = format!("ws://{addr}/session/missing-ws-session/live/ws");
        match tokio_tungstenite::connect_async(&bad_ws_url).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                assert_eq!(resp.status(), axum::http::StatusCode::NOT_FOUND);
            }
            other => panic!("expected HTTP 404 on unknown WS session, got {other:?}"),
        }

        // 3. Create a real session and load an interactive drag + wheel + challenge page.
        let sid = {
            let mut mgr = crate::session::SESSIONS.lock().await;
            mgr.create(
                None,
                false,
                Vec::new(),
                None,
                Some(120),
                Some((Some(480), Some(360), false)),
                false,
                false,
                None,
            )
        };

        let html = r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; padding: 0; width: 480px; height: 360px; background: #101820; overflow: hidden; }
  #tile { position: absolute; left: 40px; top: 30px; width: 80px; height: 44px; background: #d93025; }
  #zone { position: absolute; left: 220px; top: 30px; width: 100px; height: 50px; background: #334455; }
  #thumb { position: absolute; left: 40px; top: 92px; width: 44px; height: 30px; background: #e3b341; }
  #scroller { position: absolute; left: 40px; top: 140px; width: 220px; height: 140px; overflow-y: auto; background: #1e2833; }
  #tall { height: 900px; background: linear-gradient(#263238, #37474f); }
  .baxia-dialog { position: absolute; left: 310px; top: 140px; width: 140px; height: 120px; background: #222a33; }
</style>
</head>
<body>
  <div id="tile" draggable="true"></div>
  <div id="zone"></div>
  <div id="thumb"></div>
  <div id="scroller"><div id="tall"></div></div>
  <div class="baxia-dialog"></div>
  <script>
    window.__dndDropped = null;
    window.__sliderDragging = false;
    window.__sliderMoves = 0;
    window.__sliderX = 40;
    const tile = document.getElementById('tile');
    const zone = document.getElementById('zone');
    const thumb = document.getElementById('thumb');
    tile.addEventListener('dragstart', (e) => {
      e.dataTransfer.setData('text/plain', 'tile-ok');
    });
    zone.addEventListener('dragover', (e) => {
      e.preventDefault();
    });
    zone.addEventListener('drop', (e) => {
      e.preventDefault();
      window.__dndDropped = e.dataTransfer.getData('text/plain');
      zone.style.background = '#22aa44';
    });
    thumb.addEventListener('mousedown', (e) => {
      window.__sliderDragging = true;
      window.__downButtons = e.buttons;
    });
    window.addEventListener('mousemove', (e) => {
      if (!window.__sliderDragging) return;
      window.__sliderMoves++;
      window.__sliderX = Math.round(e.clientX);
      thumb.style.left = (e.clientX - 22) + 'px';
    });
    window.addEventListener('mouseup', () => {
      window.__sliderDragging = false;
    });
  </script>
</body>
</html>"##;

        crate::session::send_command(&sid, |reply| SessionCommand::SetContent {
            html: html.to_string(),
            reply,
        })
        .await
        .expect("set interactive test HTML");

        // 4. Connect via real WebSocket to `/session/:id/live/ws`.
        let ws_url = format!("ws://{addr}/session/{sid}/live/ws");
        let (mut ws, _resp) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .expect("connect to /session/:id/live/ws");

        let decode_png = |png: &[u8]| -> (u32, u32) {
            assert!(
                png.starts_with(b"\x89PNG\r\n\x1a\n"),
                "binary payload must begin with PNG signature"
            );
            let decoder = diting_png::Decoder::new(std::io::Cursor::new(png));
            let reader = decoder.read_info().expect("valid PNG header");
            let info = reader.info();
            (info.width, info.height)
        };

        // 5. Expect initial `meta` JSON event.
        let meta_msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await
            .expect("timed out waiting for meta")
            .expect("ws open")
            .expect("ws ok");
        let WsMsg::Text(meta_txt) = meta_msg else {
            panic!("expected initial text meta event, got {meta_msg:?}");
        };
        let meta: serde_json::Value = serde_json::from_str(&meta_txt).unwrap();
        assert_eq!(meta["event"], "meta");
        assert_eq!(meta["session"], sid);
        assert_eq!(meta["width"], 480);
        assert_eq!(meta["height"], 360);
        assert_eq!(meta["challenge_active"], true);
        let cbox = meta["challenge_box"]
            .as_array()
            .expect("visible baxia-dialog must report challenge_box");
        assert_eq!(cbox.len(), 4);

        // 6. Expect initial full binary PNG frame (seq == 1).
        let frame1_msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await
            .expect("timed out waiting for initial binary PNG frame")
            .expect("ws open")
            .expect("ws ok");
        let WsMsg::Binary(bin1) = frame1_msg else {
            panic!("expected binary frame 1, got {frame1_msg:?}");
        };
        assert!(bin1.len() > 24);
        let seq1 = u32::from_le_bytes(bin1[0..4].try_into().unwrap());
        let x1 = u32::from_le_bytes(bin1[4..8].try_into().unwrap());
        let y1 = u32::from_le_bytes(bin1[8..12].try_into().unwrap());
        let w1 = u32::from_le_bytes(bin1[12..16].try_into().unwrap());
        let h1 = u32::from_le_bytes(bin1[16..20].try_into().unwrap());
        assert_eq!(seq1, 1);
        assert_eq!((x1, y1, w1, h1), (0, 0, 480, 360));
        assert_eq!(decode_png(&bin1[24..]), (480, 360));

        // 7a. Send live HTML5 draggable="true" mouse down -> move -> move -> up
        // dragging `#tile` onto `#zone`.
        for cmd in [
            json!({"op":"mouse","phase":"down","x":80,"y":52,"button":"left","click_count":1,"modifiers":0}),
            json!({"op":"mouse","phase":"move","x":160,"y":52,"button":"left","modifiers":0}),
            json!({"op":"mouse","phase":"move","x":260,"y":52,"button":"left","modifiers":0}),
            json!({"op":"mouse","phase":"up","x":260,"y":52,"button":"left","click_count":1,"modifiers":0}),
        ] {
            ws.send(WsMsg::Text(cmd.to_string().into())).await.unwrap();
        }

        // Expect a second tight dirty-rect binary PNG frame (`seq == 2`).
        let bin2 = loop {
            let msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
                .await
                .expect("timed out waiting for post-drag dirty-rect frame")
                .expect("ws open")
                .expect("ws ok");
            match msg {
                WsMsg::Binary(b) => break b,
                WsMsg::Text(_) => continue,
                other => panic!("unexpected WS message: {other:?}"),
            }
        };
        assert!(bin2.len() > 24);
        let seq2 = u32::from_le_bytes(bin2[0..4].try_into().unwrap());
        let w2 = u32::from_le_bytes(bin2[12..16].try_into().unwrap());
        let h2 = u32::from_le_bytes(bin2[16..20].try_into().unwrap());
        assert_eq!(seq2, 2);
        assert_eq!(decode_png(&bin2[24..]), (w2, h2));
        assert!(
            (w2 as u64) * (h2 as u64) < 480 * 360,
            "HTML5 drop update should emit a tight dirty sub-rect, got {w2}x{h2}"
        );

        // 7b. Also test custom pointer slider drag (`#thumb` without `draggable`).
        for cmd in [
            json!({"op":"mouse","phase":"down","x":60,"y":106,"button":"left","click_count":1,"modifiers":0}),
            json!({"op":"mouse","phase":"move","x":140,"y":106,"button":"left","modifiers":0}),
            json!({"op":"mouse","phase":"move","x":220,"y":106,"button":"left","modifiers":0}),
            json!({"op":"mouse","phase":"up","x":220,"y":106,"button":"left","click_count":1,"modifiers":0}),
        ] {
            ws.send(WsMsg::Text(cmd.to_string().into())).await.unwrap();
        }

        let bin3 = loop {
            let msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
                .await
                .expect("timed out waiting for post-slider dirty-rect frame")
                .expect("ws open")
                .expect("ws ok");
            match msg {
                WsMsg::Binary(b) => break b,
                WsMsg::Text(_) => continue,
                other => panic!("unexpected WS message: {other:?}"),
            }
        };
        let seq3 = u32::from_le_bytes(bin3[0..4].try_into().unwrap());
        let w3 = u32::from_le_bytes(bin3[12..16].try_into().unwrap());
        let h3 = u32::from_le_bytes(bin3[16..20].try_into().unwrap());
        assert!(seq3 >= 3);
        assert_eq!(decode_png(&bin3[24..]), (w3, h3));

        // Verify BOTH HTML5 drag-and-drop AND custom pointer slider drag mutated DOM!
        let drag_state = crate::session::send_command(&sid, |reply| SessionCommand::Eval {
            script: "({ dnd: window.__dndDropped, sliderMoves: window.__sliderMoves, sliderX: window.__sliderX, downButtons: window.__downButtons })".to_string(),
            timeout_ms: Some(5000),
            reply,
        })
        .await
        .expect("eval drag state");
        assert_eq!(drag_state["dnd"], json!("tile-ok"));
        assert!(
            drag_state["sliderMoves"].as_f64().unwrap_or(0.0) >= 2.0,
            "expected >= 2 live mousemoves during slider drag, got {drag_state}"
        );
        assert_eq!(drag_state["sliderX"].as_f64(), Some(220.0));
        assert_eq!(drag_state["downButtons"].as_f64(), Some(1.0));

        // 8. Send `wheel` over the `overflow-y: auto` container and verify `scrollTop > 0`.
        ws.send(WsMsg::Text(
            json!({"op":"wheel","x":140,"y":200,"dx":0,"dy":180,"modifiers":0})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();

        let mut scrolled_ok = false;
        for _ in 0..20 {
            let st = crate::session::send_command(&sid, |reply| SessionCommand::Eval {
                script: "document.getElementById('scroller').scrollTop".to_string(),
                timeout_ms: Some(5000),
                reply,
            })
            .await
            .expect("eval scrollTop");
            if st.as_f64().unwrap_or(0.0) > 0.0 {
                scrolled_ok = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            scrolled_ok,
            "wheel over #scroller must advance scrollTop > 0"
        );

        let _ = ws.close(None).await;
        crate::session::close_session_and_wait(&sid).await;
        server_task.abort();
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn live_ws_and_screenshot_render_and_touch_cross_origin_iframe() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        use futures_util::{SinkExt as _, StreamExt as _};
        use tokio_tungstenite::tungstenite::Message as WsMsg;

        let decode_rgba = |png_bytes: &[u8]| -> (u32, u32, Vec<u8>) {
            let img = diting::diting_layout::image::decode_bytes(png_bytes).expect("valid png");
            (img.width, img.height, img.rgba.to_vec())
        };

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, crate::build_core_router()).await;
        });

        // Mobile session so `/live` WS meta must report `mobile: true`.
        let sid = {
            let mut mgr = crate::session::SESSIONS.lock().await;
            mgr.create(
                None,
                false,
                Vec::new(),
                None,
                Some(120),
                Some((Some(320), Some(320), true)),
                false,
                false,
                None,
            )
        };

        // Load top page first and delay 90 ms before dynamically inserting the
        // cross-origin iframe so the iframe's `performance.timeOrigin` lags the
        // parent's by >= 90 ms — proving `TouchEvent.timeStamp` is synced to the
        // iframe's clock rather than the top document's.
        let top_html = r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; padding: 0; width: 320px; height: 320px; background: #ffffff; overflow: hidden; }
  iframe { position: absolute; left: 20px; top: 20px; width: 200px; height: 200px; border: 0; }
</style>
</head>
<body></body>
</html>"##;

        crate::session::send_command(&sid, |reply| SessionCommand::SetContent {
            html: top_html.to_string(),
            reply,
        })
        .await
        .expect("set_content");

        tokio::time::sleep(Duration::from_millis(90)).await;

        let mount_script = r##"
(() => {
            const ifr = document.createElement('iframe');
            ifr.id = 'xo';
            ifr.setAttribute('sandbox', 'allow-scripts');
            ifr.srcdoc = `<!doctype html><html><body style="margin:0;width:200px;height:200px;background:#e02020"><div id="pad" style="width:200px;height:200px;background:#e02020"></div><script>
              var okStart=false, okMove=false, rxs=[];
              var pad=document.getElementById('pad');
              function tsOk(e){ return Math.abs(e.timeStamp - performance.now()) < 60; }
              pad.addEventListener('touchstart', function(e){
                if (e instanceof TouchEvent && e.isTrusted && e.touches instanceof TouchList && e.touches.length===1 && e.touches[0] instanceof Touch && tsOk(e)) {
                  okStart=true; rxs.push(e.touches[0].radiusX);
                }
              });
              pad.addEventListener('touchmove', function(e){
                if (okStart && e instanceof TouchEvent && e.isTrusted && e.touches instanceof TouchList && e.touches.length===1 && e.touches[0] instanceof Touch && tsOk(e)) {
                  okMove=true; rxs.push(e.touches[0].radiusX);
                }
              });
              pad.addEventListener('touchend', function(e){
                var varied = rxs.length >= 2 && rxs.some(function(v){ return Math.abs(v - rxs[0]) > 0.01; });
                if (okStart && okMove && varied && e instanceof TouchEvent && e.isTrusted && e.changedTouches instanceof TouchList && e.changedTouches.length===1 && e.changedTouches[0] instanceof Touch && tsOk(e)) {
                  pad.style.background='#20d040';
                  document.body.style.background='#20d040';
                }
              });
            <\/script></body></html>`;
            document.body.appendChild(ifr);
            return ifr.contentDocument === null;
        })()"##;

        // Confirm SOP blocks `contentDocument` on the sandboxed cross-origin iframe.
        let sop_null = crate::session::send_command(&sid, |reply| SessionCommand::Eval {
            script: mount_script.to_string(),
            timeout_ms: Some(5000),
            reply,
        })
        .await
        .expect("mount xo iframe");
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(
            sop_null,
            json!(true),
            "test iframe must be genuinely cross-origin (contentDocument === null)"
        );

        // Verify `/live` HTML exposes Fit mode toggle and gate-overlay dedup.
        let live_html = include_str!("../../../../web/live.html");
        assert!(
            live_html.contains("id=\"fitMode\"")
                && live_html.contains("syncFitButton")
                && live_html.contains("isFullViewport"),
            "/live page must include Fit viewport scaling and overlay deduplication"
        );

        // 1. Verify REST `/session/:id/screenshot` composites the cross-origin iframe (red pixels).
        let shot_raw =
            crate::session::send_screenshot(&sid, None, None, false, None, false, Some(1.0))
                .await
                .expect("session screenshot");
        let shot_json: serde_json::Value = serde_json::from_str(&shot_raw).expect("shot json");
        let shot_png = STANDARD
            .decode(shot_json["image_base64"].as_str().expect("base64"))
            .expect("decode b64");
        let (sw, sh, srgba) = decode_rgba(&shot_png);
        assert_eq!((sw, sh), (320, 320));
        let px_idx = (100usize * sw as usize + 100usize) * 4;
        assert!(
            srgba[px_idx] > 200 && srgba[px_idx + 1] < 60 && srgba[px_idx + 2] < 60,
            "session screenshot must composite cross-origin iframe red pixels at (100,100), got {:?}",
            &srgba[px_idx..px_idx + 4]
        );

        // 2. Connect to `/live/ws`, verify `meta.mobile === true` and initial red frame.
        let ws_url = format!("ws://{addr}/session/{sid}/live/ws");
        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .expect("connect /live/ws");
        let meta_txt = match tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("meta timeout")
            .expect("ws stream")
            .expect("ws msg")
        {
            WsMsg::Text(t) => t,
            other => panic!("expected text meta, got {other:?}"),
        };
        let meta: serde_json::Value = serde_json::from_str(&meta_txt).unwrap();
        assert_eq!(meta["event"], "meta");
        assert_eq!(
            meta["mobile"],
            json!(true),
            "mobile session must advertise mobile:true in /live WS meta"
        );

        let bin1 = match tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("frame1 timeout")
            .expect("ws stream")
            .expect("ws msg")
        {
            WsMsg::Binary(b) => b,
            other => panic!("expected binary frame1, got {other:?}"),
        };
        let (fw, fh, frgba) = decode_rgba(&bin1[24..]);
        assert_eq!((fw, fh), (320, 320));
        let f_idx = (100usize * fw as usize + 100usize) * 4;
        assert!(
            frgba[f_idx] > 200 && frgba[f_idx + 1] < 60 && frgba[f_idx + 2] < 60,
            "/live initial frame must composite cross-origin iframe red pixels, got {:?}",
            &frgba[f_idx..f_idx + 4]
        );

        // 3. Dispatch real-time touch drag inside the cross-origin iframe and verify
        // `TouchEvent`/`Touch` `instanceof` + `isTrusted` succeed and turn it green.
        for msg in [
            json!({"op":"touch","phase":"down","x":60,"y":100}),
            json!({"op":"touch","phase":"move","x":130,"y":100}),
            json!({"op":"touch","phase":"up","x":180,"y":100}),
        ] {
            ws.send(WsMsg::Text(msg.to_string().into())).await.unwrap();
        }

        let mut saw_green = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(600), ws.next()).await {
                Ok(Some(Ok(WsMsg::Binary(bin)))) if bin.len() > 24 => {
                    let (_, _, rgba) = decode_rgba(&bin[24..]);
                    if rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|p| p[1] > 180 && p[0] < 60 && p[2] < 90)
                    {
                        saw_green = true;
                        break;
                    }
                }
                Ok(Some(Ok(WsMsg::Text(_)))) => continue,
                _ => break,
            }
        }
        assert!(
            saw_green,
            "/live must stream green dirty-rect update after TouchEvent drag inside cross-origin iframe"
        );

        let _ = ws.close(None).await;
        crate::session::close_session_and_wait(&sid).await;
        server_task.abort();
    }

    #[tokio::test]
    async fn session_create_locale_timezone_and_geo_inferred_timezone() {
        // 1. Explicit `locale` + `timezone` overrides apply before navigation.
        let sid_explicit = {
            let mut mgr = crate::session::SESSIONS.lock().await;
            mgr.create_with_strict_direct(
                None,
                false,
                false,
                Vec::new(),
                None,
                Some(120),
                crate::runtime_pool::SessionOverrides {
                    locale: Some("zh-CN".to_string()),
                    timezone: Some("Asia/Shanghai".to_string()),
                    ..Default::default()
                },
                false,
                false,
                None,
            )
        };
        crate::session::send_command(&sid_explicit, |reply| SessionCommand::SetContent {
            html: "<html><body>ok</body></html>".to_string(),
            reply,
        })
        .await
        .expect("set_content explicit");
        let explicit_info = crate::session::send_command(&sid_explicit, |reply| {
            SessionCommand::Eval {
                script: "({ lang: navigator.language, tz: Intl.DateTimeFormat().resolvedOptions().timeZone, off: new Date(Date.UTC(2026, 0, 15, 0, 0, 0)).getTimezoneOffset() })".to_string(),
                timeout_ms: Some(5000),
                reply,
            }
        })
        .await
        .expect("eval explicit");
        assert_eq!(explicit_info["lang"], json!("zh-CN"));
        assert_eq!(explicit_info["tz"], json!("Asia/Shanghai"));
        assert_eq!(explicit_info["off"], json!(-480));
        crate::session::close_session_and_wait(&sid_explicit).await;

        // 2. Explicit Nanjing `geolocation` WITHOUT explicit `timezone` must infer
        // `Asia/Shanghai` (UTC+8, offset -480) instead of falling back to `America/New_York`.
        let sid_geo = {
            let mut mgr = crate::session::SESSIONS.lock().await;
            mgr.create_with_strict_direct(
                None,
                false,
                false,
                Vec::new(),
                None,
                Some(120),
                crate::runtime_pool::SessionOverrides {
                    geolocation: Some((32.0603, 118.7969, 20.0)),
                    ..Default::default()
                },
                false,
                false,
                None,
            )
        };
        crate::session::send_command(&sid_geo, |reply| SessionCommand::SetContent {
            html: "<html><body>geo</body></html>".to_string(),
            reply,
        })
        .await
        .expect("set_content geo");
        let geo_info = crate::session::send_command(&sid_geo, |reply| SessionCommand::Eval {
            script: "({ tz: Intl.DateTimeFormat().resolvedOptions().timeZone, off: new Date(Date.UTC(2026, 0, 15, 0, 0, 0)).getTimezoneOffset() })".to_string(),
            timeout_ms: Some(5000),
            reply,
        })
        .await
        .expect("eval geo");
        assert_eq!(geo_info["tz"], json!("Asia/Shanghai"));
        assert_eq!(geo_info["off"], json!(-480));
        crate::session::close_session_and_wait(&sid_geo).await;
    }

    #[tokio::test]
    async fn delete_session_interrupts_busy_loop_promptly() {
        let sid = {
            let mut mgr = crate::session::SESSIONS.lock().await;
            mgr.create(
                None,
                false,
                Vec::new(),
                None,
                Some(120),
                None,
                false,
                false,
                None,
            )
        };
        crate::session::send_command(&sid, |reply| SessionCommand::SetContent {
            html: "<html><body>spin</body></html>".to_string(),
            reply,
        })
        .await
        .expect("set_content");

        // Launch a long V8 spin loop on the session in the background.
        let sid_eval = sid.clone();
        let eval_task = tokio::spawn(async move {
            let _ = crate::session::send_command(&sid_eval, |reply| SessionCommand::Eval {
                script: "for (;;) {}".to_string(),
                timeout_ms: Some(15_000),
                reply,
            })
            .await;
        });

        // Wait briefly so V8 enters the spin loop, then close the session.
        tokio::time::sleep(Duration::from_millis(120)).await;
        let t0 = Instant::now();
        let closed = crate::session::close_session_and_wait(&sid).await;
        let elapsed = t0.elapsed();
        let _ = tokio::time::timeout(Duration::from_secs(2), eval_task).await;
        assert!(
            closed,
            "close_session_and_wait must succeed on busy-loop session"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "DELETE /session must interrupt busy loop quickly, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn delete_session_interrupts_timer_spin_loop_promptly() {
        let sid = {
            let mut mgr = crate::session::SESSIONS.lock().await;
            mgr.create(
                None,
                false,
                Vec::new(),
                None,
                Some(120),
                None,
                false,
                false,
                None,
            )
        };
        crate::session::send_command(&sid, |reply| SessionCommand::SetContent {
            html: "<html><body>timer-spin</body></html>".to_string(),
            reply,
        })
        .await
        .expect("set_content");

        // Schedule an infinite loop inside a `setTimeout` callback (executes
        // in `Vm::poll` -> `pump_native_turn`, outside direct `eval`).
        let _ = crate::session::send_command(&sid, |reply| SessionCommand::Eval {
            script: "setTimeout(() => { for (;;) {} }, 40); true".to_string(),
            timeout_ms: Some(5_000),
            reply,
        })
        .await;

        // Wait until the timer fires and spins inside `pump_native_turn`.
        tokio::time::sleep(Duration::from_millis(140)).await;
        let t0 = Instant::now();
        let closed = crate::session::close_session_and_wait(&sid).await;
        let elapsed = t0.elapsed();
        assert!(
            closed,
            "close_session_and_wait must succeed on timer spin-loop session"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "DELETE /session must interrupt timer spin loop promptly, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn p1_9_delete_session_interrupts_initial_start_url_and_cross_doc_busy_loops() {
        use axum::Router;
        use axum::response::Html;
        use axum::routing::get;
        use std::sync::Arc;
        use tokio::sync::Notify;

        diting::diting_net::client::set_allow_private_network(true);
        let spin1_served = Arc::new(Notify::new());
        let spin2_served = Arc::new(Notify::new());
        let s1 = Arc::clone(&spin1_served);
        let s2 = Arc::clone(&spin2_served);

        let fixture = Router::new()
            .route(
                "/spin-initial",
                get(move || {
                    let s1 = Arc::clone(&s1);
                    async move {
                        s1.notify_waiters();
                        Html("<!doctype html><html><body><script>while(true){}</script></body></html>")
                    }
                }),
            )
            .route(
                "/page1",
                get(|| async {
                    Html("<!doctype html><html><body><div id='ok'>ready</div></body></html>")
                }),
            )
            .route(
                "/spin-cross-doc",
                get(move || {
                    let s2 = Arc::clone(&s2);
                    async move {
                        s2.notify_waiters();
                        Html("<!doctype html><html><body><script>while(true){}</script></body></html>")
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, fixture).await;
        });

        // 1. Busy loop inside initial `start_url` on a 1:1 dedicated worker (`persistent = true`).
        let notified1 = spin1_served.notified();
        tokio::pin!(notified1);
        notified1.as_mut().enable();
        let spin1_url = format!("http://{addr}/spin-initial");
        let sid1 = {
            let mut mgr = crate::session::SESSIONS.lock().await;
            mgr.create(
                Some(spin1_url.as_str()),
                false,
                Vec::new(),
                None,
                Some(120),
                None,
                false,
                true,
                None,
            )
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), notified1).await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let t0 = Instant::now();
        let closed1 = crate::session::close_session_and_wait(&sid1).await;
        let elapsed1 = t0.elapsed();
        assert!(
            closed1,
            "DELETE /session must terminate busy loop during initial start_url"
        );
        assert!(
            elapsed1 < Duration::from_secs(2),
            "DELETE /session during initial start_url busy loop took too long: {elapsed1:?}"
        );

        // 2. Cross-document navigation on a 1:1 dedicated worker (`persistent = true`)
        //    where `Page::init_js` creates a brand-new V8 Isolate and immediately
        //    runs an inline busy-loop `<script>`.
        let page1_url = format!("http://{addr}/page1");
        let sid2 = {
            let mut mgr = crate::session::SESSIONS.lock().await;
            mgr.create(
                Some(page1_url.as_str()),
                false,
                Vec::new(),
                None,
                Some(120),
                None,
                false,
                true,
                None,
            )
        };
        let ok_val = crate::session::send_command(&sid2, |reply| SessionCommand::Eval {
            script: "document.getElementById('ok').textContent".to_string(),
            timeout_ms: Some(5_000),
            reply,
        })
        .await
        .expect("page1 ready on initial isolate");
        assert_eq!(ok_val, json!("ready"));

        let notified2 = spin2_served.notified();
        tokio::pin!(notified2);
        notified2.as_mut().enable();
        let sid2_nav = sid2.clone();
        let nav_url = format!("http://{addr}/spin-cross-doc");
        let nav_task = tokio::spawn(async move {
            let _ = crate::session::send_command(&sid2_nav, |reply| SessionCommand::Navigate {
                url: nav_url,
                wait_until: None,
                reply,
            })
            .await;
        });
        let _ = tokio::time::timeout(Duration::from_secs(5), notified2).await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let t1 = Instant::now();
        let closed2 = crate::session::close_session_and_wait(&sid2).await;
        let elapsed2 = t1.elapsed();
        let _ = tokio::time::timeout(Duration::from_secs(2), nav_task).await;
        assert!(
            closed2,
            "DELETE /session must terminate busy loop during cross-doc navigation on 1:1 worker"
        );
        assert!(
            elapsed2 < Duration::from_secs(2),
            "DELETE /session during cross-doc busy loop took too long: {elapsed2:?}"
        );

        server.abort();
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn p1_15_live_ws_registry_caps_per_session_and_global_with_raii_cleanup() {
        static TEST_REG: LazyLock<Mutex<LiveWsRegistry>> =
            LazyLock::new(|| Mutex::new(LiveWsRegistry::default()));

        let (g1, _rx1) = try_reserve_live_viewer_in(&TEST_REG, "sess-a", 2, 3).unwrap();
        let (g2, _rx2) = try_reserve_live_viewer_in(&TEST_REG, "sess-a", 2, 3).unwrap();
        assert!(
            try_reserve_live_viewer_in(&TEST_REG, "sess-a", 2, 3).is_err(),
            "3rd viewer on same session must hit per-session cap (2)"
        );

        let (g3, _rx3) = try_reserve_live_viewer_in(&TEST_REG, "sess-b", 2, 3).unwrap();
        assert!(
            try_reserve_live_viewer_in(&TEST_REG, "sess-c", 2, 3).is_err(),
            "4th global viewer must hit global cap (3)"
        );

        drop(g2);
        let (g4, _rx4) = try_reserve_live_viewer_in(&TEST_REG, "sess-c", 2, 3)
            .expect("dropping a viewer guard must release global & per-session capacity");
        assert_eq!(TEST_REG.lock().unwrap().total_viewers, 3);

        drop(g1);
        drop(g3);
        drop(g4);
        let reg = TEST_REG.lock().unwrap();
        assert_eq!(reg.total_viewers, 0);
        assert!(
            reg.sessions.is_empty(),
            "empty session hubs must be removed when last viewer drops"
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn p1_15_live_ws_multi_viewer_broadcast_and_per_session_http_cap() {
        use futures_util::StreamExt as _;
        use tokio_tungstenite::tungstenite::Message as WsMsg;

        let decode_rgba = |png_bytes: &[u8]| -> (u32, u32, Vec<u8>) {
            let img = diting::diting_layout::image::decode_bytes(png_bytes).expect("valid png");
            (img.width, img.height, img.rgba.to_vec())
        };

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, crate::build_core_router()).await;
        });

        let sid = {
            let mut mgr = crate::session::SESSIONS.lock().await;
            mgr.create(
                None,
                false,
                Vec::new(),
                None,
                Some(120),
                Some((Some(240), Some(180), false)),
                false,
                false,
                None,
            )
        };
        let html = r##"<!doctype html>
<html>
<head><style>
  html, body { margin: 0; padding: 0; width: 240px; height: 180px; background: #ffffff; overflow: hidden; }
  #box { position: absolute; left: 40px; top: 40px; width: 80px; height: 80px; background: #e02020; }
</style></head>
<body><div id="box"></div></body>
</html>"##;
        crate::session::send_command(&sid, |reply| SessionCommand::SetContent {
            html: html.to_string(),
            reply,
        })
        .await
        .expect("set_content");

        let ws_url = format!("ws://{addr}/session/{sid}/live/ws");
        let (mut ws1, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .expect("viewer 1 connect");
        let (mut ws2, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .expect("viewer 2 connect");

        async fn wait_frame_color(
            ws: &mut tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
            decode_rgba: impl Fn(&[u8]) -> (u32, u32, Vec<u8>),
            pred: fn(&[u8; 4]) -> bool,
            label: &str,
        ) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while tokio::time::Instant::now() < deadline {
                match tokio::time::timeout(Duration::from_millis(600), ws.next()).await {
                    Ok(Some(Ok(WsMsg::Binary(bin)))) if bin.len() > 24 => {
                        let (_, _, rgba) = decode_rgba(&bin[24..]);
                        if rgba.as_chunks::<4>().0.iter().any(pred) {
                            return;
                        }
                    }
                    Ok(Some(Ok(WsMsg::Text(_)))) => continue,
                    other => panic!("unexpected ws state waiting for {label}: {other:?}"),
                }
            }
            panic!("timed out waiting for {label}");
        }

        // Both viewers must receive the initial red frame.
        let is_red: fn(&[u8; 4]) -> bool = |p| p[0] > 180 && p[1] < 60 && p[2] < 60;
        let is_green: fn(&[u8; 4]) -> bool = |p| p[1] > 180 && p[0] < 60 && p[2] < 90;
        let is_blue: fn(&[u8; 4]) -> bool = |p| p[2] > 180 && p[0] < 60 && p[1] < 90;
        wait_frame_color(&mut ws1, decode_rgba, is_red, "viewer 1 initial red").await;
        wait_frame_color(&mut ws2, decode_rgba, is_red, "viewer 2 initial red").await;

        // Mutate `#box` to green: BOTH viewers must receive the dirty-rect green update
        // (no destructive BandDiffState stealing).
        crate::session::send_command(&sid, |reply| SessionCommand::Eval {
            script: "document.getElementById('box').style.background = '#20d040'; true".to_string(),
            timeout_ms: Some(5_000),
            reply,
        })
        .await
        .expect("mutate to green");
        wait_frame_color(&mut ws1, decode_rgba, is_green, "viewer 1 green update").await;
        wait_frame_color(&mut ws2, decode_rgba, is_green, "viewer 2 green update").await;

        // Fill remaining per-session viewer slots up to MAX_LIVE_WS_PER_SESSION (8),
        // then verify the next handshake gets HTTP 503 Service Unavailable.
        let mut extras = Vec::new();
        for _ in 2..MAX_LIVE_WS_PER_SESSION {
            let (ws_extra, _) = tokio_tungstenite::connect_async(&ws_url)
                .await
                .expect("extra viewer within per-session cap");
            extras.push(ws_extra);
        }
        match tokio_tungstenite::connect_async(&ws_url).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                assert_eq!(
                    resp.status(),
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    "exceeding MAX_LIVE_WS_PER_SESSION must return HTTP 503"
                );
            }
            other => panic!("expected HTTP 503 when per-session cap reached, got {other:?}"),
        }

        // Disconnect viewer 2 + extras, then verify viewer 1 continues receiving blue updates
        // and a fresh viewer can reconnect once slots are released.
        let _ = ws2.close(None).await;
        for mut w in extras {
            let _ = w.close(None).await;
        }
        drop(ws2);
        tokio::time::sleep(Duration::from_millis(80)).await;
        let (mut ws_rejoin, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .expect("rejoin after closing viewers must succeed");

        crate::session::send_command(&sid, |reply| SessionCommand::Eval {
            script: "document.getElementById('box').style.background = '#2040e0'; true".to_string(),
            timeout_ms: Some(5_000),
            reply,
        })
        .await
        .expect("mutate to blue");
        wait_frame_color(&mut ws1, decode_rgba, is_blue, "viewer 1 blue update").await;
        wait_frame_color(
            &mut ws_rejoin,
            decode_rgba,
            is_blue,
            "rejoined viewer blue frame",
        )
        .await;

        let _ = ws1.close(None).await;
        let _ = ws_rejoin.close(None).await;
        crate::session::close_session_and_wait(&sid).await;
        server_task.abort();
    }

    #[test]
    fn live_touch_stroke_physics_monotonic_id_and_lift_force() {
        let mut st = LiveTouchState::default();
        let extract = |op: NativeInputOp| match op {
            NativeInputOp::Touch { kind, points } => (kind, points[0]),
            other => panic!("expected Touch op, got {other:?}"),
        };

        // Gesture 1: down -> move -> up
        let (k1_d, p1_d) = extract(build_touch_op("down", 120.25, 240.75, None, &mut st).unwrap());
        let (k1_m, p1_m) = extract(build_touch_op("move", 150.5, 242.1, None, &mut st).unwrap());
        let (k1_u, p1_u) = extract(build_touch_op("up", 180.0, 243.0, None, &mut st).unwrap());
        assert_eq!(k1_d, NativeTouchKind::Start);
        assert_eq!(k1_m, NativeTouchKind::Move);
        assert_eq!(k1_u, NativeTouchKind::End);
        assert_eq!((p1_d.id, p1_m.id, p1_u.id), (0, 0, 0));
        for p in [p1_d, p1_m, p1_u] {
            assert!(
                (11.0..=18.0).contains(&p.radius_x),
                "radius_x={}",
                p.radius_x
            );
            assert!(
                (11.0..=18.0).contains(&p.radius_y),
                "radius_y={}",
                p.radius_y
            );
        }
        assert!(
            (p1_m.radius_x - p1_d.radius_x).abs() > 0.01,
            "radius_x must evolve on move"
        );
        assert!(
            (0.35..=0.65).contains(&p1_d.force),
            "start force={}",
            p1_d.force
        );
        assert!(
            (0.60..=0.95).contains(&p1_m.force),
            "move force={}",
            p1_m.force
        );
        assert_eq!(p1_u.force, 0.0, "up force must be 0.0");

        // Gesture 2 at identical start coords: monotonic id=1, cancel force=0.0, non-deterministic
        let (k2_d, p2_d) = extract(build_touch_op("down", 120.25, 240.75, None, &mut st).unwrap());
        let (k2_c, p2_c) =
            extract(build_touch_op("cancel", 120.25, 240.75, None, &mut st).unwrap());
        assert_eq!(k2_d, NativeTouchKind::Start);
        assert_eq!(k2_c, NativeTouchKind::Cancel);
        assert_eq!((p2_d.id, p2_c.id), (1, 1));
        assert_eq!(p2_c.force, 0.0, "cancel force must be 0.0");
        assert!(
            (p2_d.radius_x - p1_d.radius_x).abs() > 1e-6
                || (p2_d.radius_y - p1_d.radius_y).abs() > 1e-6
                || (p2_d.force - p1_d.force).abs() > 1e-6,
            "independent gestures must not share identical deterministic metrics"
        );
    }
}
