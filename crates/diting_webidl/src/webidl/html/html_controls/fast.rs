//! Fast pure-Rust `HTMLInputElement` value/checked helpers and V8 158
//! `Type::Bool` Fast API for `HTMLInputElement.prototype.checked` getter.

use std::sync::atomic::{AtomicBool, Ordering};
use v8::Local;

use super::super::html_input_sanitize::clear_user_edit;
use crate::webidl::core::v8_util::{istr, priv_key_bytes};
use crate::webidl::dom::dom_wrap_sel::{PRIV_SEL_DIR, PRIV_SEL_END, PRIV_SEL_START};
use crate::webidl::fetch::blob_form::v8_str;
use crate::webidl::finalize::finalize_window::{SyncCFunction, SyncCFunctionInfo};

#[inline(always)]
const fn tag4(b: &[u8; 4]) -> u32 {
    u32::from_ne_bytes(*b)
}
#[inline(always)]
const fn tag2(b: &[u8; 2]) -> u16 {
    u16::from_ne_bytes(*b)
}
#[inline(always)]
const fn tag8(b: &[u8; 8]) -> u64 {
    u64::from_ne_bytes(*b)
}

/// Exact ASCII case-insensitive `<input type>` normalization via SWAR
/// length-switched word compares. For pure `a..=z` targets, `(x | 0x20) == c`
/// has zero false positives across all `u8` values; `datetime-local` checks
/// `b[8] == b'-'` explicitly so `\r` (`0x0D | 0x20 == 0x2D`) is rejected.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn normalize_valid_input_type_static(raw: &str) -> &'static str {
    const LO4: u32 = 0x2020_2020;
    const LO2: u16 = 0x2020;
    const LO8: u64 = 0x2020_2020_2020_2020;
    let b = raw.as_bytes();
    match b.len() {
        0 => "text",
        3 => match (b[0] | 0x20, b[1] | 0x20, b[2] | 0x20) {
            (b't', b'e', b'l') => "tel",
            (b'u', b'r', b'l') => "url",
            _ => "text",
        },
        4 => match u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) | LO4 {
            x if x == tag4(b"text") => "text",
            x if x == tag4(b"date") => "date",
            x if x == tag4(b"week") => "week",
            x if x == tag4(b"time") => "time",
            x if x == tag4(b"file") => "file",
            _ => "text",
        },
        5 => {
            let w = u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) | LO4;
            match (w, b[4] | 0x20) {
                (x, b'l') if x == tag4(b"emai") => "email",
                (x, b'h') if x == tag4(b"mont") => "month",
                (x, b'e') if x == tag4(b"rang") => "range",
                (x, b'r') if x == tag4(b"colo") => "color",
                (x, b'o') if x == tag4(b"radi") => "radio",
                (x, b'e') if x == tag4(b"imag") => "image",
                (x, b't') if x == tag4(b"rese") => "reset",
                _ => "text",
            }
        }
        6 => {
            let w = u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) | LO4;
            let t = u16::from_ne_bytes([b[4], b[5]]) | LO2;
            match (w, t) {
                (x, y) if x == tag4(b"hidd") && y == tag2(b"en") => "hidden",
                (x, y) if x == tag4(b"sear") && y == tag2(b"ch") => "search",
                (x, y) if x == tag4(b"numb") && y == tag2(b"er") => "number",
                (x, y) if x == tag4(b"subm") && y == tag2(b"it") => "submit",
                (x, y) if x == tag4(b"butt") && y == tag2(b"on") => "button",
                _ => "text",
            }
        }
        8 => match u64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) | LO8 {
            x if x == tag8(b"password") => "password",
            x if x == tag8(b"checkbox") => "checkbox",
            _ => "text",
        },
        14 if b[8] == b'-'
            && (u64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) | LO8)
                == tag8(b"datetime")
            && (b[9] | 0x20) == b'l'
            && (u32::from_ne_bytes([b[10], b[11], b[12], b[13]]) | LO4) == tag4(b"ocal") =>
        {
            "datetime-local"
        }
        _ => "text",
    }
}

static ANY_RAW_LIVE_SURR: AtomicBool = AtomicBool::new(false);

#[inline(always)]
pub(crate) fn any_raw_live_surr() -> bool {
    ANY_RAW_LIVE_SURR.load(Ordering::Relaxed)
}

#[inline(always)]
pub(crate) fn note_raw_live_surr() {
    ANY_RAW_LIVE_SURR.store(true, Ordering::Relaxed);
}

