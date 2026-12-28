//! Phase 9A DOM/CSS live-state hooks:
//! - `:user-valid` / `:user-invalid` user-interacted bit tracking on
//!   `input`/`change`/`blur`/`requestSubmit`/`submit`/`reset`.
//! - `<dialog>:modal` disconnect clearing on `Node.prototype.removeChild`.
//! - `HTMLLinkElement.disabled` HTML spec "explicitly enabled" flag &
//!   `cloneNode` isolation (wired alongside `cssom_sheets_d1h.rs`).

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_bool, idx_fn, idx_obj, idx_str, idx_u32, istr, priv_get_obj,
    priv_set, prop_bool, prop_f64, prop_fn, prop_obj, prop_str, prop_str_lossy, prop_u32,
    read_slot_arr, set_prop_bool, webidl_cb, wrap_proto_method,
};
use v8::Local;

use super::cssom_sheets::call_dom_state_op;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::window::tail_dom_canvas::{alloc_patch_slot, read_patch_slot};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_form_request_submit_hook, cb_form_reset_hook, cb_ffv_map_set, cb_win_scroll_hook,
);

fn is_form_control_el(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let tag = get_prop(scope, el, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(tag.as_str(), "input" | "textarea" | "select") {
        return true;
    }
    // Form-associated custom element
    prop_bool(scope, el, "_internalsAttached")
}

fn set_user_interacted_el(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    interacted: bool,
) {
    let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) else {
        return;
    };
    if nid >= 0
        && crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            h.0.is_user_interacted(diting_dom::NodeId::new(nid as u32)) == interacted
        }) == Some(true)
    {
        return;
    }
    crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
        d.set_user_interacted(nid, interacted)
    });
}

/// Pure-Rust classification for packed native elements during `input`/`change`:
/// returns `Some((is_form_control, is_immediate_input))` or `None` to fall back.
fn classify_form_control_fast(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<(bool, bool)> {
    let (nid, brand) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)?;
    if nid < 0 {
        return None;
    }
    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
        return Some((false, false));
    }
    let tag_res = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let node = rv.get(diting_dom::NodeId::new(nid as u32))?;
        let diting_dom::NodeData::Element { name, attrs, .. } = &node.data else {
            return Some((0u8, false));
        };
        let loc = name.local.as_str();
        if loc.eq_ignore_ascii_case("select") {
            Some((1u8, true))
        } else if loc.eq_ignore_ascii_case("textarea") {
            Some((1u8, false))
        } else if loc.eq_ignore_ascii_case("input") {
            let t = attrs
                .iter()
                .find(|a| a.name.ns.is_empty() && a.name.local.as_str() == "type")
                .map(|a| a.value.as_str())
                .unwrap_or("text");
            let imm = t.eq_ignore_ascii_case("checkbox")
                || t.eq_ignore_ascii_case("radio")
                || t.eq_ignore_ascii_case("file")
                || t.eq_ignore_ascii_case("color")
                || t.eq_ignore_ascii_case("range");
            Some((1u8, imm))
        } else if loc.contains('-') {
            Some((2u8, false))
        } else {
            Some((0u8, false))
        }
    })?;
    match tag_res? {
        (0, _) => Some((false, false)),
        (1, imm) => Some((true, imm)),
        _ => Some((prop_bool(scope, el, "_internalsAttached"), false)),
    }
}

fn set_form_controls_interacted(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    form: Local<'_, v8::Object>,
    interacted: bool,
) {
    let Some(els) = prop_obj(scope, form, "elements") else {
        return;
    };
    let len = prop_u32(scope, els, "length").unwrap_or(0);
    let fl = v8::Boolean::new(scope, false);
    for i in 0..len {
        let Some(ctrl) = idx_obj(scope, els, i) else {
            continue;
        };
        if is_form_control_el(scope, ctrl) {
            if !interacted {
                set_prop(scope, ctrl, "_ditingPendingUserInteract", fl.into());
            }
            set_user_interacted_el(scope, global, ctrl, interacted);
        }
    }
}

