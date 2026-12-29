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
#[cfg(any(feature = "screenshot", test))]
use std::time::{Duration, Instant};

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
        ws.max_message_size(MAX_WS_MESSAGE_BYTES)
            .on_upgrade(move |socket| run_live_ws(socket, id))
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
#[derive(Clone, Copy, PartialEq, Eq)]
enum PollOutcome {
    FrameSent,
    Unchanged,
    Close,
}

#[cfg(feature = "screenshot")]
async fn run_live_ws(mut socket: WebSocket, session_id: String) {
    let mut seq: u32 = 0;
    let mut held_buttons: u64 = 0;
    let mut last_meta: Option<LiveMetaSnapshot> = None;

    // Send initial full frame + meta immediately on connect.
    if poll_and_emit_frame(&mut socket, &session_id, true, &mut seq, &mut last_meta).await
        == PollOutcome::Close
    {
        return;
    }

    let now = Instant::now();
    let mut last_frame_poll_at = now;
    let mut last_activity_at = now;
    let mut fast_burst_pending = false;
    let mut reset_next = false;

    loop {
        let interval = if reset_next {
            Duration::ZERO
        } else if fast_burst_pending {
            BURST_POLL_INTERVAL
        } else if last_activity_at.elapsed() < IDLE_BACKOFF_AFTER {
            ACTIVE_POLL_INTERVAL
        } else {
            IDLE_POLL_INTERVAL
        };
        let next_poll_at = last_frame_poll_at + interval;

        tokio::select! {
            maybe_msg = socket.recv() => {
                match maybe_msg {
                    Some(Ok(Message::Text(text))) => {
                        match handle_client_text(
                            &mut socket,
                            &session_id,
                            &text,
                            &mut held_buttons,
                        ).await {
                            InputAction::Close => break,
                            InputAction::Ignored => {}
                            InputAction::RefreshNow => {
                                last_activity_at = Instant::now();
                                let out = poll_and_emit_frame(
                                    &mut socket,
                                    &session_id,
                                    true,
                                    &mut seq,
                                    &mut last_meta,
                                ).await;
                                last_frame_poll_at = Instant::now();
                                reset_next = false;
                                fast_burst_pending = false;
                                if out == PollOutcome::Close {
                                    break;
                                }
                            }
                            InputAction::Dispatched => {
                                last_activity_at = Instant::now();
                                fast_burst_pending = true;
                                // Continuous-drag anti-starvation: while pointer
                                // moves arrive at 60 Hz, flush a dirty-rect frame
                                // every ~33 ms (~30 FPS) so visual drag feedback
                                // streams live without waiting for mouseup.
                                if last_frame_poll_at.elapsed() >= DRAG_FRAME_MIN_INTERVAL {
                                    let out = poll_and_emit_frame(
                                        &mut socket,
                                        &session_id,
                                        false,
                                        &mut seq,
                                        &mut last_meta,
                                    ).await;
                                    last_frame_poll_at = Instant::now();
                                    if out == PollOutcome::Close {
                                        break;
                                    }
                                    // Keep fast_burst_pending armed so any rAF
                                    // follow-up right after the drag settles is
                                    // captured within 16 ms.
                                }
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

            _ = tokio::time::sleep_until(next_poll_at.into()) => {
                let reset = reset_next;
                reset_next = false;
                fast_burst_pending = false;
                let out = poll_and_emit_frame(
                    &mut socket,
                    &session_id,
                    reset,
                    &mut seq,
                    &mut last_meta,
                ).await;
                last_frame_poll_at = Instant::now();
                match out {
                    PollOutcome::FrameSent => {
                        last_activity_at = Instant::now();
                    }
                    PollOutcome::Unchanged => {}
                    PollOutcome::Close => break,
                }
            }
        }
    }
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
        LiveClientOp::Touch { phase, x, y } => {
            let Some(ev) = build_touch_op(&phase, x, y) else {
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
async fn poll_and_emit_frame(
    socket: &mut WebSocket,
    session_id: &str,
    reset: bool,
    seq: &mut u32,
    last_meta: &mut Option<LiveMetaSnapshot>,
) -> PollOutcome {
    let payload = match session::send_command_readonly(session_id, |reply| {
        SessionCommand::LiveFrameDiff { reset, reply }
    })
    .await
    {
        Ok(frame) => frame,
        Err(err) => {
            let fatal =
                is_fatal_session_error(&err) || matches!(err, session::SessionError::Dormant(_));
            let code = session_error_code(&err);
            let _ = send_ws_error(socket, session_id, code, &err.to_string()).await;
            return if fatal {
                PollOutcome::Close
            } else {
                PollOutcome::Unchanged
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
    if last_meta.as_ref() != Some(&meta) {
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
            return PollOutcome::Close;
        }
        *last_meta = Some(meta);
    }

    if payload.unchanged || payload.png.is_empty() {
        return PollOutcome::Unchanged;
    }

    *seq = seq.wrapping_add(1);
    let bin = encode_binary_frame(
        *seq,
        payload.dirty_x,
        payload.dirty_y,
        payload.dirty_w,
        payload.dirty_h,
        payload.render_ms,
        &payload.png,
    );
    if socket.send(Message::Binary(bin.into())).await.is_err() {
        return PollOutcome::Close;
    }
    PollOutcome::FrameSent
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
fn build_touch_op(phase: &str, x: f64, y: f64) -> Option<NativeInputOp> {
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
    // Synthesize natural Android capacitive touch contact metrics (mild smooth
    // variation along finger movement rather than constant 12.0/1.0 values).
    let phase_wave = (x * 0.043 + y * 0.029).sin();
    let cross_wave = (x * 0.021 - y * 0.037).cos();
    let radius_x = (11.8 + 1.1 * phase_wave).clamp(9.5, 14.5);
    let radius_y = (12.4 + 1.2 * cross_wave).clamp(10.0, 15.0);
    let rotation_angle = ((phase_wave * 4.5).abs() * 10.0).round() / 10.0;
    let force = match kind {
        NativeTouchKind::End | NativeTouchKind::Cancel => 0.0,
        NativeTouchKind::Start => ((0.72 + 0.08 * phase_wave) * 100.0).round() / 100.0,
        NativeTouchKind::Move => ((0.81 + 0.09 * cross_wave) * 100.0).round() / 100.0,
    };
    Some(NativeInputOp::Touch {
        kind,
        points: vec![NativeTouchPoint {
            id: 0,
            x,
            y,
            radius_x,
            radius_y,
            rotation_angle,
            force,
        }],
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

        let mount_script = r##"(() => {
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
}