#[inline]
pub(super) fn clear_checked_clean_after_reset_fast(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) {
    let pk = priv_key_bytes(scope, b"diting#checked-clean-after-reset");
    if el.get_private(scope, pk).is_some_and(|v| v.is_true()) {
        let fl = v8::Boolean::new(scope, false);
        let _ = el.set_private(scope, pk, fl.into());
    }
}

#[inline]
pub(super) fn is_checked_clean_after_reset_fast(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let pk = priv_key_bytes(scope, b"diting#checked-clean-after-reset");
    el.get_private(scope, pk).is_some_and(|v| v.is_true())
}

#[inline]
pub(super) fn clear_user_edit_if_present(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    let pk = priv_key_bytes(scope, b"diting#user_edited");
    if el.has_private(scope, pk) == Some(true) {
        clear_user_edit(scope, global, el);
    }
}

#[inline]
fn clear_user_edit_if_present_lazy(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    let pk = priv_key_bytes(scope, b"diting#user_edited");
    if el.has_private(scope, pk) == Some(true) {
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        clear_user_edit(scope, global, el);
    }
}

pub(super) fn try_set_input_value_ascii_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    v: Local<'_, v8::Value>,
) -> bool {
    let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) else {
        return false;
    };
    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 || nid < 0 {
        return false;
    }
    let mut small = [0u8; 256];
    let mut med = [0u8; 2048];
    let val_str: &str = if v.is_null() {
        ""
    } else if let Ok(s) = Local::<v8::String>::try_from(v) {
        let s_ref: &v8::String = &s;
        let len = s_ref.length();
        if len == 0 {
            ""
        } else if !s_ref.is_onebyte() {
            return false;
        } else if len <= small.len() {
            s_ref.write_one_byte_v2(scope, 0, &mut small[..len], v8::WriteFlags::empty());
            if !small[..len].is_ascii() {
                return false;
            }
            // SAFETY: verified ASCII above.
            unsafe { std::str::from_utf8_unchecked(&small[..len]) }
        } else if len <= med.len() {
            s_ref.write_one_byte_v2(scope, 0, &mut med[..len], v8::WriteFlags::empty());
            if !med[..len].is_ascii() {
                return false;
            }
            // SAFETY: verified ASCII above.
            unsafe { std::str::from_utf8_unchecked(&med[..len]) }
        } else {
            return false;
        }
    } else {
        return false;
    };
    if val_str.bytes().any(|b| b == b'\r' || b == b'\n') {
        return false;
    }
    let res = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, h| {
        let id = diting_dom::NodeId::new(nid as u32);
        let (changed, same_live) = dom.with_node(id, |n| {
            let diting_dom::NodeData::Element { name, .. } = &n.data else {
                return None;
            };
            if name.local.as_str() != "input" {
                return None;
            }
            let raw_ty = n.get_attribute_ns("", "type").unwrap_or("");
            if !matches!(
                normalize_valid_input_type_static(raw_ty),
                "text" | "search" | "tel" | "password"
            ) {
                return None;
            }
            let live = n.live_value();
            let prev = live.or_else(|| n.get_attribute("value")).unwrap_or("");
            let ch = prev.bytes().any(|b| b == b'\r' || b == b'\n') || prev != val_str;
            Some((ch, live == Some(val_str)))
        })??;
        let len = val_str.len();
        let conn = dom.is_connected(id);
        if !same_live {
            dom.with_node_mut(id, |n| n.set_live_value(val_str.to_string()));
        }
        dom.note_live_change_for(id);
        if changed {
            crate::dom_direct::DirectDom(dom).set_selection(nid, len, len);
        }
        c.bump_mutation_epoch();
        if h.has_layout_observers() {
            h.invalidate_layout(conn || changed);
        }
        Some((changed, len as u32))
    })
    .flatten();
    let Some((changed, len)) = res else {
        return false;
    };
    clear_user_edit_if_present_lazy(scope, this);
    if any_raw_live_surr() {
        let pk = priv_key_bytes(scope, b"diting#rawLiveVal");
        if this.has_private(scope, pk) == Some(true) {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let _ = this.set_private(scope, pk, undef);
        }
    }
    if changed {
        let len_v: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, len).into();
        let pk_s = priv_key_bytes(scope, PRIV_SEL_START);
        let pk_e = priv_key_bytes(scope, PRIV_SEL_END);
        let _ = this.set_private(scope, pk_s, len_v);
        let _ = this.set_private(scope, pk_e, len_v);
        // All `PRIV_SEL_DIR` readers treat absent as `"none"`; skip SetPrivate
        // and string lookup unless a non-default direction was previously set.
        let pk_d = priv_key_bytes(scope, PRIV_SEL_DIR);
        if this.has_private(scope, pk_d) == Some(true) {
            let none_v: Local<v8::Value> = istr(scope, b"none").into();
            let _ = this.set_private(scope, pk_d, none_v);
        }
    }
    true
}