/// Called from `native::event_target_dispatch::dispatch_direct` BEFORE the
/// event runs so `:user-valid`/`:user-invalid` reflect live interactions.
pub(crate) fn on_dispatch_event_pre(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    etype: &str,
) {
    match etype {
        "input" => {
            if let Some((is_ctrl, immediate)) = classify_form_control_fast(scope, target) {
                if !is_ctrl {
                    return;
                }
                if immediate {
                    set_user_interacted_el(scope, global, target, true);
                } else {
                    let pk = istr(scope, b"_ditingPendingUserInteract");
                    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
                    let _ = target.set(scope, pk.into(), tv);
                }
                return;
            }
            if !is_form_control_el(scope, target) {
                return;
            }
            let tag = get_prop(scope, target, "tagName")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                .unwrap_or_default();
            let immediate = if tag == "select" {
                true
            } else if tag == "input" {
                let tk = v8_str(scope, "type");
                let t = call_method(scope, target, "getAttribute", &[tk.into()])
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                    .unwrap_or_else(|| "text".into());
                matches!(
                    t.as_str(),
                    "checkbox" | "radio" | "file" | "color" | "range"
                )
            } else {
                false
            };
            if immediate {
                set_user_interacted_el(scope, global, target, true);
            } else {
                set_prop_bool(scope, target, "_ditingPendingUserInteract", true);
            }
        }
        "change" => {
            let is_ctrl = match classify_form_control_fast(scope, target) {
                Some((c, _)) => c,
                None => is_form_control_el(scope, target),
            };
            if is_ctrl {
                let pk = istr(scope, b"_ditingPendingUserInteract");
                if target.has_own_property(scope, pk.into()) == Some(true) {
                    let fl: Local<v8::Value> = v8::Boolean::new(scope, false).into();
                    let _ = target.set(scope, pk.into(), fl);
                }
                set_user_interacted_el(scope, global, target, true);
            }
        }
        "blur" | "focusout" => {
            let pk = istr(scope, b"_ditingPendingUserInteract");
            if target.has_own_property(scope, pk.into()) == Some(true)
                && target
                    .get(scope, pk.into())
                    .is_some_and(|v| v.boolean_value(scope))
            {
                let fl: Local<v8::Value> = v8::Boolean::new(scope, false).into();
                let _ = target.set(scope, pk.into(), fl);
                set_user_interacted_el(scope, global, target, true);
            }
        }
        "submit" => {
            // fast-path: non-packed / proxy elements (e.g. HTMLFormElement proxy) fall back to JS tagName below.
            if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(target)
                && nid >= 0
            {
                if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
                    return;
                }
                if let Some(is_form) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                    let rv = h.0.read_view();
                    matches!(
                        rv.get(diting_dom::NodeId::new(nid as u32)).map(|n| &n.data),
                        Some(diting_dom::NodeData::Element { name, .. })
                            if name.local.as_str().eq_ignore_ascii_case("form")
                    )
                }) {
                    if is_form {
                        set_form_controls_interacted(scope, global, target, true);
                    }
                    return;
                }
            }
            let tag = get_prop(scope, target, "tagName")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                .unwrap_or_default();
            if tag == "form" {
                set_form_controls_interacted(scope, global, target, true);
            }
        }
        _ => {}
    }
}

/// Called from `native::event_target_dispatch::dispatch_direct` AFTER the
/// event runs (e.g. non-canceled `"reset"`).
pub(crate) fn on_dispatch_event_post(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    etype: &str,
    not_canceled: bool,
) {
    if etype == "reset" && not_canceled {
        let tag = get_prop(scope, target, "tagName")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        if tag == "form" {
            set_form_controls_interacted(scope, global, target, false);
        }
    }
}

