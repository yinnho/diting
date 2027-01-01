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
pub(crate) fn sel_start_get_eff(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    val_len: u32,
) -> Option<u32> {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
        .filter(|&n| n >= 0)
        && crate::dom_wrapper::with_fast_realm(scope, |st| {
            st.dom_core
                .borrow()
                .is_input_sel_at_end(diting_dom::NodeId::new(nid as u32))
        }) == Some(true)
    {
        return Some(val_len);
    }
    crate::webidl::dom::dom_wrap_sel::sel_start_get(scope, el)
}

#[inline]
pub(crate) fn sel_end_get_eff(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    val_len: u32,
) -> Option<u32> {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
        .filter(|&n| n >= 0)
        && crate::dom_wrapper::with_fast_realm(scope, |st| {
            st.dom_core
                .borrow()
                .is_input_sel_at_end(diting_dom::NodeId::new(nid as u32))
        }) == Some(true)
    {
        return Some(val_len);
    }
    crate::webidl::dom::dom_wrap_sel::sel_end_get(scope, el)
}

#[inline]
pub(crate) fn note_explicit_sel_write(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
        .filter(|&n| n >= 0)
    {
        let _ = crate::dom_wrapper::with_fast_realm(scope, |st| {
            st.dom_core
                .borrow()
                .mark_explicit_sel_node(diting_dom::NodeId::new(nid as u32));
        });
    }
}

#[inline]
pub(crate) fn flush_input_sel_at_end_to_priv(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) {
    let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
        .filter(|&n| n >= 0)
    else {
        return;
    };
    let id = diting_dom::NodeId::new(nid as u32);
    let flushed_len = crate::dom_wrapper::with_fast_realm(scope, |st| {
        let c = st.dom_core.borrow();
        if !c.clear_input_sel_at_end(id) {
            return None;
        }
        c.mark_explicit_sel_node(id);
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        let len = dom
            .with_node(id, |n| {
                let raw = n
                    .live_value()
                    .or_else(|| n.get_attribute("value"))
                    .unwrap_or("");
                raw.encode_utf16().count() as u32
            })
            .unwrap_or(0);
        Some(len)
    })
    .flatten();
    if let Some(len) = flushed_len {
        crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, el, len);
        crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, el, len);
    }
}

#[inline]
pub(crate) fn note_user_edited_el(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0) {
        let _ = crate::dom_wrapper::with_fast_realm(scope, |st| {
            st.dom_core
                .borrow()
                .mark_user_edited_node(diting_dom::NodeId::new(nid as u32));
        });
    }
}

#[inline]
pub(crate) fn node_is_radio_input_match(
    n: &diting_dom::tree::Node,
    require_form_attr: bool,
) -> bool {
    let diting_dom::NodeData::Element { name, attrs, .. } = &n.data else {
        return false;
    };
    if !name.local.as_str().eq_ignore_ascii_case("input") {
        return false;
    }
    let (mut is_radio, mut has_form) = (false, !require_form_attr);
    for a in attrs.iter().filter(|a| a.name.ns.is_empty()) {
        if a.name.local.as_str().eq_ignore_ascii_case("type") {
            is_radio = a.value.trim().eq_ignore_ascii_case("radio");
        } else if require_form_attr && a.name.local.as_str().eq_ignore_ascii_case("form") {
            has_form = true;
        }
    }
    is_radio && has_form
}

#[inline]
pub(crate) fn is_dom_radio_input(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let nid_opt = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
        .filter(|&n| n >= 0);
    let Some(nid) = nid_opt else {
        return true;
    };
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        rv.get(diting_dom::NodeId::new(nid as u32))
            .is_some_and(|n| node_is_radio_input_match(n, false))
    })
    .unwrap_or(true)
}