// Stack-only short-lived return value avoiding heap allocation on hot `<input>.value` reads.
#[allow(clippy::large_enum_variant)]
enum SmallInputVal {
    Empty,
    On,
    Inline([u8; 256], u16),
    Heap(String),
}

impl SmallInputVal {
    #[inline]
    fn from_clean_str(s: &str) -> Self {
        let b = s.as_bytes();
        if b.is_empty() {
            Self::Empty
        } else if b == b"on" {
            Self::On
        } else if b.len() <= 256 {
            let mut buf = [0u8; 256];
            buf[..b.len()].copy_from_slice(b);
            Self::Inline(buf, b.len() as u16)
        } else {
            Self::Heap(s.to_string())
        }
    }

    #[inline]
    fn from_strip_crlf(s: &str) -> Self {
        if !s.bytes().any(|b| b == b'\r' || b == b'\n') {
            return Self::from_clean_str(s);
        }
        if s.len() <= 256 {
            let mut buf = [0u8; 256];
            let mut n = 0usize;
            for &b in s.as_bytes() {
                if b != b'\r' && b != b'\n' {
                    buf[n] = b;
                    n += 1;
                }
            }
            if n == 0 {
                Self::Empty
            } else {
                Self::Inline(buf, n as u16)
            }
        } else {
            Self::Heap(s.chars().filter(|&c| c != '\r' && c != '\n').collect())
        }
    }
}

pub(super) fn try_get_input_value_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid_opt: Option<i32>,
    no_surr: bool,
) -> Option<Local<'s, v8::String>> {
    if !no_surr || any_raw_live_surr() {
        return None;
    }
    let nid_i = nid_opt?;
    let val = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let n = rv.get(diting_dom::NodeId::new(nid_i as u32))?;
        let diting_dom::NodeData::Element { name, .. } = &n.data else {
            return None;
        };
        if name.local.as_str() != "input" {
            return None;
        }
        let ty = normalize_valid_input_type_static(n.get_attribute_ns("", "type").unwrap_or(""));
        match ty {
            "text" | "search" | "tel" | "password" => {
                let raw = n
                    .live_value()
                    .or_else(|| n.get_attribute("value"))
                    .unwrap_or("");
                Some(SmallInputVal::from_strip_crlf(raw))
            }
            "checkbox" | "radio" => Some(SmallInputVal::from_clean_str(
                n.get_attribute("value").unwrap_or("on"),
            )),
            "hidden" | "submit" | "image" | "reset" | "button" => Some(
                SmallInputVal::from_clean_str(n.get_attribute("value").unwrap_or("")),
            ),
            _ => None,
        }
    })
    .flatten()?;
    Some(match &val {
        SmallInputVal::Empty => v8::String::empty(scope),
        SmallInputVal::On => istr(scope, b"on"),
        SmallInputVal::Inline(buf, len) => {
            // SAFETY: copied from valid UTF-8 `&str` (with only ASCII `\r`/`\n` stripped).
            let s = unsafe { std::str::from_utf8_unchecked(&buf[..usize::from(*len)]) };
            v8_str(scope, s)
        }
        SmallInputVal::Heap(s) => v8_str(scope, s),
    })
}

pub(super) fn try_set_input_checked_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    nid_i: i32,
    checked: bool,
) -> bool {
    let Some((was_some, is_radio)) =
        crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, h| {
            let id = diting_dom::NodeId::new(nid_i as u32);
            let (was_some, is_radio) = dom
                .with_node(id, |n| {
                    let rad = checked
                        && n.get_attribute("type")
                            .is_some_and(|t| t.eq_ignore_ascii_case("radio"));
                    (n.live_checked().is_some(), rad)
                })
                .unwrap_or((false, false));
            let conn = dom.is_connected(id);
            dom.with_node_mut(id, |n| n.set_live_checked(checked));
            dom.note_live_change_for(id);
            c.bump_mutation_epoch();
            if h.has_layout_observers() {
                h.invalidate_layout(conn);
            }
            (was_some, is_radio)
        })
    else {
        return false;
    };
    if was_some {
        clear_checked_clean_after_reset_fast(scope, this);
    }
    if is_radio {
        let this_local = Local::new(scope, this);
        for m in super::super::form_validation::radio_group_members(scope, this_local) {
            if !m.strict_equals(this.into()) {
                clear_checked_clean_after_reset_fast(scope, m);
                if let Some(mnid) = crate::dom_wrapper::dom_node_nid(scope, m) {
                    crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                        d.set_live_checked(mnid, false)
                    });
                }
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// V8 158 `Type::Bool` Fast API for `HTMLInputElement.prototype.checked` getter
// CRITICAL V8 158 INVARIANT: ZERO user JS on EVERY path (including slow)!
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_input_checked_get_slow(
    recv: Local<v8::Object>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> bool {
    v8::callback_scope!(unsafe scope, opts);
    let Some(nid_i) = crate::dom_wrapper::dom_node_nid(scope, recv).filter(|&n| n >= 0) else {
        return false;
    };
    let Some((live_chk, attr_chk)) = crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
        let rv = d.0.read_view();
        rv.get(diting_dom::NodeId::new(nid_i as u32))
            .map_or((None, false), |n| {
                (n.live_checked(), n.get_attribute("checked").is_some())
            })
    }) else {
        return false;
    };
    match live_chk {
        Some(c) if !is_checked_clean_after_reset_fast(scope, recv) => c,
        _ => attr_chk,
    }
}