/// Direct pre-dispatch DOM/CSS live-state hook (replaces `cb_dispatch_event_state_hook`
/// wrapper on `EventTarget.prototype.dispatchEvent`).
/// Returns `(is_reset, trusted_select_click_nid)`.
#[inline]
pub(crate) fn on_dispatch_event_state_pre(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev_obj: Local<'_, v8::Object>,
    is_trusted: bool,
    etype: &str,
) -> (bool, Option<i32>) {
    match etype {
        "click" => {
            if !is_trusted {
                return (false, None);
            }
            if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(target)
                && nid >= 0
            {
                if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
                    return (false, None);
                }
                if let Some(is_dropdown_select) =
                    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                        let rv = h.0.read_view();
                        let Some(node) = rv.get(diting_dom::NodeId::new(nid as u32)) else {
                            return false;
                        };
                        let diting_dom::NodeData::Element { name, attrs, .. } = &node.data else {
                            return false;
                        };
                        if !name.local.as_str().eq_ignore_ascii_case("select") {
                            return false;
                        }
                        let is_mult = attrs
                            .iter()
                            .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == "multiple");
                        if is_mult {
                            return false;
                        }
                        let size_gt1 = attrs
                            .iter()
                            .find(|a| a.name.ns.is_empty() && a.name.local.as_str() == "size")
                            .and_then(|a| a.value.trim().parse::<i32>().ok())
                            .is_some_and(|n| n > 1);
                        !size_gt1
                    })
                {
                    return (false, is_dropdown_select.then_some(nid));
                }
            }
            if prop_str(scope, target, "localName").as_deref() == Some("select")
                && let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, target)
            {
                let mk = istr(scope, b"multiple");
                let is_mult = call_method(scope, target, "hasAttribute", &[mk.into()])
                    .is_some_and(|v| v.boolean_value(scope));
                let sk = istr(scope, b"size");
                let size_gt1 = call_method(scope, target, "getAttribute", &[sk.into()])
                    .filter(|v| v.is_string())
                    .and_then(|v| v.to_rust_string_lossy(scope).trim().parse::<i32>().ok())
                    .is_some_and(|n| n > 1);
                if !is_mult && !size_gt1 {
                    return (false, Some(nid));
                }
            }
            (false, None)
        }
        "input" | "change" | "blur" | "focusout" | "submit" => {
            on_dispatch_event_pre(scope, global, target, etype);
            if etype == "blur" {
                crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
                    d.set_open_picker(-1)
                });
            }
            (false, None)
        }
        "reset" => (true, None),
        "keydown" => {
            let key = crate::webidl::dom::uievent_api::keyboard_event_key_fast(scope, ev_obj)
                .unwrap_or_else(|| prop_str(scope, ev_obj, "key").unwrap_or_default());
            if key == "Escape" {
                crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
                    d.set_open_picker(-1)
                });
            }
            let pure_mod = matches!(
                key.as_str(),
                "Shift"
                    | "Control"
                    | "Alt"
                    | "Meta"
                    | "AltGraph"
                    | "CapsLock"
                    | "NumLock"
                    | "ScrollLock"
            );
            if !pure_mod {
                let already_kbd_vis = crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
                    let (fid, vis, was_kbd) = d.focus_state();
                    was_kbd && (fid < 0 || vis)
                })
                .unwrap_or(false);
                if !already_kbd_vis {
                    crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                        d.set_focus_visible(-1, true, false, 1)
                    });
                }
            }
            (false, None)
        }
        "pointerover" | "mouseover" | "pointermove" | "mousemove" => {
            if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, target) {
                crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
                    d.set_hovered_node(nid)
                });
            }
            (false, None)
        }
        "pointerout" | "mouseout" => {
            let rel = get_prop(scope, ev_obj, "relatedTarget")
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(as_obj)
                .and_then(|o| crate::dom_wrapper::dom_node_nid(scope, o));
            let next_nid = rel.unwrap_or(-1);
            crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
                d.set_hovered_node(next_nid)
            });
            (false, None)
        }
        "pointerdown" | "mousedown" => {
            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                d.set_focus_visible(-1, true, false, 0)
            });
            if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, target) {
                crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
                    d.set_active_node(nid)
                });
                crate::webidl::dom::dom_shims_core::sync_active_label_control(scope, target);
            }
            (false, None)
        }
        "pointerup" | "mouseup" | "pointercancel" => {
            crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| d.set_active_node(-1));
            (false, None)
        }
        _ => (false, None),
    }
}

