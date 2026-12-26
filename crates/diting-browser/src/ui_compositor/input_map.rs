//! Desktop, game, and touch input mapping helpers for the generic UI compositor.
//!
//! Pure, cross-platform converters from protocol JSON payloads (`key`, `mouse`,
//! `touch`) into native V8 input events. Zero `unsafe` (R3).

use diting::diting_js::{
    NativeInputOp, NativeKeyEvent, NativeKeyKind, NativeMouseEvent, NativeMouseKind,
    NativeTouchKind, NativeTouchPoint,
};

/// Key command phase accepted by `{"op": "key", "phase": ...}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyPhase {
    Down,
    Up,
    Press,
}

/// Parse a `key.phase` wire token (`"down"`, `"up"`, `"press"`, or empty -> `"press"`).
pub fn parse_key_phase(phase: &str) -> Option<KeyPhase> {
    match phase.trim().to_ascii_lowercase().as_str() {
        "" | "press" => Some(KeyPhase::Press),
        "down" => Some(KeyPhase::Down),
        "up" => Some(KeyPhase::Up),
        _ => None,
    }
}

/// Parse a `touch.phase` wire token into [`NativeTouchKind`].
pub fn parse_touch_phase(phase: &str) -> Option<NativeTouchKind> {
    match phase {
        "down" => Some(NativeTouchKind::Start),
        "move" => Some(NativeTouchKind::Move),
        "up" => Some(NativeTouchKind::End),
        "cancel" => Some(NativeTouchKind::Cancel),
        _ => None,
    }
}

/// Parse a `touch.phase` wire token into `(NativeInputOp::Touch, is_move)`.
pub fn build_touch_op(phase: &str, x: f64, y: f64) -> Option<(NativeInputOp, bool)> {
    let kind = parse_touch_phase(phase)?;
    let is_move = matches!(kind, NativeTouchKind::Move);
    let force = if matches!(kind, NativeTouchKind::End | NativeTouchKind::Cancel) {
        0.0
    } else {
        1.0
    };
    let op = NativeInputOp::Touch {
        kind,
        points: vec![NativeTouchPoint {
            id: 0,
            x,
            y,
            radius_x: 1.0,
            radius_y: 1.0,
            rotation_angle: 0.0,
            force,
        }],
    };
    Some((op, is_move))
}

/// Build the 1 or 2 [`NativeKeyEvent`] items for a `key` command (`down`, `up`,
/// or `press` -> `down` + `up`). Returns `None` on unknown phase.
pub fn build_key_events(
    phase: &str,
    key: &str,
    code_opt: Option<&str>,
    text_opt: Option<&str>,
    modifiers: i64,
) -> Option<Vec<NativeKeyEvent>> {
    match parse_key_phase(phase)? {
        KeyPhase::Down => Some(vec![build_key_event(
            NativeKeyKind::KeyDown,
            key,
            code_opt,
            text_opt,
            modifiers,
        )]),
        KeyPhase::Up => Some(vec![build_key_event(
            NativeKeyKind::KeyUp,
            key,
            code_opt,
            text_opt,
            modifiers,
        )]),
        KeyPhase::Press => Some(vec![
            build_key_event(NativeKeyKind::KeyDown, key, code_opt, text_opt, modifiers),
            build_key_event(NativeKeyKind::KeyUp, key, code_opt, text_opt, modifiers),
        ]),
    }
}

/// Parse a `mouse.phase` wire token into [`NativeMouseKind`].
pub fn parse_mouse_phase(phase: &str) -> Option<NativeMouseKind> {
    match phase.trim().to_ascii_lowercase().as_str() {
        "down" => Some(NativeMouseKind::Down),
        "move" => Some(NativeMouseKind::Move),
        "up" => Some(NativeMouseKind::Up),
        _ => None,
    }
}

/// Map a wire mouse button name (`"left"`, `"middle"`, `"right"`, `"back"`,
/// `"forward"`, `"none"`) to `(DOM MouseEvent.button, MouseEvent.buttons mask)`.
pub fn mouse_button_code_and_mask(button: &str) -> (u8, u64) {
    match button.trim().to_ascii_lowercase().as_str() {
        "" | "left" => (0, 1),
        "middle" => (1, 4),
        "right" => (2, 2),
        "back" => (3, 8),
        "forward" => (4, 16),
        "none" => (0, 0),
        _ => (0, 1),
    }
}

