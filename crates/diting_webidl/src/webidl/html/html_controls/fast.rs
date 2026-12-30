//! Fast pure-Rust `HTMLInputElement` value/checked helpers and V8 158
//! `Type::Bool` Fast API for `HTMLInputElement.prototype.checked` getter.

use std::sync::atomic::{AtomicBool, Ordering};
use v8::Local;

use super::super::html_input_sanitize::clear_user_edit;
use super::normalize_valid_input_type_static;
use crate::webidl::core::v8_util::priv_key_bytes;
use crate::webidl::finalize::finalize_window::{SyncCFunction, SyncCFunctionInfo};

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

pub(super) fn try_set_input_value_ascii_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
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
        let len = s.length();
        if len == 0 {
            ""
        } else if !s.is_onebyte() {
            return false;
        } else if len <= small.len() {
            let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut small) else {
                return false;
            };
            a
        } else if len <= med.len() {
            let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut med) else {
                return false;
            };
            a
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
    clear_user_edit_if_present(scope, global, this);
    if any_raw_live_surr() {
        let pk = priv_key_bytes(scope, b"diting#rawLiveVal");
        if this.has_private(scope, pk) == Some(true) {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let _ = this.set_private(scope, pk, undef);
        }
    }
    if changed {
        crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, this, len);
        crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, this, len);
        crate::webidl::dom::dom_wrap_sel::sel_dir_set(scope, this, "none");
    }
    true
}

pub(super) fn try_get_input_value_fast(
    scope: &mut v8::PinScope<'_, '_>,
    nid_opt: Option<i32>,
    no_surr: bool,
) -> Option<String> {
    if !no_surr || any_raw_live_surr() {
        return None;
    }
    let nid_i = nid_opt?;
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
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
                if !raw.bytes().any(|b| b == b'\r' || b == b'\n') {
                    Some(raw.to_string())
                } else {
                    Some(raw.chars().filter(|&c| c != '\r' && c != '\n').collect())
                }
            }
            "checkbox" | "radio" => Some(n.get_attribute("value").unwrap_or("on").to_string()),
            "hidden" | "submit" | "image" | "reset" | "button" => {
                Some(n.get_attribute("value").unwrap_or("").to_string())
            }
            _ => None,
        }
    })
    .flatten()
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