/// Direct post-dispatch DOM/CSS live-state hook.
#[inline]
pub(crate) fn on_dispatch_event_state_post(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    is_reset: bool,
    trusted_select_click_nid: Option<i32>,
    not_canceled: bool,
) {
    if is_reset {
        on_dispatch_event_post(scope, global, target, "reset", not_canceled);
    } else if let Some(nid) = trusted_select_click_nid
        && not_canceled
    {
        let was_open =
            crate::dom_direct::with_dom_tree_ref(scope, |d| d.is_picker_open(nid)).unwrap_or(false);
        let next = if was_open { -1 } else { nid };
        crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| d.set_open_picker(next));
    }
}

webidl_cb!(fn cb_form_request_submit_hook(scope, global, args, mut rv) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let orig = read_patch_slot(scope, global, slot).and_then(as_fn)?;
    let tag = get_prop(scope, this, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if tag == "form" {
        set_form_controls_interacted(scope, global, this, true);
    }
    let mut argv = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        argv.push(args.get(i));
    }
    rv_opt(&mut rv, orig.call(scope, this.into(), &argv));
});

webidl_cb!(fn cb_form_reset_hook(scope, global, args, mut rv) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let orig = read_patch_slot(scope, global, slot).and_then(as_fn)?;
    let mut argv = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        argv.push(args.get(i));
    }
    rv_opt(&mut rv, orig.call(scope, this.into(), &argv));
    let tag = get_prop(scope, this, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if tag == "form" {
        set_form_controls_interacted(scope, global, this, false);
    }
});

pub(crate) fn clear_modal_if_dialog(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) {
    let tag = get_prop(scope, node, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if tag == "dialog" {
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, node, "_dialogModal", fl.into());
        if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, node) {
            let nv = v8::Integer::new(scope, nid);
            let _ = call_dom_state_op(
                scope,
                global,
                "op_set_modal_dialog",
                &[nv.into(), fl.into()],
            );
        }
    }
    if get_prop(scope, node, "querySelectorAll").is_some_and(|v| v.is_function()) {
        let q = v8_str(scope, "dialog");
        if let Some(list) =
            call_method(scope, node, "querySelectorAll", &[q.into()]).and_then(as_obj)
        {
            let len = prop_u32(scope, list, "length").unwrap_or(0);
            let fl = v8::Boolean::new(scope, false);
            for i in 0..len {
                if let Some(dlg) = idx_obj(scope, list, i) {
                    set_prop(scope, dlg, "_dialogModal", fl.into());
                    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, dlg) {
                        let nv = v8::Integer::new(scope, nid);
                        let _ = call_dom_state_op(
                            scope,
                            global,
                            "op_set_modal_dialog",
                            &[nv.into(), fl.into()],
                        );
                    }
                }
            }
        }
    }
}

// ============================================================================
// Phase 9A: HTMLLinkElement "explicitly enabled" WeakSet + CSSFontFeatureValuesMap
// ============================================================================

fn ensure_link_enabled_ws<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(ws) = priv_get_obj(scope, global, b"diting#g:linkExplicitlyEnabledWs") {
        return Some(ws);
    }
    let ctor = prop_fn(scope, global, "WeakSet")?;
    let ws = ctor.new_instance(scope, &[])?;
    priv_set(
        scope,
        global,
        b"diting#g:linkExplicitlyEnabledWs",
        ws.into(),
    );
    Some(ws)
}

pub(crate) fn mark_link_explicitly_enabled(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if let Some(ws) = ensure_link_enabled_ws(scope, global) {
        let _ = call_method(scope, ws, "add", &[el.into()]);
    }
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) {
        let k = format!("\u{0}link_en:{nid}");
        crate::document::ext_sheet_put(scope, &k, "1");
    }
}

