//! Desktop, game, and touch input mapping helpers for the generic UI compositor.
//!
//! Pure, cross-platform converters from protocol JSON payloads (`key`, `mouse`,
//! `touch`) into native V8 input events. Zero `unsafe` (R3).

use std::collections::BTreeMap;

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

/// Per-session active multi-touch slot tracker (`evdev` MT Protocol B slots).
///
/// Tracks currently pressed fingers (`id -> (x, y)`) so each per-finger wire
/// command (`down`/`move`/`up`/`cancel`) translates cleanly into a single-finger
/// delta [`NativeInputOp::Touch`] without cross-talk between concurrent fingers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActiveTouchTracker {
    active: BTreeMap<u8, (f64, f64)>,
}

impl ActiveTouchTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.active.clear();
    }

    pub fn len(&self) -> usize {
        self.active.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    #[allow(dead_code)]
    pub fn contains(&self, id: u8) -> bool {
        self.active.contains_key(&id)
    }

    #[allow(dead_code)]
    pub fn coords(&self, id: u8) -> Option<(f64, f64)> {
        self.active.get(&id).copied()
    }

    /// Update tracked multi-touch state for `(phase, id, x, y)` and build the
    /// matching `(NativeInputOp::Touch, is_move)` delta payload.
    pub fn build_touch_op(
        &mut self,
        phase: &str,
        id: u8,
        x: f64,
        y: f64,
    ) -> Option<(NativeInputOp, bool)> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let kind = parse_touch_phase(phase)?;
        let is_move = matches!(kind, NativeTouchKind::Move);
        let force = match kind {
            NativeTouchKind::Start => {
                self.active.insert(id, (x, y));
                1.0
            }
            NativeTouchKind::Move => {
                let entry = self.active.get_mut(&id)?;
                *entry = (x, y);
                1.0
            }
            NativeTouchKind::End | NativeTouchKind::Cancel => {
                self.active.remove(&id)?;
                0.0
            }
        };
        let op = NativeInputOp::Touch {
            kind,
            points: vec![NativeTouchPoint {
                id: i64::from(id),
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
}

/// Parse a `touch.phase` wire token into `(NativeInputOp::Touch, is_move)` while
/// updating `tracker` for finger `id`.
pub fn build_touch_op(
    phase: &str,
    id: u8,
    x: f64,
    y: f64,
    tracker: &mut ActiveTouchTracker,
) -> Option<(NativeInputOp, bool)> {
    tracker.build_touch_op(phase, id, x, y)
}

/// Map `ui_compositor` wire modifier bits (`1 = Shift, 2 = Ctrl, 4 = Alt, 8 = Meta`)
/// to the native V8/CDP input bitmask (`1 = Alt, 2 = Ctrl, 4 = Meta, 8 = Shift`).
#[inline]
pub fn map_ui_modifiers_to_v8(ui_mods: i64) -> i64 {
    let mut out = 0i64;
    if (ui_mods & 1) != 0 {
        out |= 8; // Shift
    }
    if (ui_mods & 2) != 0 {
        out |= 2; // Ctrl
    }
    if (ui_mods & 4) != 0 {
        out |= 1; // Alt
    }
    if (ui_mods & 8) != 0 {
        out |= 4; // Meta
    }
    out
}

/// Build the 1 or 2 [`NativeKeyEvent`] items for a `key` command (`down`, `up`,
/// or `press` -> `down` + `up`). Returns `None` on unknown phase.
pub fn build_key_events(
    phase: &str,
    key: &str,
    code_opt: Option<&str>,
    text_opt: Option<&str>,
    modifiers: i64,
    repeat: bool,
) -> Option<Vec<NativeKeyEvent>> {
    match parse_key_phase(phase)? {
        KeyPhase::Down => Some(vec![build_key_event(
            NativeKeyKind::KeyDown,
            key,
            code_opt,
            text_opt,
            modifiers,
            repeat,
        )]),
        KeyPhase::Up => Some(vec![build_key_event(
            NativeKeyKind::KeyUp,
            key,
            code_opt,
            text_opt,
            modifiers,
            false,
        )]),
        KeyPhase::Press => Some(vec![
            build_key_event(
                NativeKeyKind::KeyDown,
                key,
                code_opt,
                text_opt,
                modifiers,
                repeat,
            ),
            build_key_event(
                NativeKeyKind::KeyUp,
                key,
                code_opt,
                text_opt,
                modifiers,
                false,
            ),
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
        modifiers: map_ui_modifiers_to_v8(modifiers as i64) as u64,
    })
}

/// Build a [`NativeKeyEvent`] from protocol key parameters, deriving standard
/// DOM `code`, Windows/DOM virtual-key code (`vk`), and printable `text` when
/// omitted by the caller.
///
/// Wire modifier bitmask (`ui_compositor` protocol):
/// `1 = Shift`, `2 = Ctrl`, `4 = Alt`, `8 = Meta`.
/// Converted internally to the native V8 input bitmask (`1 = Alt`, `2 = Ctrl`,
/// `4 = Meta`, `8 = Shift`).
pub fn build_key_event(
    kind: NativeKeyKind,
    key: &str,
    code_opt: Option<&str>,
    text_opt: Option<&str>,
    modifiers: i64,
    repeat: bool,
) -> NativeKeyEvent {
    let is_up = matches!(kind, NativeKeyKind::KeyUp);
    let v8_modifiers = map_ui_modifiers_to_v8(modifiers);
    let has_cmd_mod = (v8_modifiers & 0b0111) != 0;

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
        modifiers: v8_modifiers,
        vk,
        repeat: !is_up && repeat,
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

pub(super) fn write_band_kind(
    sink: &mut dyn super::shm::FrameSink,
    kind: &diting::diting_js::ops::BandDirtyKind,
    force_emit: bool,
) -> std::io::Result<Option<super::shm::FrameWrite>> {
    use diting::diting_js::ops::BandDirtyKind;
    match kind {
        BandDirtyKind::Unchanged => Ok(None),
        BandDirtyKind::Full { rgba } => {
            if force_emit {
                sink.write_full_rgba_force_coalescing(rgba)
            } else {
                sink.write_full_rgba(rgba)
            }
        }
        BandDirtyKind::SubRect { x, y, w, h, rgba } => {
            sink.write_subrect_rgba(*x, *y, *w, *h, rgba)
        }
        BandDirtyKind::SubRects { rects } => {
            let refs: Vec<(u32, u32, u32, u32, &[u8])> = rects
                .iter()
                .map(|r| (r.x, r.y, r.w, r.h, r.rgba.as_slice()))
                .collect();
            sink.write_subrects_rgba(&refs)
        }
        BandDirtyKind::ScrollShift {
            shift_x,
            shift_y,
            strips,
        } => {
            let refs: Vec<(u32, u32, u32, u32, &[u8])> = strips
                .iter()
                .map(|s| (s.x, s.y, s.w, s.h, s.rgba.as_slice()))
                .collect();
            sink.apply_scroll_shift_and_strips(*shift_x, *shift_y, &refs)
        }
        BandDirtyKind::GpuResident { dirty_rects } => sink.present_gpu_resident(dirty_rects),
    }
}

pub(super) fn is_touch_move(cmd: &super::SessionCmd) -> bool {
    matches!(cmd, super::SessionCmd::Touch { phase, .. } if phase == "move")
}

/// Coalesce a contiguous run of queued `Touch { phase: "move", .. }` commands
/// keyed by finger `id`.
///
/// Preserves the latest coordinates for every distinct `id` in first-seen order
/// (never dropping finger `a`'s move when finger `b` moves) and stops at the
/// first non-move command so `down`/`up`/`cancel` ordering is never reordered.
pub(super) fn coalesce_touch_move_burst<F>(
    first: super::SessionCmd,
    mut try_next: F,
) -> (Vec<super::SessionCmd>, Option<super::SessionCmd>)
where
    F: FnMut() -> Option<super::SessionCmd>,
{
    let mut coalesced: Vec<super::SessionCmd> = vec![first];
    let mut trailing: Option<super::SessionCmd> = None;
    while let Some(next) = try_next() {
        if let super::SessionCmd::Touch { ref phase, id, .. } = next
            && phase == "move"
        {
            if let Some(slot) = coalesced.iter_mut().find(|existing| {
                matches!(existing, super::SessionCmd::Touch { id: eid, .. } if *eid == id)
            }) {
                *slot = next;
            } else {
                coalesced.push(next);
            }
        } else {
            trailing = Some(next);
            break;
        }
    }
    (coalesced, trailing)
}

pub(super) fn is_mouse_move(cmd: &super::SessionCmd) -> bool {
    matches!(cmd, super::SessionCmd::Mouse { phase, .. } if phase.eq_ignore_ascii_case("move"))
}

pub(super) fn is_timeout_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("js_timeout")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("terminated")
}
