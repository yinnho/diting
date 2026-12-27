//! W3C WebDriver BiDi `input` parameter validation, AST types, UAX #29
//! single-grapheme-cluster validation, keyboard mapping, per-context state,
//! pointer-init builders, and host file upload validation.
//!
//! Loaded from `input.rs` via `#[path = "input_validate.rs"] mod input_validate;`.

use std::collections::{HashMap, HashSet};
use std::f64::consts::{FRAC_PI_2, TAU};
use std::io::{ErrorKind, Read as _};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{Instant, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{Map, Value, json};

use super::super::envelope::BidiError;

const MAX_SAFE_JS_UINT: u64 = 9_007_199_254_740_991;
const MAX_SAFE_JS_INT: i64 = 9_007_199_254_740_991;
const MAX_ACTION_SOURCES: usize = 256;
const MAX_ACTION_TICKS: usize = 10_000;
pub(super) const MAX_FILE_INPUT_COUNT: usize = 256;
const MAX_FILE_INPUT_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone)]
pub(super) enum Origin {
    Viewport,
    Pointer,
    Element(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PointerType {
    Mouse,
    Pen,
    Touch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SourceKind {
    None,
    Key,
    Pointer(PointerType),
    Wheel,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct PointerProps {
    pub(super) width: Option<u64>,
    pub(super) height: Option<u64>,
    pub(super) pressure: Option<f64>,
    pub(super) tangential_pressure: Option<f64>,
    pub(super) twist: Option<u32>,
    pub(super) altitude_angle: Option<f64>,
    pub(super) azimuth_angle: Option<f64>,
}

#[derive(Debug, Clone)]
pub(super) enum ActionStep {
    Pause(u64),
    KeyDown(String),
    KeyUp(String),
    PointerDown {
        button: u32,
        props: PointerProps,
    },
    PointerUp {
        button: u32,
    },
    PointerMove {
        x: f64,
        y: f64,
        duration: u64,
        origin: Origin,
        props: PointerProps,
    },
    WheelScroll {
        x: i64,
        y: i64,
        dx: i64,
        dy: i64,
        duration: u64,
        origin: Origin,
    },
}

#[derive(Debug, Clone)]
pub(super) struct ActionSource {
    pub(super) id: String,
    pub(super) kind: SourceKind,
    pub(super) steps: Vec<ActionStep>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MappedKey {
    pub(super) key: String,
    pub(super) code: String,
    pub(super) location: u32,
    pub(super) vk: i64,
    pub(super) printable: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CtxGeom {
    pub(super) ox: f64,
    pub(super) oy: f64,
    pub(super) vw: f64,
    pub(super) vh: f64,
}

// ---------------------------------------------------------------------------
// Per-context persistent input state (never locked across `.await`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(super) struct PointerState {
    pub(super) pointer_type: PointerType,
    pub(super) pointer_id: i64,
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) pressed_buttons: Vec<u32>,
    pub(super) last_down_time: Option<Instant>,
    pub(super) last_down_xy: (f64, f64),
    pub(super) last_down_button: Option<u32>,
    pub(super) click_count: u64,
}

#[derive(Clone, Debug)]
pub(super) struct ContextInputState {
    pub(super) pointers: HashMap<String, PointerState>,
    pub(super) press_order: Vec<(String, u32)>,
    next_pointer_id: i64,
    pub(super) clipboard: String,
}

impl Default for ContextInputState {
    fn default() -> Self {
        Self {
            pointers: HashMap::new(),
            press_order: Vec::new(),
            next_pointer_id: 2,
            clipboard: String::new(),
        }
    }
}

impl ContextInputState {
    pub(super) fn ensure_pointer(&mut self, source_id: &str, pt: PointerType) -> &mut PointerState {
        if !self.pointers.contains_key(source_id) {
            let pid = if pt == PointerType::Mouse {
                1
            } else {
                let id = self.next_pointer_id;
                self.next_pointer_id += 1;
                id
            };
            self.pointers.insert(
                source_id.to_string(),
                PointerState {
                    pointer_type: pt,
                    pointer_id: pid,
                    x: 0.0,
                    y: 0.0,
                    pressed_buttons: Vec::new(),
                    last_down_time: None,
                    last_down_xy: (0.0, 0.0),
                    last_down_button: None,
                    click_count: 0,
                },
            );
        }
        let st = self.pointers.get_mut(source_id).expect("inserted above");
        st.pointer_type = pt;
        st
    }

    pub(super) fn recompute_pressed_buttons(&self, out: &mut Vec<u32>) {
        out.clear();
        for ps in self.pointers.values() {
            for &b in &ps.pressed_buttons {
                if !out.contains(&b) {
                    out.push(b);
                }
            }
        }
    }
}

type StateKey = (String, String);

fn input_states() -> &'static StdMutex<HashMap<StateKey, ContextInputState>> {
    static MAP: OnceLock<StdMutex<HashMap<StateKey, ContextInputState>>> = OnceLock::new();
    MAP.get_or_init(|| StdMutex::new(HashMap::new()))
}

pub(super) fn load_ctx_state(sid: &str, ctx_id: &str) -> ContextInputState {
    input_states()
        .lock()
        .ok()
        .and_then(|m| m.get(&(sid.to_string(), ctx_id.to_string())).cloned())
        .unwrap_or_default()
}

pub(super) fn save_ctx_state(
    sid: &str,
    ctx_id: &str,
    state: ContextInputState,
    live_sids: &HashSet<String>,
) {
    if let Ok(mut m) = input_states().lock() {
        m.retain(|(k_sid, _), _| live_sids.contains(k_sid));
        m.insert((sid.to_string(), ctx_id.to_string()), state);
    }
}

pub(super) fn remove_ctx_state(sid: &str, ctx_id: &str) {
    if let Ok(mut m) = input_states().lock() {
        m.remove(&(sid.to_string(), ctx_id.to_string()));
    }
}

pub(super) fn take_ctx_state(
    sid: &str,
    ctx_id: &str,
    live_sids: &HashSet<String>,
) -> ContextInputState {
    if let Ok(mut m) = input_states().lock() {
        let taken = m
            .remove(&(sid.to_string(), ctx_id.to_string()))
            .unwrap_or_default();
        m.retain(|(k_sid, _), _| live_sids.contains(k_sid));
        taken
    } else {
        ContextInputState::default()
    }
}

// ---------------------------------------------------------------------------
// JS helpers & pointer event init builder
// ---------------------------------------------------------------------------

pub(super) fn js_str(s: &str) -> String {
    serde_json::to_string(s)
        .unwrap_or_else(|_| "\"\"".into())
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

pub(super) fn js_opt_str(s: Option<&str>) -> String {
    s.map(js_str).unwrap_or_else(|| "null".to_string())
}

pub(super) fn check_viewport_bounds(geom: CtxGeom, tx: f64, ty: f64) -> Result<(), BidiError> {
    if !tx.is_finite() || !ty.is_finite() || tx < 0.0 || ty < 0.0 || tx > geom.vw || ty > geom.vh {
        return Err(BidiError::move_target_out_of_bounds(format!(
            "target ({tx}, {ty}) outside viewport ({}x{})",
            geom.vw, geom.vh
        )));
    }
    Ok(())
}

/// Shared JS snippet binding `__tWin`, `__tDoc`, `__ox`, `__oy`, `__mk`, `__hitEl`.
pub(super) const JS_FRAME_AND_HIT_HELPERS: &str = r#"
var __c = globalThis.__diting_cdp, __tWin = globalThis, __tDoc = document, __ox = 0, __oy = 0;
if (__fid) {
  var __ifr = __c && typeof __c.findIframeById === 'function' ? __c.findIframeById(__fid) : null;
  if (!__ifr) return { __err: 'no_such_frame' };
  var __fh = __c.iframeHandles ? __c.iframeHandles(__ifr, true) : null;
  __tWin = (__fh && __fh.win) || __ifr.contentWindow || globalThis;
  __tDoc = (__fh && __fh.doc) || __ifr.contentDocument || (__tWin && __tWin.document) || document;
  var __fr = __ifr.getBoundingClientRect();
  var __fcs = typeof getComputedStyle === 'function' ? getComputedStyle(__ifr) : null;
  __ox = __fr.left + (__fcs ? (parseFloat(__fcs.borderLeftWidth) || 0) + (parseFloat(__fcs.paddingLeft) || 0) : 0);
  __oy = __fr.top + (__fcs ? (parseFloat(__fcs.borderTopWidth) || 0) + (parseFloat(__fcs.paddingTop) || 0) : 0);
}
function __mk(ev) {
  if (__c && typeof __c.markTrusted === 'function') __c.markTrusted(ev);
  if (__tWin !== globalThis && __tWin.__diting_cdp && typeof __tWin.__diting_cdp.markTrusted === 'function')
    __tWin.__diting_cdp.markTrusted(ev);
  return ev;
}
function __hitEl(x, y) {
  var hit = null;
  if (typeof globalThis.__ditingHitCandidates === 'function') {
    try { var cands = globalThis.__ditingHitCandidates.call(__tDoc, x, y); if (cands && cands.length > 0) hit = cands[0]; } catch (_) {}
  }
  if (!hit && typeof __tDoc.elementFromPoint === 'function') { try { hit = __tDoc.elementFromPoint(x, y); } catch (_) {} }
  for (var d = 0; hit && d < 16; d++) {
    var sr = hit.shadowRoot || hit._shadowRoot;
    if (!sr || typeof sr.elementFromPoint !== 'function') break;
    var inner = null; try { inner = sr.elementFromPoint(x, y); } catch (_) {}
    if (!inner || inner === hit) break;
    hit = inner;
  }
  return hit || __tDoc.body || __tDoc.documentElement || __tDoc;
}
"#;

pub(super) const JS_IS_DISABLED_HELPER: &str = r#"
function __isFileInputDisabled(el) {
  if (el.disabled) return true;
  try { if (typeof el.matches === 'function' && el.matches(':disabled')) return true; } catch (_) {}
  for (var p = el.parentElement; p; p = p.parentElement) {
    if (p.tagName === 'FIELDSET' && p.disabled) {
      var fl = null;
      for (var c = p.firstElementChild; c; c = c.nextElementSibling) if (c.tagName === 'LEGEND') { fl = c; break; }
      if (!fl || !fl.contains(el)) return true;
    }
  }
  return false;
}
"#;

pub(super) fn pointer_props_json(
    pointer_type: &str,
    pointer_id: i64,
    xy: (f64, f64),
    btn_btns: (i32, u64),
    modifiers: i64,
    props: PointerProps,
    default_pressure: f64,
) -> Value {
    let mut obj = json!({
        "pointerType": pointer_type,
        "pointerId": pointer_id,
        "isPrimary": true,
        "clientX": xy.0,
        "clientY": xy.1,
        "button": btn_btns.0,
        "buttons": btn_btns.1,
        "width": props.width.unwrap_or(1) as f64,
        "height": props.height.unwrap_or(1) as f64,
        "pressure": props.pressure.unwrap_or(default_pressure),
        "tangentialPressure": props.tangential_pressure.unwrap_or(0.0),
        "twist": props.twist.unwrap_or(0),
        "altKey": (modifiers & 1) != 0,
        "ctrlKey": (modifiers & 2) != 0,
        "metaKey": (modifiers & 4) != 0,
        "shiftKey": (modifiers & 8) != 0,
    });
    if props.altitude_angle.is_some() || props.azimuth_angle.is_some() {
        obj["altitudeAngle"] = json!(props.altitude_angle.unwrap_or(FRAC_PI_2));
        obj["azimuthAngle"] = json!(props.azimuth_angle.unwrap_or(0.0));
    }
    obj
}

// ---------------------------------------------------------------------------
// Primitive JSON validators (W3C BiDi CDDL types)
// ---------------------------------------------------------------------------

fn inv(msg: impl Into<String>) -> BidiError {
    BidiError::invalid_argument(msg)
}

fn parse_js_uint(v: &Value, name: &str) -> Result<u64, BidiError> {
    v.as_u64()
        .filter(|&n| n <= MAX_SAFE_JS_UINT)
        .ok_or_else(|| inv(format!("'{name}' must be a non-negative safe integer")))
}

fn parse_js_int(v: &Value, name: &str) -> Result<i64, BidiError> {
    v.as_i64()
        .filter(|&n| (-MAX_SAFE_JS_INT..=MAX_SAFE_JS_INT).contains(&n))
        .ok_or_else(|| inv(format!("'{name}' must be a safe integer")))
}

fn parse_finite_f64(v: &Value, name: &str) -> Result<f64, BidiError> {
    v.as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| inv(format!("'{name}' must be a finite number")))
}

fn req_js_int(o: &Map<String, Value>, k: &str) -> Result<i64, BidiError> {
    parse_js_int(
        o.get(k)
            .ok_or_else(|| inv(format!("missing required integer '{k}'")))?,
        k,
    )
}

fn req_f64(o: &Map<String, Value>, k: &str) -> Result<f64, BidiError> {
    parse_finite_f64(
        o.get(k)
            .ok_or_else(|| inv(format!("missing required number '{k}'")))?,
        k,
    )
}

fn opt_duration(o: &Map<String, Value>) -> Result<u64, BidiError> {
    match o.get("duration") {
        None => Ok(0),
        Some(v) => parse_js_uint(v, "duration"),
    }
}

fn parse_origin(val: Option<&Value>, allow_pointer: bool) -> Result<Origin, BidiError> {
    match val {
        None => Ok(Origin::Viewport),
        Some(Value::String(s)) if s == "viewport" => Ok(Origin::Viewport),
        Some(Value::String(s)) if s == "pointer" && allow_pointer => Ok(Origin::Pointer),
        Some(Value::Object(o)) => {
            if o.get("type").and_then(Value::as_str) != Some("element") {
                return Err(inv("object origin must have type 'element'"));
            }
            let el = o
                .get("element")
                .and_then(Value::as_object)
                .ok_or_else(|| inv("element origin missing 'element' object"))?;
            let sid = el
                .get("sharedId")
                .and_then(Value::as_str)
                .ok_or_else(|| inv("element origin missing string 'sharedId'"))?;
            Ok(Origin::Element(sid.to_string()))
        }
        Some(_) => Err(inv("invalid action origin")),
    }
}

fn parse_pointer_props(o: &Map<String, Value>) -> Result<PointerProps, BidiError> {
    let mut props = PointerProps::default();
    if let Some(v) = o.get("width") {
        props.width = Some(parse_js_uint(v, "width")?);
    }
    if let Some(v) = o.get("height") {
        props.height = Some(parse_js_uint(v, "height")?);
    }
    if let Some(v) = o.get("pressure") {
        props.pressure = Some(parse_finite_f64(v, "pressure")?);
    }
    if let Some(v) = o.get("tangentialPressure") {
        props.tangential_pressure = Some(parse_finite_f64(v, "tangentialPressure")?);
    }
    if let Some(v) = o.get("twist") {
        let n = parse_js_uint(v, "twist")?;
        if n > 359 {
            return Err(inv("'twist' must be between 0 and 359"));
        }
        props.twist = Some(n as u32);
    }
    if let Some(v) = o.get("altitudeAngle") {
        let n = parse_finite_f64(v, "altitudeAngle")?;
        if !(0.0..=FRAC_PI_2).contains(&n) {
            return Err(inv("'altitudeAngle' must be in [0, PI/2]"));
        }
        props.altitude_angle = Some(n);
    }
    if let Some(v) = o.get("azimuthAngle") {
        let n = parse_finite_f64(v, "azimuthAngle")?;
        if !(0.0..=TAU).contains(&n) {
            return Err(inv("'azimuthAngle' must be in [0, 2*PI]"));
        }
        props.azimuth_angle = Some(n);
    }
    Ok(props)
}

// ---------------------------------------------------------------------------
// UAX #29 single extended grapheme cluster check (zero external deps)
// ---------------------------------------------------------------------------

const EXT_PICT_RANGES: &[(u32, u32)] = &[
    (0x00A9, 0x00A9),
    (0x00AE, 0x00AE),
    (0x203C, 0x203C),
    (0x2049, 0x2049),
    (0x2122, 0x2122),
    (0x2139, 0x2139),
    (0x2194, 0x2199),
    (0x21A9, 0x21AA),
    (0x231A, 0x231B),
    (0x2328, 0x2328),
    (0x23CF, 0x23CF),
    (0x23E9, 0x23F3),
    (0x23F8, 0x23FA),
    (0x24C2, 0x24C2),
    (0x25AA, 0x25AB),
    (0x25B6, 0x25B6),
    (0x25C0, 0x25C0),
    (0x25FB, 0x25FE),
    (0x2600, 0x27BF),
    (0x2934, 0x2935),
    (0x2B05, 0x2B07),
    (0x2B1B, 0x2B1C),
    (0x2B50, 0x2B50),
    (0x2B55, 0x2B55),
    (0x3030, 0x3030),
    (0x303D, 0x303D),
    (0x3297, 0x3297),
    (0x3299, 0x3299),
    (0x1F000, 0x1FAFF),
];

const EXTEND_MARK_RANGES: &[(u32, u32)] = &[
    (0x0300, 0x036F),
    (0x0483, 0x0489),
    (0x0591, 0x05BD),
    (0x05BF, 0x05BF),
    (0x05C1, 0x05C2),
    (0x05C4, 0x05C5),
    (0x05C7, 0x05C7),
    (0x0610, 0x061A),
    (0x064B, 0x065F),
    (0x0670, 0x0670),
    (0x06D6, 0x06DC),
    (0x06DF, 0x06E4),
    (0x06E7, 0x06E8),
    (0x06EA, 0x06ED),
    (0x0730, 0x074A),
    (0x0900, 0x0903),
    (0x093A, 0x094F),
    (0x0951, 0x0957),
    (0x0962, 0x0963),
    (0x0981, 0x0983),
    (0x09BC, 0x09BC),
    (0x09BE, 0x09CD),
    (0x09D7, 0x09D7),
    (0x09E2, 0x09E3),
    (0x0A01, 0x0A03),
    (0x0A3C, 0x0A3C),
    (0x0A3E, 0x0A4D),
    (0x0A81, 0x0A83),
    (0x0ABC, 0x0ABC),
    (0x0ABE, 0x0ACD),
    (0x0B01, 0x0B03),
    (0x0B3C, 0x0B3C),
    (0x0B3E, 0x0B4D),
    (0x0B82, 0x0B82),
    (0x0BBE, 0x0BD7),
    (0x0C00, 0x0C04),
    (0x0C3E, 0x0C56),
    (0x0C81, 0x0C83),
    (0x0CBE, 0x0CD6),
    (0x0D00, 0x0D03),
    (0x0D3B, 0x0D4D),
    (0x0D57, 0x0D57),
    (0x0D81, 0x0D83),
    (0x0DCA, 0x0DDF),
    (0x0E31, 0x0E31),
    (0x0E33, 0x0E3A),
    (0x0E47, 0x0E4E),
    (0x0EB1, 0x0EB1),
    (0x0EB3, 0x0EBC),
    (0x0EC8, 0x0ECE),
    (0x0F18, 0x0F19),
    (0x0F35, 0x0F35),
    (0x0F37, 0x0F37),
    (0x0F39, 0x0F39),
    (0x0F3E, 0x0F3F),
    (0x0F71, 0x0F84),
    (0x0F86, 0x0F87),
    (0x0F8D, 0x0FBC),
    (0x1AB0, 0x1AFF),
    (0x1DC0, 0x1DFF),
    (0x200C, 0x200C),
    (0x20D0, 0x20FF),
    (0xFE00, 0xFE0F),
    (0xFE20, 0xFE2F),
    (0xFF9E, 0xFF9F),
    (0x1F3FB, 0x1F3FF),
    (0xE0020, 0xE007F),
    (0xE0100, 0xE01EF),
];

fn in_ranges(c: u32, ranges: &[(u32, u32)]) -> bool {
    ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&c))
}

fn is_hangul_lv_or_lvt(c: u32) -> Option<bool> {
    (0xAC00..=0xD7A3)
        .contains(&c)
        .then(|| (c - 0xAC00).is_multiple_of(28))
}

/// Returns `true` iff `s` consists of exactly one Unicode extended grapheme cluster.
fn is_single_grapheme_cluster(s: &str) -> bool {
    let mut it = s.chars();
    let Some(first) = it.next() else {
        return false;
    };
    let rest: Vec<char> = it.collect();
    if rest.is_empty() {
        return true;
    }
    if first == '\r' && rest == ['\n'] {
        return true;
    }
    if first == '\r' || first == '\n' {
        return false;
    }

    let c0 = first as u32;
    let codes: Vec<u32> = std::iter::once(c0)
        .chain(rest.iter().map(|&ch| ch as u32))
        .collect();
    if (0x1F1E6..=0x1F1FF).contains(&c0) {
        return codes.len() >= 2
            && (0x1F1E6..=0x1F1FF).contains(&codes[1])
            && codes[2..].iter().all(|&c| in_ranges(c, EXTEND_MARK_RANGES));
    }

    let in_ext_pict = in_ranges(c0, EXT_PICT_RANGES);
    let (mut after_zwj, mut prev) = (false, c0);
    for &cur in &codes[1..] {
        if after_zwj {
            if in_ext_pict && in_ranges(cur, EXT_PICT_RANGES) {
                after_zwj = false;
                prev = cur;
                continue;
            }
            return false;
        }
        if cur == 0x200D {
            after_zwj = true;
            prev = cur;
            continue;
        }
        if in_ranges(cur, EXTEND_MARK_RANGES) {
            prev = cur;
            continue;
        }
        let is_l = |x| matches!(x, 0x1100..=0x115F | 0xA960..=0xA97C);
        let is_v = |x| matches!(x, 0x1160..=0x11A7 | 0xD7B0..=0xD7C6);
        let is_t = |x| matches!(x, 0x11A8..=0x11FF | 0xD7CB..=0xD7FB);
        let hangul_join = (is_l(prev)
            && (is_l(cur) || is_v(cur) || is_hangul_lv_or_lvt(cur).is_some()))
            || ((is_v(prev) || is_hangul_lv_or_lvt(prev) == Some(true))
                && (is_v(cur) || is_t(cur)))
            || ((is_t(prev) || is_hangul_lv_or_lvt(prev) == Some(false)) && is_t(cur));
        if hangul_join {
            prev = cur;
            continue;
        }
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// Action source / step parser
// ---------------------------------------------------------------------------

fn parse_step(kind: SourceKind, kind_s: &str, raw: &Value) -> Result<ActionStep, BidiError> {
    let o = raw
        .as_object()
        .ok_or_else(|| inv("action must be an object"))?;
    let atype = o
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| inv("action missing string 'type'"))?;
    match (kind, atype) {
        (_, "pause") => Ok(ActionStep::Pause(opt_duration(o)?)),
        (SourceKind::Key, "keyDown" | "keyUp") => {
            let v = o
                .get("value")
                .and_then(Value::as_str)
                .filter(|s| is_single_grapheme_cluster(s))
                .ok_or_else(|| inv("key action 'value' must be 1 Unicode grapheme cluster"))?;
            Ok(if atype == "keyDown" {
                ActionStep::KeyDown(v.to_string())
            } else {
                ActionStep::KeyUp(v.to_string())
            })
        }
        (SourceKind::Pointer(_), "pointerDown") => {
            let b_val = o
                .get("button")
                .ok_or_else(|| inv("pointerDown missing 'button'"))?;
            let button = parse_js_uint(b_val, "button")?.min(u32::MAX as u64) as u32;
            Ok(ActionStep::PointerDown {
                button,
                props: parse_pointer_props(o)?,
            })
        }
        (SourceKind::Pointer(_), "pointerUp") => {
            let b_val = o
                .get("button")
                .ok_or_else(|| inv("pointerUp missing 'button'"))?;
            let button = parse_js_uint(b_val, "button")?.min(u32::MAX as u64) as u32;
            Ok(ActionStep::PointerUp { button })
        }
        (SourceKind::Pointer(_), "pointerMove") => Ok(ActionStep::PointerMove {
            x: req_f64(o, "x")?,
            y: req_f64(o, "y")?,
            duration: opt_duration(o)?,
            origin: parse_origin(o.get("origin"), true)?,
            props: parse_pointer_props(o)?,
        }),
        (SourceKind::Wheel, "scroll") => Ok(ActionStep::WheelScroll {
            x: req_js_int(o, "x")?,
            y: req_js_int(o, "y")?,
            dx: req_js_int(o, "deltaX")?,
            dy: req_js_int(o, "deltaY")?,
            duration: opt_duration(o)?,
            origin: parse_origin(o.get("origin"), false)?,
        }),
        _ => Err(inv(format!(
            "invalid action '{atype}' for source '{kind_s}'"
        ))),
    }
}

pub(super) fn parse_action_sources(val: &Value) -> Result<Vec<ActionSource>, BidiError> {
    let arr = val
        .as_array()
        .ok_or_else(|| inv("'actions' must be an array"))?;
    if arr.len() > MAX_ACTION_SOURCES {
        return Err(inv("too many action sources"));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let o = item
            .as_object()
            .ok_or_else(|| inv("action source must be an object"))?;
        let id = o
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| inv("action source missing string 'id'"))?
            .to_string();
        let kind_s = o
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| inv("action source missing string 'type'"))?;
        let kind = match kind_s {
            "none" => SourceKind::None,
            "key" => SourceKind::Key,
            "pointer" => {
                let mut pt = PointerType::Mouse;
                if let Some(p) = o.get("parameters") {
                    let po = p
                        .as_object()
                        .ok_or_else(|| inv("pointer parameters must be an object"))?;
                    if let Some(pt_val) = po.get("pointerType") {
                        pt = match pt_val.as_str() {
                            Some("mouse") => PointerType::Mouse,
                            Some("pen") => PointerType::Pen,
                            Some("touch") => PointerType::Touch,
                            _ => return Err(inv("invalid pointerType")),
                        };
                    }
                }
                SourceKind::Pointer(pt)
            }
            "wheel" => SourceKind::Wheel,
            other => return Err(inv(format!("unknown action source type: {other}"))),
        };
        let list = o
            .get("actions")
            .and_then(Value::as_array)
            .ok_or_else(|| inv("source missing 'actions' array"))?;
        if list.len() > MAX_ACTION_TICKS {
            return Err(inv("too many action ticks"));
        }
        let steps = list
            .iter()
            .map(|a| parse_step(kind, kind_s, a))
            .collect::<Result<Vec<_>, _>>()?;
        out.push(ActionSource { id, kind, steps });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// W3C WebDriver §15.4.2 PUA key table (\u{E000}..\u{E05D}) & keyboard mapping
// ---------------------------------------------------------------------------

const WD_PUA_KEYS: &[(char, &str, &str, u32, i64, bool)] = &[
    ('\u{E000}', "Unidentified", "", 0, 0, false),
    ('\u{E001}', "Cancel", "", 0, 3, false),
    ('\u{E002}', "Help", "Help", 0, 6, false),
    ('\u{E003}', "Backspace", "Backspace", 0, 8, false),
    ('\u{E004}', "Tab", "Tab", 0, 9, false),
    ('\u{E005}', "Clear", "", 0, 12, false),
    ('\u{E006}', "Enter", "Enter", 0, 13, false),
    ('\u{E007}', "Enter", "NumpadEnter", 1, 13, false),
    ('\u{E008}', "Shift", "ShiftLeft", 1, 16, false),
    ('\u{E009}', "Control", "ControlLeft", 1, 17, false),
    ('\u{E00A}', "Alt", "AltLeft", 1, 18, false),
    ('\u{E00B}', "Pause", "Pause", 0, 19, false),
    ('\u{E00C}', "Escape", "Escape", 0, 27, false),
    ('\u{E00D}', " ", "Space", 0, 32, true),
    ('\u{E00E}', "PageUp", "PageUp", 0, 33, false),
    ('\u{E00F}', "PageDown", "PageDown", 0, 34, false),
    ('\u{E010}', "End", "End", 0, 35, false),
    ('\u{E011}', "Home", "Home", 0, 36, false),
    ('\u{E012}', "ArrowLeft", "ArrowLeft", 0, 37, false),
    ('\u{E013}', "ArrowUp", "ArrowUp", 0, 38, false),
    ('\u{E014}', "ArrowRight", "ArrowRight", 0, 39, false),
    ('\u{E015}', "ArrowDown", "ArrowDown", 0, 40, false),
    ('\u{E016}', "Insert", "Insert", 0, 45, false),
    ('\u{E017}', "Delete", "Delete", 0, 46, false),
    ('\u{E018}', ";", "", 0, 186, true),
    ('\u{E019}', "=", "NumpadEqual", 3, 187, true),
    ('\u{E01A}', "0", "Numpad0", 3, 96, true),
    ('\u{E01B}', "1", "Numpad1", 3, 97, true),
    ('\u{E01C}', "2", "Numpad2", 3, 98, true),
    ('\u{E01D}', "3", "Numpad3", 3, 99, true),
    ('\u{E01E}', "4", "Numpad4", 3, 100, true),
    ('\u{E01F}', "5", "Numpad5", 3, 101, true),
    ('\u{E020}', "6", "Numpad6", 3, 102, true),
    ('\u{E021}', "7", "Numpad7", 3, 103, true),
    ('\u{E022}', "8", "Numpad8", 3, 104, true),
    ('\u{E023}', "9", "Numpad9", 3, 105, true),
    ('\u{E024}', "*", "NumpadMultiply", 3, 106, true),
    ('\u{E025}', "+", "NumpadAdd", 3, 107, true),
    ('\u{E026}', ",", "NumpadComma", 3, 108, true),
    ('\u{E027}', "-", "NumpadSubtract", 3, 109, true),
    ('\u{E028}', ".", "NumpadDecimal", 3, 110, true),
    ('\u{E029}', "/", "NumpadDivide", 3, 111, true),
    ('\u{E031}', "F1", "F1", 0, 112, false),
    ('\u{E032}', "F2", "F2", 0, 113, false),
    ('\u{E033}', "F3", "F3", 0, 114, false),
    ('\u{E034}', "F4", "F4", 0, 115, false),
    ('\u{E035}', "F5", "F5", 0, 116, false),
    ('\u{E036}', "F6", "F6", 0, 117, false),
    ('\u{E037}', "F7", "F7", 0, 118, false),
    ('\u{E038}', "F8", "F8", 0, 119, false),
    ('\u{E039}', "F9", "F9", 0, 120, false),
    ('\u{E03A}', "F10", "F10", 0, 121, false),
    ('\u{E03B}', "F11", "F11", 0, 122, false),
    ('\u{E03C}', "F12", "F12", 0, 123, false),
    ('\u{E03D}', "Meta", "MetaLeft", 1, 91, false),
    ('\u{E040}', "ZenkakuHankaku", "", 0, 229, false),
    ('\u{E050}', "Shift", "ShiftRight", 2, 16, false),
    ('\u{E051}', "Control", "ControlRight", 2, 17, false),
    ('\u{E052}', "Alt", "AltRight", 2, 18, false),
    ('\u{E053}', "Meta", "MetaRight", 2, 93, false),
    ('\u{E054}', "PageUp", "Numpad9", 3, 33, false),
    ('\u{E055}', "PageDown", "Numpad3", 3, 34, false),
    ('\u{E056}', "End", "Numpad1", 3, 35, false),
    ('\u{E057}', "Home", "Numpad7", 3, 36, false),
    ('\u{E058}', "ArrowLeft", "Numpad4", 3, 37, false),
    ('\u{E059}', "ArrowUp", "Numpad8", 3, 38, false),
    ('\u{E05A}', "ArrowRight", "Numpad6", 3, 39, false),
    ('\u{E05B}', "ArrowDown", "Numpad2", 3, 40, false),
    ('\u{E05C}', "Insert", "Numpad0", 3, 45, false),
    ('\u{E05D}', "Delete", "NumpadDecimal", 3, 46, false),
];

fn mk_key(key: String, code: String, location: u32, vk: i64, printable: bool) -> MappedKey {
    MappedKey {
        key,
        code,
        location,
        vk,
        printable,
    }
}

fn apply_us_shift(ch: char) -> char {
    match ch {
        'a'..='z' => ch.to_ascii_uppercase(),
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        '`' => '~',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        other => other,
    }
}

pub(super) fn map_webdriver_key(raw: &str, shift_held: bool) -> MappedKey {
    let mut chars = raw.chars();
    let Some(first) = chars.next() else {
        return mk_key(String::new(), String::new(), 0, 0, false);
    };
    if chars.next().is_some() {
        return mk_key(raw.to_string(), String::new(), 0, 0, true);
    }
    if let Some(&(_, k, c, loc, vk, p)) = WD_PUA_KEYS.iter().find(|&&(u, ..)| u == first) {
        return mk_key(k.into(), c.into(), loc, vk, p);
    }
    let ch = if shift_held {
        apply_us_shift(first)
    } else {
        first
    };
    match ch {
        '\r' | '\n' => mk_key("Enter".into(), "Enter".into(), 0, 13, false),
        '\t' => mk_key("Tab".into(), "Tab".into(), 0, 9, false),
        ' ' => mk_key(" ".into(), "Space".into(), 0, 32, true),
        'a'..='z' => {
            let up = ch.to_ascii_uppercase();
            mk_key(ch.to_string(), format!("Key{up}"), 0, up as i64, true)
        }
        'A'..='Z' => mk_key(ch.to_string(), format!("Key{ch}"), 0, ch as i64, true),
        '0'..='9' => mk_key(ch.to_string(), format!("Digit{ch}"), 0, ch as i64, true),
        _ => {
            let (code, vk) = match ch {
                '!' => ("Digit1", 49),
                '@' => ("Digit2", 50),
                '#' => ("Digit3", 51),
                '$' => ("Digit4", 52),
                '%' => ("Digit5", 53),
                '^' => ("Digit6", 54),
                '&' => ("Digit7", 55),
                '*' => ("Digit8", 56),
                '(' => ("Digit9", 57),
                ')' => ("Digit0", 48),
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
            mk_key(ch.to_string(), code.into(), 0, vk, !ch.is_control())
        }
    }
}

pub(super) fn modifiers_mask(pressed_keys: &[String]) -> i64 {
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

pub(super) fn buttons_mask(pressed_buttons: &[u32]) -> u64 {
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

// ---------------------------------------------------------------------------
// Host file upload validation & reading for `input.setFiles`
// ---------------------------------------------------------------------------

enum ResolvedHostFile {
    Existing(PathBuf),
    SyntheticEmpty,
}

fn check_host_file_allowed(path: &Path) -> Result<ResolvedHostFile, BidiError> {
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
    let in_allowed_root = allow_all || allowed_roots.iter().any(|r| norm.starts_with(r));
    let is_bare_filename =
        !raw_s.contains('/') && !raw_s.contains('\\') && raw_s != "." && raw_s != "..";

    match std::fs::canonicalize(path) {
        Ok(canon) => {
            if !allow_all && !allowed_roots.iter().any(|r| canon.starts_with(r)) {
                return Err(BidiError::unable_to_set_file_input(format!(
                    "resolved path outside allowed upload root: {raw_s}"
                )));
            }
            let meta = std::fs::metadata(&canon).map_err(|e| {
                BidiError::unable_to_set_file_input(format!("cannot stat {raw_s}: {e}"))
            })?;
            if !meta.is_file() {
                return Err(BidiError::unable_to_set_file_input(format!(
                    "path is not a regular file: {raw_s}"
                )));
            }
            Ok(ResolvedHostFile::Existing(canon))
        }
        Err(e) if e.kind() == ErrorKind::NotFound && (in_allowed_root || is_bare_filename) => {
            Ok(ResolvedHostFile::SyntheticEmpty)
        }
        Err(_) if !in_allowed_root => Err(BidiError::unable_to_set_file_input(format!(
            "file path outside allowed upload root: {raw_s}"
        ))),
        Err(e) => Err(BidiError::unable_to_set_file_input(format!(
            "cannot access {raw_s}: {e}"
        ))),
    }
}

pub(super) fn read_file_specs(paths: Vec<String>) -> Result<Vec<Value>, BidiError> {
    let mut total = 0u64;
    let mut specs = Vec::with_capacity(paths.len());
    for raw_path in &paths {
        let path = Path::new(raw_path);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string();
        let mime = diting::mime::from_path_opt(path).unwrap_or("");
        match check_host_file_allowed(path)? {
            ResolvedHostFile::SyntheticEmpty => {
                specs.push(json!({
                    "path": raw_path,
                    "name": name,
                    "content_base64": "",
                    "last_modified": Value::Null,
                    "mime": mime,
                }));
            }
            ResolvedHostFile::Existing(canon) => {
                let file = std::fs::File::open(&canon).map_err(|e| {
                    BidiError::unable_to_set_file_input(format!("read {raw_path}: {e}"))
                })?;
                let meta = file.metadata().map_err(|e| {
                    BidiError::unable_to_set_file_input(format!("stat {raw_path}: {e}"))
                })?;
                let rem = MAX_FILE_INPUT_BYTES.saturating_sub(total);
                if !meta.is_file() || meta.len() > rem {
                    return Err(BidiError::unable_to_set_file_input(
                        "file unreadable or too large",
                    ));
                }
                let mut bytes = Vec::new();
                file.take(rem.saturating_add(1))
                    .read_to_end(&mut bytes)
                    .map_err(|e| {
                        BidiError::unable_to_set_file_input(format!("read {raw_path}: {e}"))
                    })?;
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
                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                specs.push(json!({
                    "path": raw_path,
                    "name": name,
                    "content_base64": b64,
                    "last_modified": last_modified,
                    "mime": mime,
                }));
            }
        }
    }
    Ok(specs)
}

pub(super) struct TouchBatchItem {
    pub(super) pointer_id: i64,
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) init: Value,
}

pub(super) fn build_touch_batch_js(
    frame_id: Option<&str>,
    phase: &str,
    items: &[TouchBatchItem],
    modifiers: i64,
) -> String {
    let fid_lit = js_opt_str(frame_id);
    let arr: Vec<Value> = items
        .iter()
        .map(|it| json!({"id": it.pointer_id, "x": it.x, "y": it.y, "init": it.init}))
        .collect();
    let arr_lit = serde_json::to_string(&arr).unwrap_or_else(|_| "[]".into());
    let (alt, ctrl, meta, shift) = (
        (modifiers & 1) != 0,
        (modifiers & 2) != 0,
        (modifiers & 4) != 0,
        (modifiers & 8) != 0,
    );
    format!(
        "(function(){{var __fid={fid_lit};{JS_FRAME_AND_HIT_HELPERS}\
         var reg=(__c&&(__c.__bidiTouches||(__c.__bidiTouches=Object.create(null))))||Object.create(null);\
         var PC=__tWin.PointerEvent||PointerEvent,TC=__tWin.Touch||Touch,TEC=__tWin.TouchEvent||TouchEvent;\
         var items={arr_lit},phase='{phase}',changed=[],targets=[];\
         function addTgt(t){{if(t&&targets.indexOf(t)===-1)targets.push(t);}}\
         function mkT(st){{return new TC({{identifier:st.id,target:st.target,clientX:st.x,clientY:st.y,\
           pageX:st.x+(__tWin.scrollX||0),pageY:st.y+(__tWin.scrollY||0),screenX:st.x,screenY:st.y,\
           radiusX:st.rx,radiusY:st.ry,rotationAngle:st.rot,force:st.f}});}}\
         for(var i=0;i<items.length;i++){{\
           var it=items[i],k=String(it.id),ini=it.init;\
           if(phase==='down'){{\
             var tgt=__hitEl(it.x,it.y),st={{id:it.id,target:tgt,x:it.x,y:it.y,rx:(ini.width||1)/2,ry:(ini.height||1)/2,rot:ini.twist||0,f:ini.pressure||0.5}};\
             reg[k]=st;changed.push(st);addTgt(tgt);\
             var bo=Object.assign({{}},ini,{{button:-1,buttons:0,pressure:0}});\
             tgt.dispatchEvent(__mk(new PC('pointerover',Object.assign({{bubbles:true,cancelable:true,composed:true,view:__tWin}},bo))));\
             tgt.dispatchEvent(__mk(new PC('pointerenter',Object.assign({{bubbles:false,cancelable:false,composed:false,view:__tWin}},bo))));\
             tgt.dispatchEvent(__mk(new PC('pointerdown',Object.assign({{bubbles:true,cancelable:true,composed:true,view:__tWin}},ini))));\
           }}else if(phase==='move'){{\
             var st2=reg[k],tgt2=(st2&&st2.target)||__hitEl(it.x,it.y);\
             if(st2){{st2.x=it.x;st2.y=it.y;st2.rx=(ini.width||1)/2;st2.ry=(ini.height||1)/2;st2.rot=ini.twist||0;st2.f=ini.pressure||0.5;}}\
             else{{st2={{id:it.id,target:tgt2,x:it.x,y:it.y,rx:(ini.width||1)/2,ry:(ini.height||1)/2,rot:ini.twist||0,f:ini.pressure||0.5}};reg[k]=st2;}}\
             changed.push(st2);addTgt(tgt2);\
             tgt2.dispatchEvent(__mk(new PC('pointermove',Object.assign({{bubbles:true,cancelable:true,composed:true,view:__tWin}},ini))));\
           }}else if(phase==='up'){{\
             var st3=reg[k];delete reg[k];var tgt3=(st3&&st3.target)||__hitEl(it.x,it.y);\
             var fin=st3||{{id:it.id,target:tgt3,x:it.x,y:it.y,rx:0.5,ry:0.5,rot:0,f:0}};\
             fin.x=it.x;fin.y=it.y;fin.f=0;changed.push(fin);addTgt(tgt3);\
             var bo2=Object.assign({{}},ini,{{button:-1,buttons:0,pressure:0}});\
             tgt3.dispatchEvent(__mk(new PC('pointerup',Object.assign({{bubbles:true,cancelable:true,composed:true,view:__tWin}},ini))));\
             tgt3.dispatchEvent(__mk(new PC('pointerout',Object.assign({{bubbles:true,cancelable:true,composed:true,view:__tWin}},bo2))));\
             tgt3.dispatchEvent(__mk(new PC('pointerleave',Object.assign({{bubbles:false,cancelable:false,composed:false,view:__tWin}},bo2))));\
           }}\
         }}\
         if(typeof TC==='function'&&typeof TEC==='function'&&changed.length>0){{\
           var activeObjs=[],changedObjs=[],rks=Object.keys(reg);\
           for(var ri=0;ri<rks.length;ri++)activeObjs.push(mkT(reg[rks[ri]]));\
           for(var ci=0;ci<changed.length;ci++)changedObjs.push(mkT(changed[ci]));\
           var tName=phase==='down'?'touchstart':(phase==='move'?'touchmove':'touchend');\
           for(var ti=0;ti<targets.length;ti++){{\
             var tt=targets[ti],tTouches=[];\
             for(var ai=0;ai<activeObjs.length;ai++)if(activeObjs[ai].target===tt)tTouches.push(activeObjs[ai]);\
             try{{tt.dispatchEvent(__mk(new TEC(tName,{{bubbles:true,cancelable:true,composed:true,view:__tWin,\
               touches:activeObjs,targetTouches:tTouches,changedTouches:changedObjs,\
               altKey:{alt},ctrlKey:{ctrl},metaKey:{meta},shiftKey:{shift}}})));}}catch(_){{}}\
           }}\
         }}return true;}})()"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grapheme_cluster_validation_matches_wpt() {
        for ok in [
            "a",
            "\u{1F604}",
            "\u{0BA8}\u{0BBF}",
            "\u{1100}\u{1161}\u{11A8}",
            "\u{2764}\u{FE0F}",
            "\u{0E01}\u{0E33}",
            "\u{1F937}\u{1F3FD}\u{200D}\u{2640}\u{FE0F}",
        ] {
            assert!(is_single_grapheme_cluster(ok), "expected valid: {ok:?}");
        }
        for bad in [
            "",
            "fa",
            "\u{1F604}a",
            "\u{0BA8}\u{0BBF}a",
            "\u{1100}\u{1161}\u{11A8}a",
            "\u{2764}\u{FE0F}a",
            "\u{1F604}\u{1F60D}",
        ] {
            assert!(
                !is_single_grapheme_cluster(bad),
                "expected invalid: {bad:?}"
            );
        }
    }

    #[test]
    fn pointer_and_wheel_validation_rejects_null_and_out_of_range() {
        assert!(
            parse_action_sources(
                &json!([{"type":"none","id":"n","actions":[{"type":"pause","duration":null}]}])
            )
            .is_err()
        );
        assert!(
            parse_action_sources(&json!([{"type":"pointer","id":"p","actions":[{"type":"pointerMove","x":0,"y":0,"origin":null}]}])).is_err()
        );
        assert!(
            parse_action_sources(&json!([{"type":"pointer","id":"p","actions":[{"type":"pointerMove","x":0,"y":0,"width":0,"height":0}]}])).is_ok()
        );
        assert!(
            parse_action_sources(&json!([{"type":"pointer","id":"p","actions":[{"type":"pointerDown","button":0,"width":0.1}]}])).is_err()
        );
        assert!(
            parse_action_sources(&json!([{"type":"pointer","id":"p","actions":[{"type":"pointerDown","button":0,"twist":360}]}])).is_err()
        );
        assert!(
            parse_action_sources(&json!([{"type":"wheel","id":"w","actions":[{"type":"scroll","x":0.1,"y":0,"deltaX":0,"deltaY":0}]}])).is_err()
        );
        assert!(
            parse_action_sources(&json!([{"type":"wheel","id":"w","actions":[{"type":"scroll","x":9007199254740992_i64,"y":0,"deltaX":0,"deltaY":0}]}])).is_err()
        );
        assert!(
            parse_action_sources(&json!([{"type":"wheel","id":"w","actions":[{"type":"scroll","x":0,"y":0,"deltaX":0,"deltaY":0,"origin":null}]}])).is_err()
        );
    }

    #[test]
    fn pua_key_locations_and_shifted_symbols() {
        assert_eq!(map_webdriver_key("\u{E025}", false).location, 3);
        assert_eq!(map_webdriver_key("\u{E008}", false).location, 1);
        assert_eq!(map_webdriver_key("\u{E050}", false).location, 2);
        assert_eq!(map_webdriver_key("\u{E007}", false).location, 1);
        assert_eq!(map_webdriver_key("\u{E019}", false).code, "NumpadEqual");
        assert_eq!(map_webdriver_key("\u{E001}", false).code, "");
        assert_eq!(map_webdriver_key("\u{E005}", false).code, "");
        assert_eq!(map_webdriver_key("\u{E018}", false).code, "");
        assert_eq!(map_webdriver_key("\u{E040}", false).code, "");
        assert_eq!(map_webdriver_key("@", false).code, "Digit2");
        assert_eq!(map_webdriver_key("b", true).key, "B");
        assert_eq!(map_webdriver_key("b", true).code, "KeyB");
    }
}