pub(crate) fn is_link_explicitly_enabled(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    priv_get_obj(scope, global, b"diting#g:linkExplicitlyEnabledWs")
        .and_then(|ws| call_method(scope, ws, "has", &[el.into()]))
        .is_some_and(|v| v.boolean_value(scope))
}

pub(crate) fn unclaim_link_nid(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) {
        let k = format!("\u{0}link_unclaim:{nid}");
        crate::document::ext_sheet_put(scope, &k, "");
    }
}

pub(crate) fn on_link_removed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) {
    let tag = get_prop(scope, node, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if tag == "link" {
        unclaim_link_nid(scope, global, node);
        super::cssom_sheets::detach_link_sheet_obj(scope, global, node);
    }
    if get_prop(scope, node, "querySelectorAll").is_some_and(|v| v.is_function()) {
        let q = v8_str(scope, "link");
        if let Some(list) =
            call_method(scope, node, "querySelectorAll", &[q.into()]).and_then(as_obj)
        {
            let len = prop_u32(scope, list, "length").unwrap_or(0);
            for i in 0..len {
                if let Some(lk) = idx_obj(scope, list, i) {
                    unclaim_link_nid(scope, global, lk);
                    super::cssom_sheets::detach_link_sheet_obj(scope, global, lk);
                }
            }
        }
    }
}

webidl_cb!(fn cb_ffv_map_set(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let key_js = args.get(0).to_string(scope)?;
    let val = args.get(1);
    let arr = if val.is_number() {
        let a = v8::Array::new(scope, 1);
        let n = val.uint32_value(scope).unwrap_or(0);
        let nv = v8::Integer::new_from_unsigned(scope, n);
        a.set_index(scope, 0, nv.into());
        a
    } else if let Some(src) = as_arr(val) {
        let len = src.length();
        let a = v8::Array::new(scope, len as i32);
        for i in 0..len {
            let n = idx_u32(scope, src, i).unwrap_or(0);
            let nv = v8::Integer::new_from_unsigned(scope, n);
            a.set_index(scope, i, nv.into());
        }
        a
    } else if let Some(obj) = as_obj(val) {
        let len = prop_u32(scope, obj, "length").unwrap_or(0);
        let a = v8::Array::new(scope, len as i32);
        for i in 0..len {
            let n = idx_u32(scope, obj, i).unwrap_or(0);
            let nv = v8::Integer::new_from_unsigned(scope, n);
            a.set_index(scope, i, nv.into());
        }
        a
    } else {
        let a = v8::Array::new(scope, 1);
        let n = val.uint32_value(scope).unwrap_or(0);
        let nv = v8::Integer::new_from_unsigned(scope, n);
        a.set_index(scope, 0, nv.into());
        a
    };
    if let Some(map_set) = prop_obj(scope, global, "Map")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
        .and_then(|p| get_prop(scope, p, "set"))
        .and_then(as_fn)
    {
        let _ = map_set.call(scope, this.into(), &[key_js.into(), arr.into()]);
    }
    rv.set(this.into());
});

fn new_ffv_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let map_ctor = prop_fn(scope, global, "Map")?;
    let m = map_ctor.new_instance(scope, &[])?;
    let set_fn = crate::webidl::core::v8_util::mk_i32_fn(scope, cb_ffv_map_set, "set", 2, 0);
    let k = v8_str(scope, "set");
    let mut d = v8::PropertyDescriptor::new_from_value_writable(set_fn.into(), true);
    d.set_enumerable(false);
    d.set_configurable(true);
    let _ = m.define_property(scope, k.into(), &d);
    Some(m)
}