unsafe extern "C" fn fast_input_checked_get(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> bool {
    diting_runtime::op_reg::guard_v8_boundary(false, || {
        let opts = unsafe { &*options };
        if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(recv)
            && (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0
            && nid >= 0
        {
            // SAFETY: `opts` belongs to the currently entered isolate on this thread.
            let isolate = unsafe { opts.isolate_unchecked() };
            if let Some((live_chk, attr_chk)) =
                crate::dom_wrapper::with_fast_dom_core_tree(isolate, |_, dom, _| {
                    dom.with_node(diting_dom::NodeId::new(nid as u32), |n| {
                        (n.live_checked(), n.get_attribute("checked").is_some())
                    })
                    .unwrap_or((None, false))
                })
            {
                return match live_chk {
                    None => attr_chk,
                    Some(c) => {
                        v8::callback_scope!(unsafe scope, opts);
                        if is_checked_clean_after_reset_fast(scope, recv) {
                            attr_chk
                        } else {
                            c
                        }
                    }
                };
            }
        }
        fast_input_checked_get_slow(recv, opts)
    })
}

static FAST_INPUT_CHECKED_GET_INFO: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Bool.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_INPUT_CHECKED_GET: SyncCFunction = SyncCFunction::new(
    fast_input_checked_get as *const std::ffi::c_void,
    &FAST_INPUT_CHECKED_GET_INFO,
);

#[cfg(test)]
mod tests {
    use super::normalize_valid_input_type_static;

    fn reference_normalize(raw: &str) -> &'static str {
        match raw.to_ascii_lowercase().as_str() {
            "hidden" => "hidden",
            "text" => "text",
            "search" => "search",
            "tel" => "tel",
            "url" => "url",
            "email" => "email",
            "password" => "password",
            "date" => "date",
            "month" => "month",
            "week" => "week",
            "time" => "time",
            "datetime-local" => "datetime-local",
            "number" => "number",
            "range" => "range",
            "color" => "color",
            "checkbox" => "checkbox",
            "radio" => "radio",
            "file" => "file",
            "submit" => "submit",
            "image" => "image",
            "reset" => "reset",
            "button" => "button",
            _ => "text",
        }
    }

    #[test]
    fn wave21c_normalize_input_type_exhaustive_parity() {
        let valid = [
            "hidden",
            "text",
            "search",
            "tel",
            "url",
            "email",
            "password",
            "date",
            "month",
            "week",
            "time",
            "datetime-local",
            "number",
            "range",
            "color",
            "checkbox",
            "radio",
            "file",
            "submit",
            "image",
            "reset",
            "button",
        ];
        for t in valid {
            assert_eq!(normalize_valid_input_type_static(t), t);
            let up = t.to_ascii_uppercase();
            assert_eq!(normalize_valid_input_type_static(&up), t);
            let mixed: String = t
                .chars()
                .enumerate()
                .map(|(i, c)| {
                    if i % 2 == 0 {
                        c.to_ascii_uppercase()
                    } else {
                        c
                    }
                })
                .collect();
            assert_eq!(normalize_valid_input_type_static(&mixed), t);
        }
        let invalid = [
            "",
            " ",
            "text ",
            " text",
            "datetime\rlocal",
            "datetime_local",
            "datetime-local!",
            "datetime-loca",
            "CHECKBOZ",
            "radio1",
            "t3l",
            "ur1",
            "hidden0",
            "butt\0n",
            "тест",
            "checkboxcheckbox",
        ];
        for s in invalid {
            assert_eq!(
                normalize_valid_input_type_static(s),
                reference_normalize(s),
                "mismatch for {s:?}"
            );
        }
    }
}