#[inline]
pub(crate) fn note_input_reset_state(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    mark_checked_clean: bool,
) {
    let nid_opt = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
        .filter(|&n| n >= 0);
    let _ = crate::dom_wrapper::with_fast_realm(scope, |st| {
        let c = st.dom_core.borrow();
        if mark_checked_clean {
            c.has_checked_clean_after_reset.set(true);
        }
        if let Some(nid) = nid_opt {
            let id = diting_dom::NodeId::new(nid as u32);
            c.clear_input_sel_at_end(id);
            c.clear_user_edited_node(id);
        }
    });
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
        if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
            .map(|(n, _)| n)
            .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
            .filter(|&n| n >= 0)
        {
            let _ = crate::dom_wrapper::with_fast_realm(scope, |st| {
                st.dom_core
                    .borrow()
                    .clear_user_edited_node(diting_dom::NodeId::new(nid as u32));
            });
        }
    }
}

#[inline]
fn clear_user_edit_if_present_lazy(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    let pk = priv_key_bytes(scope, b"diting#user_edited");
    if el.has_private(scope, pk) == Some(true) {
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        clear_user_edit(scope, global, el);
        if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
            .map(|(n, _)| n)
            .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
            .filter(|&n| n >= 0)
        {
            let _ = crate::dom_wrapper::with_fast_realm(scope, |st| {
                st.dom_core
                    .borrow()
                    .clear_user_edited_node(diting_dom::NodeId::new(nid as u32));
            });
        }
    }
}