pub(crate) fn populate_ffv_maps(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    data: Local<'_, v8::Object>,
    body: &str,
) {
    let map_names = [
        ("annotation", "annotation"),
        ("ornaments", "ornaments"),
        ("stylistic", "stylistic"),
        ("swash", "swash"),
        ("character-variant", "characterVariant"),
        ("styleset", "styleset"),
    ];
    let mut maps = std::collections::HashMap::new();
    for &(_, prop) in &map_names {
        if let Some(m) = new_ffv_map(scope, global) {
            set_prop(scope, data, prop, m.into());
            maps.insert(prop, m);
        }
    }
    for sub in &super::css_rules_parse::scan_css(body) {
        if !sub.block || !sub.head.starts_with('@') {
            continue;
        }
        let Some((bname, _)) = super::css_rules_parse::parse_at_head(&sub.head) else {
            continue;
        };
        let Some(&(_, prop)) = map_names.iter().find(|&&(css_k, _)| css_k == bname) else {
            continue;
        };
        let Some(&m) = maps.get(prop) else {
            continue;
        };
        for decl in &super::css_rules_parse::scan_css(&sub.body) {
            if decl.block {
                continue;
            }
            let Some((dk, dv)) = decl.head.split_once(':') else {
                continue;
            };
            let fk = dk.trim();
            if fk.is_empty() {
                continue;
            }
            let nums: Vec<u32> = dv
                .split_whitespace()
                .filter_map(|t| t.parse::<u32>().ok())
                .collect();
            if nums.is_empty() {
                continue;
            }
            let arr = v8::Array::new(scope, nums.len() as i32);
            for (i, &n) in nums.iter().enumerate() {
                let nv = v8::Integer::new_from_unsigned(scope, n);
                arr.set_index(scope, i as u32, nv.into());
            }
            let fkv = v8_str(scope, fk);
            let _ = call_method(scope, m, "set", &[fkv.into(), arr.into()]);
        }
    }
}

fn resolve_import_abs_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent_sheet: Local<'_, v8::Value>,
    raw_href: &str,
) -> String {
    if raw_href.is_empty() {
        return String::new();
    }
    v8::tc_scope!(let tc, scope);
    let base = as_obj(parent_sheet)
        .and_then(|ps| get_prop(tc, ps, "href"))
        .filter(|v| v.is_string() && v.boolean_value(tc))
        .or_else(|| {
            prop_obj(tc, global, "document")
                .and_then(|d| get_prop(tc, d, "baseURI"))
                .filter(|v| v.is_string() && v.boolean_value(tc))
        })
        .or_else(|| {
            prop_obj(tc, global, "location")
                .and_then(|l| get_prop(tc, l, "href"))
                .filter(|v| v.is_string() && v.boolean_value(tc))
        })
        .unwrap_or_else(|| v8_str(tc, "about:blank").into());
    let rv = v8_str(tc, raw_href);
    let res = prop_fn(tc, global, "URL")
        .and_then(|c| c.new_instance(tc, &[rv.into(), base]))
        .and_then(|u| get_prop(tc, u, "href"))
        .map(|v| v.to_rust_string_lossy(tc));
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        raw_href.to_string()
    } else {
        res.unwrap_or_else(|| raw_href.to_string())
    }
}

