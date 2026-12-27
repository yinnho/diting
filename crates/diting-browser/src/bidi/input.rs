//! W3C WebDriver BiDi `input` domain:
//! `input.performActions`, `input.releaseActions`, `input.setFiles`.
//!
//! Lock discipline: `BidiHub` is NEVER held across `.await`.

use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use base64::Engine as _;
use diting::diting_js::{
    NativeInputOp, NativeKeyEvent, NativeKeyKind, NativeMouseEvent, NativeMouseKind,
};
use serde_json::{Value, json};

use crate::session::{SessionCommand, send_command};

use super::envelope::BidiError;
use super::hub::{BidiContextRef, BidiHub, emit_console_calls, resolve_context};
use super::remote_value::BIDI_SERIALIZE_HELPER_JS;

const MAX_SAFE_JS_UINT: u64 = 9_007_199_254_740_991;
const MAX_TICK_SLEEP_MS: u64 = 30_000;
const MAX_ACTION_SOURCES: usize = 256;
const MAX_ACTION_TICKS: usize = 10_000;
const INPUT_TIMEOUT_MS: u64 = 15_000;
const MAX_FILE_INPUT_COUNT: usize = 256;
const MAX_FILE_INPUT_BYTES: u64 = 128 * 1024 * 1024;

/// Dispatch any `input.*` command for active session `sid`.
pub(crate) async fn dispatch(
    hub: &BidiHub,
    sid: &str,
    method: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    match method {
        "input.performActions" => handle_perform_actions(hub, sid, params).await,
        "input.releaseActions" => handle_release_actions(hub, sid, params).await,
        "input.setFiles" => handle_set_files(hub, sid, params).await,
        _ => Err(BidiError::unknown_command(format!(
            "unknown input command: {method}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Action AST & validation
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum Origin {
    Viewport,
    Pointer,
    Element(String),
}

enum SourceKind {
    None,
    Key,
    Pointer,
    Wheel,
}

#[derive(Debug)]
enum ActionStep {
    Pause(u64),
    KeyDown(String),
    KeyUp(String),
    PointerDown(u32),
    PointerUp(u32),
    PointerMove {
        x: f64,
        y: f64,
        duration: u64,
        origin: Origin,
    },
    WheelScroll {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        duration: u64,
        origin: Origin,
    },
}

fn opt_duration(o: &serde_json::Map<String, Value>) -> Result<u64, BidiError> {
    match o.get("duration") {
        None | Some(Value::Null) => Ok(0),
        Some(v) => v
            .as_u64()
            .filter(|&n| n <= MAX_SAFE_JS_UINT)
            .ok_or_else(|| BidiError::invalid_argument("duration must be non-negative integer")),
    }
}

fn req_f64(o: &serde_json::Map<String, Value>, k: &str) -> Result<f64, BidiError> {
    o.get(k)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .ok_or_else(|| BidiError::invalid_argument(format!("'{k}' must be a finite number")))
}

fn parse_origin(val: Option<&Value>, allow_pointer: bool) -> Result<Origin, BidiError> {
    match val {
        None | Some(Value::Null) => Ok(Origin::Viewport),
        Some(Value::String(s)) if s == "viewport" => Ok(Origin::Viewport),
        Some(Value::String(s)) if s == "pointer" && allow_pointer => Ok(Origin::Pointer),
        Some(Value::Object(o)) if o.get("type").and_then(Value::as_str) == Some("element") => {
            let sid = o
                .get("element")
                .and_then(|e| e.get("sharedId"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| BidiError::invalid_argument("element origin missing sharedId"))?;
            Ok(Origin::Element(sid.to_string()))
        }
        Some(_) => Err(BidiError::invalid_argument("invalid action origin")),
    }
}

fn parse_step(kind: &SourceKind, kind_s: &str, raw: &Value) -> Result<ActionStep, BidiError> {
    let o = raw
        .as_object()
        .ok_or_else(|| BidiError::invalid_argument("action must be an object"))?;
    let atype = o
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| BidiError::invalid_argument("action missing string 'type'"))?;
    match (kind, atype) {
        (_, "pause") => Ok(ActionStep::Pause(opt_duration(o)?)),
        (SourceKind::Key, "keyDown" | "keyUp") => {
            let v = o
                .get("value")
                .and_then(Value::as_str)
                .filter(|s| s.chars().count() == 1)
                .ok_or_else(|| {
                    BidiError::invalid_argument("key action 'value' must be 1 Unicode character")
                })?;
            Ok(if atype == "keyDown" {
                ActionStep::KeyDown(v.to_string())
            } else {
                ActionStep::KeyUp(v.to_string())
            })
        }
        (SourceKind::Pointer, "pointerDown" | "pointerUp") => {
            let b = o
                .get("button")
                .and_then(Value::as_u64)
                .filter(|&n| n <= u32::MAX as u64)
                .ok_or_else(|| BidiError::invalid_argument("button must be non-negative int"))?
                as u32;
            Ok(if atype == "pointerDown" {
                ActionStep::PointerDown(b)
            } else {
                ActionStep::PointerUp(b)
            })
        }
        (SourceKind::Pointer, "pointerMove") => Ok(ActionStep::PointerMove {
            x: req_f64(o, "x")?,
            y: req_f64(o, "y")?,
            duration: opt_duration(o)?,
            origin: parse_origin(o.get("origin"), true)?,
        }),
        (SourceKind::Wheel, "scroll") => Ok(ActionStep::WheelScroll {
            x: req_f64(o, "x")?,
            y: req_f64(o, "y")?,
            dx: req_f64(o, "deltaX")?,
            dy: req_f64(o, "deltaY")?,
            duration: opt_duration(o)?,
            origin: parse_origin(o.get("origin"), false)?,
        }),
        _ => Err(BidiError::invalid_argument(format!(
            "invalid action '{atype}' for source '{kind_s}'"
        ))),
    }
}

fn parse_action_sources(val: &Value) -> Result<Vec<Vec<ActionStep>>, BidiError> {
    let arr = val
        .as_array()
        .ok_or_else(|| BidiError::invalid_argument("'actions' must be an array"))?;
    if arr.len() > MAX_ACTION_SOURCES {
        return Err(BidiError::invalid_argument("too many action sources"));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let o = item
            .as_object()
            .ok_or_else(|| BidiError::invalid_argument("action source must be an object"))?;
        if o.get("id").and_then(Value::as_str).is_none() {
            return Err(BidiError::invalid_argument("action source missing 'id'"));
        }
        let kind_s = o
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| BidiError::invalid_argument("action source missing 'type'"))?;
        let kind = match kind_s {
            "none" => SourceKind::None,
            "key" => SourceKind::Key,
            "pointer" => {
                if let Some(p) = o.get("parameters") {
                    let po = p
                        .as_object()
                        .ok_or_else(|| BidiError::invalid_argument("parameters must be object"))?;
                    if let Some(pt) = po.get("pointerType")
                        && !matches!(pt.as_str(), Some("mouse" | "pen" | "touch"))
                    {
                        return Err(BidiError::invalid_argument("invalid pointerType"));
                    }
                }
                SourceKind::Pointer
            }
            "wheel" => SourceKind::Wheel,
            other => {
                return Err(BidiError::invalid_argument(format!(
                    "unknown action source type: {other}"
                )));
            }
        };
        let list = o
            .get("actions")
            .and_then(Value::as_array)
            .ok_or_else(|| BidiError::invalid_argument("source missing 'actions' array"))?;
        if list.len() > MAX_ACTION_TICKS {
            return Err(BidiError::invalid_argument("too many action ticks"));
        }
        let steps = list
            .iter()
            .map(|a| parse_step(&kind, kind_s, a))
            .collect::<Result<Vec<_>, _>>()?;
        out.push(steps);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// W3C WebDriver PUA key table (\u{E000}..\u{E05D}) & bitmasks
// ---------------------------------------------------------------------------

const WD_PUA_KEYS: &[(char, &str, &str, i64, bool)] = &[
    ('\u{E000}', "Unidentified", "", 0, false),
    ('\u{E001}', "Cancel", "Cancel", 3, false),
    ('\u{E002}', "Help", "Help", 6, false),
    ('\u{E003}', "Backspace", "Backspace", 8, false),
    ('\u{E004}', "Tab", "Tab", 9, false),
    ('\u{E005}', "Clear", "Numpad5", 12, false),
    ('\u{E006}', "Enter", "Enter", 13, false),
    ('\u{E007}', "Enter", "NumpadEnter", 13, false),
    ('\u{E008}', "Shift", "ShiftLeft", 16, false),
    ('\u{E009}', "Control", "ControlLeft", 17, false),
    ('\u{E00A}', "Alt", "AltLeft", 18, false),
    ('\u{E00B}', "Pause", "Pause", 19, false),
    ('\u{E00C}', "Escape", "Escape", 27, false),
    ('\u{E00D}', " ", "Space", 32, true),
    ('\u{E00E}', "PageUp", "PageUp", 33, false),
    ('\u{E00F}', "PageDown", "PageDown", 34, false),
    ('\u{E010}', "End", "End", 35, false),
    ('\u{E011}', "Home", "Home", 36, false),
    ('\u{E012}', "ArrowLeft", "ArrowLeft", 37, false),
    ('\u{E013}', "ArrowUp", "ArrowUp", 38, false),
    ('\u{E014}', "ArrowRight", "ArrowRight", 39, false),
    ('\u{E015}', "ArrowDown", "ArrowDown", 40, false),
    ('\u{E016}', "Insert", "Insert", 45, false),
    ('\u{E017}', "Delete", "Delete", 46, false),
    ('\u{E018}', ";", "Semicolon", 186, true),
    ('\u{E019}', "=", "Equal", 187, true),
    ('\u{E01A}', "0", "Numpad0", 96, true),
    ('\u{E01B}', "1", "Numpad1", 97, true),
    ('\u{E01C}', "2", "Numpad2", 98, true),
    ('\u{E01D}', "3", "Numpad3", 99, true),
    ('\u{E01E}', "4", "Numpad4", 100, true),
    ('\u{E01F}', "5", "Numpad5", 101, true),
    ('\u{E020}', "6", "Numpad6", 102, true),
    ('\u{E021}', "7", "Numpad7", 103, true),
    ('\u{E022}', "8", "Numpad8", 104, true),
    ('\u{E023}', "9", "Numpad9", 105, true),
    ('\u{E024}', "*", "NumpadMultiply", 106, true),
    ('\u{E025}', "+", "NumpadAdd", 107, true),
    ('\u{E026}', ",", "NumpadComma", 108, true),
    ('\u{E027}', "-", "NumpadSubtract", 109, true),
    ('\u{E028}', ".", "NumpadDecimal", 110, true),
    ('\u{E029}', "/", "NumpadDivide", 111, true),
    ('\u{E031}', "F1", "F1", 112, false),
    ('\u{E032}', "F2", "F2", 113, false),
    ('\u{E033}', "F3", "F3", 114, false),
    ('\u{E034}', "F4", "F4", 115, false),
    ('\u{E035}', "F5", "F5", 116, false),
    ('\u{E036}', "F6", "F6", 117, false),
    ('\u{E037}', "F7", "F7", 118, false),
    ('\u{E038}', "F8", "F8", 119, false),
    ('\u{E039}', "F9", "F9", 120, false),
    ('\u{E03A}', "F10", "F10", 121, false),
    ('\u{E03B}', "F11", "F11", 122, false),
    ('\u{E03C}', "F12", "F12", 123, false),
    ('\u{E03D}', "Meta", "MetaLeft", 91, false),
    ('\u{E040}', "ZenkakuHankaku", "Backquote", 229, false),
    ('\u{E050}', "Shift", "ShiftRight", 16, false),
    ('\u{E051}', "Control", "ControlRight", 17, false),
    ('\u{E052}', "Alt", "AltRight", 18, false),
    ('\u{E053}', "Meta", "MetaRight", 93, false),
    ('\u{E054}', "PageUp", "Numpad9", 33, false),
    ('\u{E055}', "PageDown", "Numpad3", 34, false),
    ('\u{E056}', "End", "Numpad1", 35, false),
    ('\u{E057}', "Home", "Numpad7", 36, false),
    ('\u{E058}', "ArrowLeft", "Numpad4", 37, false),
    ('\u{E059}', "ArrowUp", "Numpad8", 38, false),
    ('\u{E05A}', "ArrowRight", "Numpad6", 39, false),
    ('\u{E05B}', "ArrowDown", "Numpad2", 40, false),
    ('\u{E05C}', "Insert", "Numpad0", 45, false),
    ('\u{E05D}', "Delete", "NumpadDecimal", 46, false),
];

fn map_webdriver_key(raw: &str) -> (String, String, i64, bool) {
    let ch = raw.chars().next().unwrap_or('\0');
    if let Some(&(_, k, c, vk, p)) = WD_PUA_KEYS.iter().find(|&&(u, ..)| u == ch) {
        return (k.into(), c.into(), vk, p);
    }
    match ch {
        '\r' | '\n' => ("Enter".into(), "Enter".into(), 13, false),
        '\t' => ("Tab".into(), "Tab".into(), 9, false),
        ' ' => (" ".into(), "Space".into(), 32, true),
        'a'..='z' => {
            let up = ch.to_ascii_uppercase();
            (ch.to_string(), format!("Key{up}"), up as i64, true)
        }
        'A'..='Z' => (ch.to_string(), format!("Key{ch}"), ch as i64, true),
        '0'..='9' => (ch.to_string(), format!("Digit{ch}"), ch as i64, true),
        _ => {
            let (code, vk) = match ch {
                '-' | '_' => ("Minus", 189),
                '=' | '+' => ("Equal", 187),
                '[' | '{' => ("BracketLeft", 219),
                ']' | '}' => ("BracketRight", 221),
                '\\' | '|' => ("Backslash", 220),
                ';' | ':' => ("Semicolon", 186),
                '\'' | '"' => ("Quote", 222),
                '`' | '~' => ("Backquote", 192),
                ',' | '<' => ("Comma", 188),
                '.' | '>' => ("Period", 190),
                '/' | '?' => ("Slash", 191),
                _ => ("", ch as i64),
            };
            (ch.to_string(), code.into(), vk, !ch.is_control())
        }
    }
}

fn modifiers_mask(pressed_keys: &[String]) -> i64 {
    pressed_keys.iter().fold(0i64, |acc, k| {
        acc | match k.chars().next() {
            Some('\u{E00A}' | '\u{E052}') => 1,
            Some('\u{E009}' | '\u{E051}') => 2,
            Some('\u{E03D}' | '\u{E053}') => 4,
            Some('\u{E008}' | '\u{E050}') => 8,
            _ => 0,
        }
    })
}

fn buttons_mask(pressed_buttons: &[u32]) -> u64 {
    pressed_buttons.iter().fold(0u64, |acc, &b| {
        acc | match b {
            0 => 1,
            1 => 4,
            2 => 2,
            3 => 8,
            4 => 16,
            _ => 0,
        }
    })
}

fn js_str(s: &str) -> String {
    serde_json::to_string(s)
        .unwrap_or_else(|_| "\"\"".into())
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

// ---------------------------------------------------------------------------
// Dispatch helpers
// ---------------------------------------------------------------------------

async fn dispatch_op(
    hub: &BidiHub,
    sid: &str,
    ctx: &BidiContextRef,
    op: NativeInputOp,
) -> Result<(), BidiError> {
    let (_, calls, _) = send_command(&ctx.engine_session, |reply| SessionCommand::DispatchInput {
        op: Box::new(op),
        timeout_ms: Some(INPUT_TIMEOUT_MS),
        reply,
    })
    .await
    .map_err(BidiError::from_session_err)?;
    emit_console_calls(hub, sid, &ctx.context_id, calls).await;
    Ok(())
}

async fn dispatch_key(
    hub: &BidiHub,
    sid: &str,
    ctx: &BidiContextRef,
    kind: NativeKeyKind,
    raw: &str,
    modifiers: i64,
) -> Result<(), BidiError> {
    let (key, code, vk, printable) = map_webdriver_key(raw);
    let text = if kind == NativeKeyKind::KeyDown && printable && (modifiers & 0b0111) == 0 {
        key.clone()
    } else {
        String::new()
    };
    dispatch_op(
        hub,
        sid,
        ctx,
        NativeInputOp::Key(NativeKeyEvent {
            kind,
            key,
            code,
            text,
            modifiers,
            vk,
            commands: Vec::new(),
        }),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_mouse(
    hub: &BidiHub,
    sid: &str,
    ctx: &BidiContextRef,
    kind: NativeMouseKind,
    x: f64,
    y: f64,
    button: u32,
    buttons: u64,
    click_count: u64,
    modifiers: u64,
) -> Result<(), BidiError> {
    dispatch_op(
        hub,
        sid,
        ctx,
        NativeInputOp::Mouse(NativeMouseEvent {
            kind,
            x,
            y,
            button_code: button.min(4) as u8,
            buttons,
            click_count,
            modifiers,
        }),
    )
    .await
}

async fn resolve_origin_xy(
    hub: &BidiHub,
    sid: &str,
    ctx: &BidiContextRef,
    origin: &Origin,
    cur_xy: (f64, f64),
    x: f64,
    y: f64,
) -> Result<(f64, f64), BidiError> {
    match origin {
        Origin::Viewport => Ok((x, y)),
        Origin::Pointer => Ok((cur_xy.0 + x, cur_xy.1 + y)),
        Origin::Element(shared_id) => {
            let sid_lit = js_str(shared_id);
            let script = format!(
                "(function(){{{BIDI_SERIALIZE_HELPER_JS}var el=__bidiLookupShared({sid_lit});\
                 if(!el||el.nodeType!==1||typeof el.getBoundingClientRect!=='function')return{{__err:1}};\
                 var r=el.getBoundingClientRect();return{{cx:r.left+r.width/2,cy:r.top+r.height/2}};}})()"
            );
            let (out, _, calls, _) = send_command(&ctx.engine_session, |reply| {
                SessionCommand::EvalRemotePrivileged {
                    script,
                    await_promise: false,
                    return_by_value: true,
                    timeout_ms: Some(5000),
                    reply,
                }
            })
            .await
            .map_err(BidiError::from_session_err)?;
            emit_console_calls(hub, sid, &ctx.context_id, calls).await;
            let val = out.info.value.unwrap_or(Value::Null);
            if val.get("__err").is_some() {
                return Err(BidiError::no_such_node(format!(
                    "unknown or detached element: {shared_id}"
                )));
            }
            let cx = val.get("cx").and_then(Value::as_f64).unwrap_or(0.0);
            let cy = val.get("cy").and_then(Value::as_f64).unwrap_or(0.0);
            Ok((cx + x, cy + y))
        }
    }
}

// ---------------------------------------------------------------------------
// input.performActions & input.releaseActions
// ---------------------------------------------------------------------------

pub(crate) async fn handle_perform_actions(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let context_id = params
        .get("context")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BidiError::invalid_argument("missing required string 'context'"))?;
    let actions_val = params
        .get("actions")
        .ok_or_else(|| BidiError::invalid_argument("missing required 'actions' array"))?;
    let sources = parse_action_sources(actions_val)?;

    let ctx = resolve_context(hub, sid, context_id).await?;
    let (mut pressed_keys, mut pressed_buttons) = {
        let guard = hub.lock().await;
        let session = guard
            .sessions
            .get(sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        let slot = session.contexts.get(context_id).ok_or_else(|| {
            BidiError::no_such_frame(format!("unknown browsing context: {context_id}"))
        })?;
        (slot.pressed_keys.clone(), slot.pressed_buttons.clone())
    };

    let mut ptr_pos = vec![(0.0f64, 0.0f64); sources.len()];
    let max_ticks = sources.iter().map(Vec::len).max().unwrap_or(0);
    let mut exec_res: Result<(), BidiError> = Ok(());

    'ticks: for tick in 0..max_ticks {
        let mut sleep_ms = 0u64;
        for steps in &sources {
            if let Some(step) = steps.get(tick) {
                let d = match step {
                    ActionStep::Pause(d)
                    | ActionStep::PointerMove { duration: d, .. }
                    | ActionStep::WheelScroll { duration: d, .. } => *d,
                    _ => 0,
                };
                sleep_ms = sleep_ms.max(d);
            }
        }
        sleep_ms = sleep_ms.min(MAX_TICK_SLEEP_MS);

        for (src_idx, steps) in sources.iter().enumerate() {
            let Some(step) = steps.get(tick) else {
                continue;
            };
            let res = match step {
                ActionStep::Pause(_) => Ok(()),
                ActionStep::KeyDown(v) => {
                    if !pressed_keys.iter().any(|k| k == v) {
                        pressed_keys.push(v.clone());
                    }
                    let mods = modifiers_mask(&pressed_keys);
                    dispatch_key(hub, sid, &ctx, NativeKeyKind::KeyDown, v, mods).await
                }
                ActionStep::KeyUp(v) => {
                    pressed_keys.retain(|k| k != v);
                    let mods = modifiers_mask(&pressed_keys);
                    dispatch_key(hub, sid, &ctx, NativeKeyKind::KeyUp, v, mods).await
                }
                ActionStep::PointerMove { x, y, origin, .. } => {
                    match resolve_origin_xy(hub, sid, &ctx, origin, ptr_pos[src_idx], *x, *y).await
                    {
                        Err(e) => Err(e),
                        Ok((tx, ty))
                            if !tx.is_finite() || !ty.is_finite() || tx < 0.0 || ty < 0.0 =>
                        {
                            Err(BidiError::move_target_out_of_bounds(format!(
                                "pointer target ({tx}, {ty}) out of bounds"
                            )))
                        }
                        Ok((tx, ty)) => {
                            ptr_pos[src_idx] = (tx, ty);
                            dispatch_mouse(
                                hub,
                                sid,
                                &ctx,
                                NativeMouseKind::Move,
                                tx,
                                ty,
                                0,
                                buttons_mask(&pressed_buttons),
                                0,
                                modifiers_mask(&pressed_keys) as u64,
                            )
                            .await
                        }
                    }
                }
                ActionStep::PointerDown(btn) => {
                    if !pressed_buttons.contains(btn) {
                        pressed_buttons.push(*btn);
                    }
                    let (px, py) = ptr_pos[src_idx];
                    dispatch_mouse(
                        hub,
                        sid,
                        &ctx,
                        NativeMouseKind::Down,
                        px,
                        py,
                        *btn,
                        buttons_mask(&pressed_buttons),
                        1,
                        modifiers_mask(&pressed_keys) as u64,
                    )
                    .await
                }
                ActionStep::PointerUp(btn) => {
                    pressed_buttons.retain(|b| b != btn);
                    let (px, py) = ptr_pos[src_idx];
                    dispatch_mouse(
                        hub,
                        sid,
                        &ctx,
                        NativeMouseKind::Up,
                        px,
                        py,
                        *btn,
                        buttons_mask(&pressed_buttons),
                        1,
                        modifiers_mask(&pressed_keys) as u64,
                    )
                    .await
                }
                ActionStep::WheelScroll {
                    x,
                    y,
                    dx,
                    dy,
                    origin,
                    ..
                } => match resolve_origin_xy(hub, sid, &ctx, origin, (0.0, 0.0), *x, *y).await {
                    Err(e) => Err(e),
                    Ok((tx, ty)) => {
                        dispatch_op(
                            hub,
                            sid,
                            &ctx,
                            NativeInputOp::Wheel {
                                x: tx,
                                y: ty,
                                dx: *dx,
                                dy: *dy,
                            },
                        )
                        .await
                    }
                },
            };
            if let Err(e) = res {
                exec_res = Err(e);
                break 'ticks;
            }
        }
        if sleep_ms > 0 {
            tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
        }
    }

    {
        let mut guard = hub.lock().await;
        if let Some(slot) = guard
            .sessions
            .get_mut(sid)
            .and_then(|s| s.contexts.get_mut(context_id))
        {
            slot.pressed_keys = pressed_keys;
            slot.pressed_buttons = pressed_buttons;
        }
    }

    exec_res?;
    Ok(json!({}))
}

pub(crate) async fn handle_release_actions(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let context_id = params
        .get("context")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BidiError::invalid_argument("missing required string 'context'"))?;
    let ctx = resolve_context(hub, sid, context_id).await?;
    let (mut keys, mut buttons) = {
        let mut guard = hub.lock().await;
        let session = guard
            .sessions
            .get_mut(sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        let slot = session.contexts.get_mut(context_id).ok_or_else(|| {
            BidiError::no_such_frame(format!("unknown browsing context: {context_id}"))
        })?;
        (
            std::mem::take(&mut slot.pressed_keys),
            std::mem::take(&mut slot.pressed_buttons),
        )
    };

    while let Some(btn) = buttons.pop() {
        let _ = dispatch_mouse(
            hub,
            sid,
            &ctx,
            NativeMouseKind::Up,
            0.0,
            0.0,
            btn,
            buttons_mask(&buttons),
            1,
            modifiers_mask(&keys) as u64,
        )
        .await;
    }
    while let Some(raw_key) = keys.pop() {
        let mods = modifiers_mask(&keys);
        let _ = dispatch_key(hub, sid, &ctx, NativeKeyKind::KeyUp, &raw_key, mods).await;
    }
    Ok(json!({}))
}

// ---------------------------------------------------------------------------
// input.setFiles
// ---------------------------------------------------------------------------

fn check_host_file_allowed(path: &Path) -> Result<PathBuf, BidiError> {
    let raw_s = path.to_string_lossy();
    if raw_s.is_empty() || raw_s.contains('\0') {
        return Err(BidiError::invalid_argument("invalid file path"));
    }
    let allow_all = diting::diting_net::client::allow_file_access();
    let allowed_roots: Vec<PathBuf> = if allow_all {
        Vec::new()
    } else {
        let mut roots = Vec::new();
        let tmp = std::env::temp_dir();
        if let Ok(c) = std::fs::canonicalize(&tmp) {
            roots.push(c);
        }
        roots.push(tmp);
        if let Ok(dir) = std::env::var("DITING_UPLOAD_DIR")
            && !dir.is_empty()
        {
            let p = PathBuf::from(&dir);
            if let Ok(c) = std::fs::canonicalize(&p) {
                roots.push(c);
            }
            roots.push(p);
        }
        roots
    };

    if !allow_all {
        let mut norm = PathBuf::new();
        for comp in path.components() {
            match comp {
                Component::ParentDir => {
                    norm.pop();
                }
                Component::CurDir => {}
                other => norm.push(other.as_os_str()),
            }
        }
        if !allowed_roots.iter().any(|r| norm.starts_with(r)) {
            return Err(BidiError::unable_to_set_file_input(format!(
                "file path outside allowed upload root: {raw_s}"
            )));
        }
    }

    let canon = std::fs::canonicalize(path)
        .map_err(|e| BidiError::unable_to_set_file_input(format!("cannot access {raw_s}: {e}")))?;
    if !allow_all && !allowed_roots.iter().any(|r| canon.starts_with(r)) {
        return Err(BidiError::unable_to_set_file_input(format!(
            "resolved path outside allowed upload root: {raw_s}"
        )));
    }
    let meta = std::fs::metadata(&canon)
        .map_err(|e| BidiError::unable_to_set_file_input(format!("cannot stat {raw_s}: {e}")))?;
    if !meta.is_file() {
        return Err(BidiError::unable_to_set_file_input(format!(
            "path is not a regular file: {raw_s}"
        )));
    }
    Ok(canon)
}

fn read_file_specs(paths: Vec<String>) -> Result<Vec<Value>, BidiError> {
    let mut total = 0u64;
    let mut specs = Vec::with_capacity(paths.len());
    for raw_path in &paths {
        let path = Path::new(raw_path);
        let canon = check_host_file_allowed(path)?;
        let file = std::fs::File::open(&canon)
            .map_err(|e| BidiError::unable_to_set_file_input(format!("read {raw_path}: {e}")))?;
        let meta = file
            .metadata()
            .map_err(|e| BidiError::unable_to_set_file_input(format!("stat {raw_path}: {e}")))?;
        let rem = MAX_FILE_INPUT_BYTES.saturating_sub(total);
        if !meta.is_file() || meta.len() > rem {
            return Err(BidiError::unable_to_set_file_input(
                "file unreadable or too large",
            ));
        }
        let mut bytes = Vec::new();
        file.take(rem.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| BidiError::unable_to_set_file_input(format!("read {raw_path}: {e}")))?;
        total = total.saturating_add(bytes.len() as u64);
        if total > MAX_FILE_INPUT_BYTES {
            return Err(BidiError::unable_to_set_file_input(
                "selected files exceed 128 MiB",
            ));
        }
        let last_modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let mime = diting::mime::from_path_opt(path).unwrap_or("");
        specs.push(json!({ "name": name, "content_base64": b64, "last_modified": last_modified, "mime": mime }));
    }
    Ok(specs)
}

pub(crate) async fn handle_set_files(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let context_id = params
        .get("context")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BidiError::invalid_argument("missing required string 'context'"))?;
    let shared_id = params
        .get("element")
        .and_then(|e| e.get("sharedId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BidiError::invalid_argument("missing element.sharedId string"))?;
    let raw_files = params
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| BidiError::invalid_argument("missing required 'files' array"))?;
    if raw_files.len() > MAX_FILE_INPUT_COUNT {
        return Err(BidiError::unable_to_set_file_input("too many files"));
    }
    let paths: Vec<String> = raw_files
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .ok_or_else(|| BidiError::invalid_argument("file path must be a string"))
        })
        .collect::<Result<_, _>>()?;

    let ctx = resolve_context(hub, sid, context_id).await?;
    let sid_lit = js_str(shared_id);
    let check_js = format!(
        "(function(){{{BIDI_SERIALIZE_HELPER_JS}var el=__bidiLookupShared({sid_lit});\
         if(!el)return{{__err:'no_such_node'}};\
         if(el.nodeType!==1||el.tagName!=='INPUT'||(el.getAttribute('type')||'').toLowerCase()!=='file')return{{__err:'not_file'}};\
         if(el.disabled)return{{__err:'disabled'}};return{{multiple:!!el.multiple}};}})()"
    );
    let (chk, _, c1, _) = send_command(&ctx.engine_session, |reply| {
        SessionCommand::EvalRemotePrivileged {
            script: check_js,
            await_promise: false,
            return_by_value: true,
            timeout_ms: Some(5000),
            reply,
        }
    })
    .await
    .map_err(BidiError::from_session_err)?;
    emit_console_calls(hub, sid, &ctx.context_id, c1).await;
    let chk_val = chk.info.value.unwrap_or(Value::Null);
    if let Some(err) = chk_val.get("__err").and_then(Value::as_str) {
        return match err {
            "no_such_node" => Err(BidiError::no_such_node(format!(
                "unknown element: {shared_id}"
            ))),
            "disabled" => Err(BidiError::unable_to_set_file_input(
                "file input is disabled",
            )),
            _ => Err(BidiError::unable_to_set_file_input(
                "element is not <input type=\"file\">",
            )),
        };
    }
    if paths.len() > 1
        && !chk_val
            .get("multiple")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        return Err(BidiError::unable_to_set_file_input(
            "input does not accept multiple files",
        ));
    }

    let specs = tokio::task::spawn_blocking(move || read_file_specs(paths))
        .await
        .map_err(|e| BidiError::unknown_error(format!("file read task failed: {e}")))??;
    let specs_lit = serde_json::to_string(&specs).unwrap_or_else(|_| "[]".into());
    let apply_js = format!(
        "(function(){{{BIDI_SERIALIZE_HELPER_JS}var el=__bidiLookupShared({sid_lit});\
         if(!el)return{{__err:'no_such_node'}};\
         if(el.nodeType!==1||el.tagName!=='INPUT'||(el.getAttribute('type')||'').toLowerCase()!=='file'||el.disabled)return{{__err:'unable'}};\
         var specs={specs_lit},prevLen=el.files?el.files.length:0,dt=new DataTransfer();\
         for(var i=0;i<specs.length;i++){{var s=specs[i],bin=atob(s.content_base64||''),b=new Uint8Array(bin.length);\
         for(var j=0;j<bin.length;j++)b[j]=bin.charCodeAt(j);\
         var o={{type:String(s.mime||'')}};if(s.last_modified!=null)o.lastModified=Number(s.last_modified);\
         dt.items.add(new File([b],String(s.name||'file'),o));}}\
         el.files=dt.files;\
         var mk=(globalThis.__diting_cdp&&globalThis.__diting_cdp.markTrusted)||function(e){{return e;}};\
         if(specs.length===0&&prevLen===0){{el.dispatchEvent(mk(new Event('cancel',{{bubbles:true}})));}}\
         else{{el.dispatchEvent(mk(new Event('input',{{bubbles:true}})));el.dispatchEvent(mk(new Event('change',{{bubbles:true}})));}}\
         return{{ok:true}};}})()"
    );
    let (app, _, c2, _) = send_command(&ctx.engine_session, |reply| {
        SessionCommand::EvalRemotePrivileged {
            script: apply_js,
            await_promise: false,
            return_by_value: true,
            timeout_ms: Some(10_000),
            reply,
        }
    })
    .await
    .map_err(BidiError::from_session_err)?;
    emit_console_calls(hub, sid, &ctx.context_id, c2).await;
    if let Some(exc) = app.exception {
        return Err(BidiError::unable_to_set_file_input(exc.text()));
    }
    if let Some(err) = app
        .info
        .value
        .as_ref()
        .and_then(|v| v.get("__err"))
        .and_then(Value::as_str)
    {
        return match err {
            "no_such_node" => Err(BidiError::no_such_node(format!(
                "unknown element: {shared_id}"
            ))),
            _ => Err(BidiError::unable_to_set_file_input(
                "failed to set file input",
            )),
        };
    }
    Ok(json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pua_key_mapping_and_modifier_masks() {
        let (k, c, vk, pr) = map_webdriver_key("\u{E006}");
        assert_eq!(
            (k.as_str(), c.as_str(), vk, pr),
            ("Enter", "Enter", 13, false)
        );
        let (k2, c2, vk2, pr2) = map_webdriver_key("\u{E00D}");
        assert_eq!(
            (k2.as_str(), c2.as_str(), vk2, pr2),
            (" ", "Space", 32, true)
        );
        let (k3, c3, vk3, pr3) = map_webdriver_key("\u{E012}");
        assert_eq!(
            (k3.as_str(), c3.as_str(), vk3, pr3),
            ("ArrowLeft", "ArrowLeft", 37, false)
        );
        let (k4, c4, vk4, pr4) = map_webdriver_key("a");
        assert_eq!(
            (k4.as_str(), c4.as_str(), vk4, pr4),
            ("a", "KeyA", 65, true)
        );
        let (k5, c5, vk5, pr5) = map_webdriver_key("\u{E03C}");
        assert_eq!(
            (k5.as_str(), c5.as_str(), vk5, pr5),
            ("F12", "F12", 123, false)
        );

        assert_eq!(
            modifiers_mask(&["\u{E009}".into(), "\u{E008}".into()]),
            2 | 8
        );
        assert_eq!(buttons_mask(&[0, 2]), 1 | 2);
    }

    #[test]
    fn parse_action_sources_validates_types_and_rejects_bad_inputs() {
        let ok = parse_action_sources(&json!([
            {
                "type": "key",
                "id": "kbd",
                "actions": [
                    { "type": "keyDown", "value": "a" },
                    { "type": "pause", "duration": 10 },
                    { "type": "keyUp", "value": "a" }
                ]
            },
            {
                "type": "pointer",
                "id": "mouse",
                "parameters": { "pointerType": "mouse" },
                "actions": [
                    { "type": "pointerMove", "x": 10, "y": 20, "origin": "viewport" },
                    { "type": "pointerDown", "button": 0 },
                    { "type": "pointerUp", "button": 0 }
                ]
            },
            {
                "type": "wheel",
                "id": "whl",
                "actions": [
                    { "type": "scroll", "x": 0, "y": 0, "deltaX": 0, "deltaY": 120 }
                ]
            }
        ]));
        assert_eq!(ok.unwrap().len(), 3);

        // Negative duration -> invalid argument.
        assert_eq!(
            parse_action_sources(&json!([{
                "type": "none",
                "id": "n",
                "actions": [{ "type": "pause", "duration": -1 }]
            }]))
            .unwrap_err()
            .error,
            "invalid argument"
        );
        // Multi-char key value -> invalid argument.
        assert_eq!(
            parse_action_sources(&json!([{
                "type": "key",
                "id": "k",
                "actions": [{ "type": "keyDown", "value": "ab" }]
            }]))
            .unwrap_err()
            .error,
            "invalid argument"
        );
        // Unknown source type -> invalid argument.
        assert_eq!(
            parse_action_sources(&json!([{ "type": "gamepad", "id": "g", "actions": [] }]))
                .unwrap_err()
                .error,
            "invalid argument"
        );
        // Wheel pointer origin -> invalid argument.
        assert_eq!(
            parse_action_sources(&json!([{
                "type": "wheel",
                "id": "w",
                "actions": [{ "type": "scroll", "x": 0, "y": 0, "deltaX": 0, "deltaY": 10, "origin": "pointer" }]
            }]))
            .unwrap_err()
            .error,
            "invalid argument"
        );
    }
}