/// Zero-`CallbackScope`, zero-`OWNER`-TLS, zero-`SetPrivate` fast entry for
/// `cb_input_acc` (`op == 3` `set value`, `op == 10` `get checked`, `op == 11`
/// `set checked`) on packed `<input>` elements.
#[inline]
pub(super) fn try_cb_input_acc_zero_tls(
    isolate: &v8::Isolate,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let Ok(op_i) = Local::<v8::Int32>::try_from(args.data()) else {
        return false;
    };
    let op = op_i.value();
    if !matches!(op, 3 | 10 | 11) {
        return false;
    }
    let this = args.this();
    // fast-path: non-packed / proxy / non-element receivers fall back to `cb_input_acc` slow path.
    let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) else {
        return false;
    };
    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 || nid < 0 {
        return false;
    }
    let id = diting_dom::NodeId::new(nid as u32);
    match op {
        3 => {
            if any_raw_live_surr() {
                return false;
            }
            let v = args.get(0);
            let mut small = [0u8; 256];
            let mut med = [0u8; 2048];
            let mut ibuf = [0u8; 16];
            let val_str: &str = if v.is_null() {
                ""
            } else if let Ok(s) = Local::<v8::String>::try_from(v) {
                let len = s.length();
                if len == 0 {
                    ""
                } else if !s.is_onebyte() {
                    return false;
                } else if len <= small.len() {
                    let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut small)
                    else {
                        return false;
                    };
                    a
                } else if len <= med.len() {
                    let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut med)
                    else {
                        return false;
                    };
                    a
                } else {
                    return false;
                }
            } else if let Ok(iv) = Local::<v8::Int32>::try_from(v) {
                crate::dom_core::mutate::fmt_i32_ascii(iv.value(), &mut ibuf)
            } else {
                return false;
            };
            if val_str.bytes().any(|b| b == b'\r' || b == b'\n') {
                return false;
            }
            crate::dom_wrapper::with_fast_dom_core_tree(isolate, |c, dom, h| {
                if c.is_user_edited_node(id) || c.is_explicit_sel_node(id) {
                    return false;
                }
                let Some((changed, same_live)) = dom
                    .with_node(id, |n| {
                        let diting_dom::NodeData::Element { name, .. } = &n.data else {
                            return None;
                        };
                        if name.local.as_str() != "input"
                            || name.ns != diting_dom::diting_html5ever::ns!(html)
                        {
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
                    })
                    .flatten()
                else {
                    return false;
                };
                let len = val_str.len();
                let conn = dom.is_connected(id);
                if !same_live {
                    dom.with_node_mut(id, |n| n.set_live_value(val_str.to_string()));
                }
                dom.note_live_change_for(id);
                if changed {
                    crate::dom_direct::DirectDom(dom).set_selection(nid, len, len);
                    if len > 0 {
                        c.mark_input_sel_at_end(id);
                    } else {
                        c.clear_input_sel_at_end(id);
                    }
                }
                c.bump_mutation_epoch();
                if h.has_layout_observers() {
                    h.invalidate_layout(conn || changed);
                }
                true
            }) == Some(true)
        }
        10 => {
            let res = crate::dom_wrapper::with_fast_dom_core_tree(isolate, |c, dom, _| {
                let (live_chk, attr_chk) = dom
                    .with_node(id, |n| {
                        let diting_dom::NodeData::Element { name, .. } = &n.data else {
                            return None;
                        };
                        if name.local.as_str() != "input"
                            || name.ns != diting_dom::diting_html5ever::ns!(html)
                        {
                            return None;
                        }
                        Some((n.live_checked(), n.get_attribute("checked").is_some()))
                    })
                    .flatten()?;
                if live_chk.is_some() && c.has_checked_clean_after_reset.get() {
                    return None;
                }
                Some(live_chk.unwrap_or(attr_chk))
            })
            .flatten();
            if let Some(b) = res {
                rv.set_bool(b);
                true
            } else {
                false
            }
        }
        11 => {
            let arg0 = args.get(0);
            let checked = if arg0.is_true() {
                true
            } else if arg0.is_false() || arg0.is_null_or_undefined() {
                false
            } else {
                return false;
            };
            crate::dom_wrapper::with_fast_dom_core_tree(isolate, |c, dom, h| {
                let Some((was_some, is_radio)) = dom
                    .with_node(id, |n| {
                        let diting_dom::NodeData::Element { name, .. } = &n.data else {
                            return None;
                        };
                        if name.local.as_str() != "input"
                            || name.ns != diting_dom::diting_html5ever::ns!(html)
                        {
                            return None;
                        }
                        let rad = checked
                            && n.get_attribute("type")
                                .is_some_and(|t| t.eq_ignore_ascii_case("radio"));
                        Some((n.live_checked().is_some(), rad))
                    })
                    .flatten()
                else {
                    return false;
                };
                if is_radio || (was_some && c.has_checked_clean_after_reset.get()) {
                    return false;
                }
                let conn = dom.is_connected(id);
                dom.with_node_mut(id, |n| n.set_live_checked(checked));
                dom.note_live_change_for(id);
                c.bump_mutation_epoch();
                if h.has_layout_observers() {
                    h.invalidate_layout(conn);
                }
                true
            }) == Some(true)
        }
        _ => false,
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
        let had_explicit = c.is_explicit_sel_node(id);
        if changed && !had_explicit {
            if len > 0 {
                c.mark_input_sel_at_end(id);
            } else {
                c.clear_input_sel_at_end(id);
            }
        } else if changed {
            c.clear_input_sel_at_end(id);
        }
        Some((changed, len as u32, had_explicit))
    })
    .flatten();
    let Some((changed, len, had_explicit)) = res else {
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
    if changed && had_explicit {
        let len_v: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, len).into();
        let pk_s = priv_key_bytes(scope, PRIV_SEL_START);
        let pk_e = priv_key_bytes(scope, PRIV_SEL_END);
        let _ = this.set_private(scope, pk_s, len_v);
        let _ = this.set_private(scope, pk_e, len_v);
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
            if let Some((live_chk, attr_chk, any_reset)) =
                crate::dom_wrapper::with_fast_dom_core_tree(isolate, |core, dom, _| {
                    let any_reset = core.has_checked_clean_after_reset.get();
                    let pair = dom
                        .with_node(diting_dom::NodeId::new(nid as u32), |n| {
                            (n.live_checked(), n.get_attribute("checked").is_some())
                        })
                        .unwrap_or((None, false));
                    (pair.0, pair.1, any_reset)
                })
            {
                return match live_chk {
                    None => attr_chk,
                    Some(c) if !any_reset => c,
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