fn lookup_import_css_body(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    abs_href: &str,
) -> Option<String> {
    if abs_href
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"))
    {
        return crate::webidl::html::script_prep::decode_data_text_url_rust(abs_href).ok();
    }
    let bodies = call_global(scope, global, "_extSheetBodies", &[]).and_then(as_obj)?;
    let ak = v8_str(scope, abs_href);
    bodies
        .get(scope, ak.into())
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

pub(crate) fn get_or_build_import_sheet<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    rule_this: Local<'_, v8::Object>,
    d: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(st) = get_prop(scope, d, "supportsText").filter(|v| v.is_string()) {
        let cond = st.to_rust_string_lossy(scope);
        let cond_t = cond.trim();
        let cond_lo = cond_t.to_ascii_lowercase();
        let eval_supports = !cond_t.is_empty()
            && (cond_t.contains(':')
                || cond_t.starts_with('(')
                || cond_lo.starts_with("not ")
                || cond_lo.starts_with("not(")
                || cond_lo.starts_with("selector(")
                || cond_lo.starts_with("font-"));
        if eval_supports {
            let query = if cond_t.starts_with('(')
                || cond_lo.starts_with("not ")
                || cond_lo.starts_with("not(")
                || cond_lo.starts_with("selector(")
                || cond_lo.starts_with("font-")
            {
                cond_t.to_string()
            } else {
                format!("({cond_t})")
            };
            let supported = prop_obj(scope, global, "CSS")
                .and_then(|css_obj| {
                    let qv = v8_str(scope, &query);
                    call_method(scope, css_obj, "supports", &[qv.into()])
                })
                .is_none_or(|v| v.boolean_value(scope));
            if !supported {
                return v8::null(scope).into();
            }
        }
    }
    if let Some(cached) = get_prop(scope, d, "importSheet")
        && cached.is_object()
    {
        return cached;
    }
    let shared_media = match prop_obj(scope, d, "mediaObj") {
        Some(mo) => mo,
        None => {
            let mt = prop_str_lossy(scope, d, "mediaInit").unwrap_or_default();
            let mo = super::css_rules::make_media_list(scope, global, slot, &mt);
            set_prop(scope, d, "mediaObj", mo.into());
            mo
        }
    };
    let parent_sheet = get_prop(scope, d, "sheet").unwrap_or_else(|| v8::null(scope).into());
    let raw_href = prop_str_lossy(scope, d, "href").unwrap_or_default();
    let abs_href = resolve_import_abs_url(scope, global, parent_sheet, &raw_href);
    if let Some(ctor) = prop_fn(scope, global, "CSSStyleSheet")
        && let Some(imp_sheet) = ctor.new_instance(scope, &[])
    {
        let fl = v8::Boolean::new(scope, false);
        let ck = v8_str(scope, "_constructed");
        let _ = imp_sheet.define_own_property(
            scope,
            ck.into(),
            fl.into(),
            v8::PropertyAttribute::DONT_ENUM,
        );
        let href_v = v8_str(scope, &abs_href);
        super::cssom_sheets::set_sheet_import_links(
            scope,
            global,
            imp_sheet,
            parent_sheet,
            href_v.into(),
            shared_media.into(),
        );
        if let Some(cs) = Some(crate::webidl::core::runtime_shims::ensure_lift_slot(
            scope, imp_sheet,
        )) {
            set_prop(scope, cs, "ownerRule", rule_this.into());
        }
        if let Some(css_body) = lookup_import_css_body(scope, global, &abs_href) {
            let parsed =
                super::css_rules::parse_rule_list(scope, global, slot, &css_body, imp_sheet.into());
            super::css_rules::set_sheet_rules(scope, global, slot, imp_sheet, parsed);
        }
        set_prop(scope, d, "importSheet", imp_sheet.into());
        return imp_sheet.into();
    }
    v8::null(scope).into()
}

pub(crate) fn install_phase9a_state_hooks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    wrap_proto_method(
        scope,
        global,
        "HTMLFormElement",
        "requestSubmit",
        0,
        cb_form_request_submit_hook,
    );
    wrap_proto_method(
        scope,
        global,
        "HTMLFormElement",
        "reset",
        0,
        cb_form_reset_hook,
    );
    wrap_window_scroll_smooth(scope, global);
}