/// Convert a wire `mouse` command into a [`NativeMouseEvent`], maintaining
/// `held_buttons` across `down`/`move`/`up` so drag sequences preserve button
/// bitmasks even when the client omits `buttons` on `move`.
#[allow(clippy::too_many_arguments)]
pub fn build_mouse_event(
    phase: &str,
    x: f64,
    y: f64,
    button: Option<&str>,
    explicit_buttons: Option<u64>,
    click_count: Option<u64>,
    modifiers: u64,
    held_buttons: &mut u64,
) -> Option<NativeMouseEvent> {
    let kind = parse_mouse_phase(phase)?;
    let (button_code, buttons, count) = match kind {
        NativeMouseKind::Down => {
            let (code, mask) = mouse_button_code_and_mask(button.unwrap_or("left"));
            *held_buttons |= mask;
            let buttons = match explicit_buttons {
                Some(b) => {
                    *held_buttons = b;
                    b
                }
                None => *held_buttons,
            };
            (code, buttons, click_count.unwrap_or(1))
        }
        NativeMouseKind::Move => {
            let buttons = match explicit_buttons {
                Some(b) => {
                    *held_buttons = b;
                    b
                }
                None => *held_buttons,
            };
            (0, buttons, click_count.unwrap_or(0))
        }
        NativeMouseKind::Up => {
            let (code, mask) = mouse_button_code_and_mask(button.unwrap_or("left"));
            *held_buttons &= !mask;
            let buttons = match explicit_buttons {
                Some(b) => {
                    *held_buttons = b;
                    b
                }
                None => *held_buttons,
            };
            (code, buttons, click_count.unwrap_or(1))
        }
    };

    Some(NativeMouseEvent {
        kind,
        x,
        y,
        button_code,
        buttons,
        click_count: count,
        modifiers,
    })
}

/// Build a [`NativeKeyEvent`] from protocol key parameters, deriving standard
/// DOM `code`, Windows/DOM virtual-key code (`vk`), and printable `text` when
/// omitted by the caller.
///
/// Modifier bitmask matches the native V8 input layer:
/// `1 = Alt`, `2 = Ctrl`, `4 = Meta`, `8 = Shift`.
pub fn build_key_event(
    kind: NativeKeyKind,
    key: &str,
    code_opt: Option<&str>,
    text_opt: Option<&str>,
    modifiers: i64,
) -> NativeKeyEvent {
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

    NativeKeyEvent {
        kind,
        key: norm_key,
        code,
        text,
        modifiers,
        vk,
        commands: Vec::new(),
    }
}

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
        "Insert" => ("Insert".into(), "Insert".into(), 45, String::new()),
        "Shift" => ("Shift".into(), "ShiftLeft".into(), 16, String::new()),
        "Control" => ("Control".into(), "ControlLeft".into(), 17, String::new()),
        "Alt" => ("Alt".into(), "AltLeft".into(), 18, String::new()),
        "Meta" => ("Meta".into(), "MetaLeft".into(), 91, String::new()),
        "F1" => ("F1".into(), "F1".into(), 112, String::new()),
        "F2" => ("F2".into(), "F2".into(), 113, String::new()),
        "F3" => ("F3".into(), "F3".into(), 114, String::new()),
        "F4" => ("F4".into(), "F4".into(), 115, String::new()),
        "F5" => ("F5".into(), "F5".into(), 116, String::new()),
        "F6" => ("F6".into(), "F6".into(), 117, String::new()),
        "F7" => ("F7".into(), "F7".into(), 118, String::new()),
        "F8" => ("F8".into(), "F8".into(), 119, String::new()),
        "F9" => ("F9".into(), "F9".into(), 120, String::new()),
        "F10" => ("F10".into(), "F10".into(), 121, String::new()),
        "F11" => ("F11".into(), "F11".into(), 122, String::new()),
        "F12" => ("F12".into(), "F12".into(), 123, String::new()),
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
                let (code, vk) = punctuation_code_and_vk(ch);
                let text = if ch.is_control() {
                    String::new()
                } else {
                    other.to_string()
                };
                return (other.to_string(), code.to_string(), vk, text);
            }
            (other.to_string(), other.to_string(), 0, String::new())
        }
    }
}

fn punctuation_code_and_vk(ch: char) -> (&'static str, i64) {
    match ch {
        '-' | '_' => ("Minus", 189),
        '=' | '+' => ("Equal", 187),
        '[' | '{' => ("BracketLeft", 219),
        ']' | '}' => ("BracketRight", 221),
        '\\' | '|' => ("Backslash", 220),
        ';' | ':' => ("Semicolon", 186),
        '\'' | '"' => ("Quote", 222),
        ',' | '<' => ("Comma", 188),
        '.' | '>' => ("Period", 190),
        '/' | '?' => ("Slash", 191),
        '`' | '~' => ("Backquote", 192),
        _ => ("", 0),
    }
}