fn wrap_window_scroll_smooth(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    for &(name, is_by) in &[("scroll", false), ("scrollTo", false), ("scrollBy", true)] {
        let k = v8_str(scope, name);
        let mut owner: Option<Local<v8::Object>> = None;
        let mut cur: Option<Local<v8::Object>> = Some(global);
        for _ in 0..8 {
            let Some(obj) = cur else { break };
            if obj.has_own_property(scope, k.into()).unwrap_or(false) {
                owner = Some(obj);
                break;
            }
            cur = obj.get_prototype(scope).and_then(as_obj);
        }
        let Some(target_obj) = owner else {
            continue;
        };
        let Some(orig) = prop_fn(scope, target_obj, name) else {
            continue;
        };
        let pack = v8::Array::new(scope, 3);
        pack.set_index(scope, 0, orig.into());
        let ib = v8::Boolean::new(scope, is_by);
        pack.set_index(scope, 1, ib.into());
        let nm = v8_str(scope, name);
        pack.set_index(scope, 2, nm.into());
        let slot = alloc_patch_slot(scope, global, pack.into());
        let wrapped =
            crate::webidl::core::v8_util::mk_i32_fn(scope, cb_win_scroll_hook, name, 0, slot);
        let mut d = v8::PropertyDescriptor::new_from_value_writable(wrapped.into(), true);
        d.set_configurable(true);
        d.set_enumerable(true);
        let _ = target_obj.define_property(scope, k.into(), &d);
        let _ = call_global(scope, global, "_markNative", &[wrapped.into()]);
    }
}

webidl_cb!(fn cb_win_scroll_hook(scope, global, args, mut rv) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let pack = read_slot_arr(scope, global, slot)?;
    let orig = idx_fn(scope, pack, 0)?;
    let is_by = idx_bool(scope, pack, 1);
    let mname = idx_str(scope, pack, 2)
        .unwrap_or_else(|| if is_by { "scrollBy" } else { "scrollTo" }.to_string());
    let this = args.this();
    let is_win = this.strict_equals(global.into())
        || crate::webidl::core::value_families::is_instance_of_global(
            scope,
            global,
            this.into(),
            "Window",
        );
    if !is_win {
        rv_opt(
            &mut rv,
            crate::webidl::dom::domcore_elem_scroll::promises::make_type_error_rejected_promise(
                scope,
                "Illegal invocation",
            ),
        );
        return None;
    }
    let (left_num, top_num, behavior) =
        match crate::webidl::dom::domcore_elem_scroll::promises::eval_scroll_coords(
            scope, &args, "Window", &mname,
        ) {
            Ok(v) => v,
            Err(exc) => {
                if let Some(e) = exc {
                    rv_opt(
                        &mut rv,
                        crate::webidl::dom::domcore_elem_scroll::promises::make_rejected_promise(
                            scope, e,
                        ),
                    );
                }
                return None;
            }
        };
    if left_num.is_none() && top_num.is_none() {
        rv_opt(&mut rv, crate::webidl::dom::domcore_elem_scroll::promises::make_resolved_scroll_promise(scope, false));
        return None;
    }
    let doc = prop_obj(scope, this, "document").or_else(|| prop_obj(scope, global, "document"));
    if let Some(root) = doc
        .and_then(|d| {
            get_prop(scope, d, "scrollingElement")
                .filter(|v| v.is_object() && !v.is_null())
                .or_else(|| get_prop(scope, d, "documentElement"))
        })
        .and_then(as_obj)
    {
        if crate::webidl::dom::domcore_elem_scroll::should_smooth_scroll(scope, global, root, &behavior) {
            let (l_tgt, t_tgt) = if is_by {
                let bl = prop_f64(scope, root, "scrollLeft").unwrap_or(0.0);
                let bt = prop_f64(scope, root, "scrollTop").unwrap_or(0.0);
                (left_num.map(|d| bl + d), top_num.map(|d| bt + d))
            } else {
                (left_num, top_num)
            };
            rv_opt(&mut rv, crate::webidl::dom::domcore_elem_scroll::perform_scroll_to_coords(
                scope, global, root, l_tgt, t_tgt, &behavior,
            ));
            return None;
        }
        crate::webidl::dom::domcore_elem_scroll::cancel_smooth_scroll(scope, root);
    }
    let mut argv = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        argv.push(args.get(i));
    }
    let _ = orig.call(scope, this.into(), &argv);
    rv_opt(&mut rv, crate::webidl::dom::domcore_elem_scroll::promises::make_resolved_scroll_promise(scope, false));
});
