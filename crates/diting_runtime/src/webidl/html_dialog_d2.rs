//! Native `HTMLDialogElement` (`open`, `returnValue`, `closedBy`, `show`,
//! `showModal`, `close`, `requestClose`, toggle/close events, focus steps,
//! and modal-dialog layout sync via `_OPS.op_set_modal_dialog`).
//!
//! Split out of `htmlelem_svg_canvas_d2.rs` to stay under the 1,500-line cap.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::finalize_window::RawCb;
use super::htmlelem_core_d2::{def_own_hidden, mint_and_bind};
use super::svg_values_d1q::{
    el_get_attr, el_has_attr, el_rm_attr, el_set_attr, svg_dacc, svg_dmth, svg_throw_dom,
};

pub(crate) fn html_dialog_external_refs() -> [RawCb; 10] {
    [
        cb_dialog_open_get,
        cb_dialog_open_set,
        cb_dialog_ret_get,
        cb_dialog_ret_set,
        cb_dialog_closedby_get,
        cb_dialog_closedby_set,
        cb_dialog_show,
        cb_dialog_show_modal,
        cb_dialog_close_mth,
        cb_dialog_timer_fire,
    ]
}

fn sync_modal_dialog_flag(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    is_modal: bool,
) {
    let Some(nid) = get_prop(scope, el, "_nid").and_then(|v| v.int32_value(scope)) else {
        return;
    };
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(fn_v) = get_prop(scope, ops, "op_set_modal_dialog")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let nid_v = v8::Integer::new(scope, nid);
    let flag_v = v8::Boolean::new(scope, is_modal);
    let _ = fn_v.call(scope, ops.into(), &[nid_v.into(), flag_v.into()]);
}

fn mark_event_trusted<'s>(scope: &mut v8::PinScope<'s, '_>, ev: Local<'s, v8::Object>) {
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        let tr = v8::Boolean::new(scope, true);
        st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
    }
}

fn make_toggle_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ev_type: &str,
    old_st: &str,
    new_st: &str,
    cancelable: bool,
) -> Option<Local<'s, v8::Object>> {
    let te = get_prop(scope, global, "ToggleEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let init = v8::Object::new(scope);
    set_str(scope, init, "oldState", old_st);
    set_str(scope, init, "newState", new_st);
    if cancelable {
        set_bool(scope, init, "cancelable", true);
    }
    let tv = v8_str(scope, ev_type);
    let ev = te.new_instance(scope, &[tv.into(), init.into()])?;
    mark_event_trusted(scope, ev);
    Some(ev)
}

fn schedule_dialog_timer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    mode: i32,
    gen_id: u32,
) {
    let payload = v8::Array::new(scope, 3);
    payload.set_index(scope, 0, el.into());
    let mv = v8::Integer::new(scope, mode);
    payload.set_index(scope, 1, mv.into());
    let gv = v8::Integer::new_from_unsigned(scope, gen_id);
    payload.set_index(scope, 2, gv.into());
    if let Some(cb) = v8::Function::builder_raw(cb_dialog_timer_fire)
        .data(payload.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

/// HTML §4.11.4 "queue a dialog toggle event task" with coalescing.
fn queue_dialog_toggle_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    old_state: &str,
    new_state: &str,
) {
    let (kept_old, next_gen) = if let Some(prev) = get_prop(scope, el, "_dialogTogglePending")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let o = prev
            .get_index(scope, 0)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| old_state.to_string());
        let g = prev
            .get_index(scope, 2)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .wrapping_add(1);
        (o, g)
    } else {
        (old_state.to_string(), 1)
    };
    let pending = v8::Array::new(scope, 3);
    let ov = v8_str(scope, &kept_old);
    let nv = v8_str(scope, new_state);
    let gv = v8::Integer::new_from_unsigned(scope, next_gen);
    pending.set_index(scope, 0, ov.into());
    pending.set_index(scope, 1, nv.into());
    pending.set_index(scope, 2, gv.into());
    def_own_hidden(scope, el, "_dialogTogglePending", pending.into());
    schedule_dialog_timer(scope, global, el, 2, next_gen);
}

fn dialog_is_active_doc(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    if !get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return false;
    }
    let Some(doc) =
        get_prop(scope, el, "ownerDocument").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    get_prop(scope, doc, "defaultView").is_some_and(|v| v.is_object())
}

fn elem_is_unrendered_or_inert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if el_has_attr(scope, el, "hidden") || el_has_attr(scope, el, "inert") {
        return true;
    }
    let ln = get_prop(scope, el, "localName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if ln == "dialog" && !el_has_attr(scope, el, "open") {
        return true;
    }
    if let Some(st) =
        get_prop(scope, el, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if get_prop(scope, st, "display")
            .map(|v| v.to_rust_string_lossy(scope))
            .is_some_and(|d| d.trim().eq_ignore_ascii_case("none"))
        {
            return true;
        }
    }
    if let Some(gcs) = get_prop(scope, global, "getComputedStyle")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(cs) = gcs
            .call(scope, global.into(), &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let dk = v8_str(scope, "display");
            if call_method(scope, cs, "getPropertyValue", &[dk.into()])
                .map(|v| v.to_rust_string_lossy(scope))
                .is_some_and(|d| d.trim().eq_ignore_ascii_case("none"))
            {
                return true;
            }
        }
    }
    false
}

fn elem_focusability(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> (bool, bool) {
    // Returns (is_focusable, is_sequentially_focusable).
    if el_has_attr(scope, el, "disabled") {
        return (false, false);
    }
    let ln = get_prop(scope, el, "localName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if ln == "input"
        && el_get_attr(scope, el, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("hidden"))
    {
        return (false, false);
    }
    if let Some(ti_raw) = el_get_attr(scope, el, "tabindex") {
        let trimmed = ti_raw.trim_matches(['\t', '\n', '\x0c', '\r', ' ']);
        if let Ok(n) = trimmed.parse::<i32>() {
            return (true, n >= 0);
        }
    }
    let native_focusable = match ln.as_str() {
        "button" | "input" | "select" | "textarea" | "iframe" => true,
        "a" | "area" => el_has_attr(scope, el, "href"),
        "summary" => true,
        _ => el_get_attr(scope, el, "contenteditable")
            .is_some_and(|v| !v.eq_ignore_ascii_case("false")),
    };
    (native_focusable, native_focusable)
}

fn find_dialog_focus_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    want_autofocus: bool,
) -> Option<Local<'s, v8::Object>> {
    let mut stack: Vec<Local<'s, v8::Object>> = Vec::new();
    if let Some(kids) =
        get_prop(scope, root, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in (0..len).rev() {
            if let Some(c) = kids
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                stack.push(c);
            }
        }
    }
    while let Some(el) = stack.pop() {
        if elem_is_unrendered_or_inert(scope, global, el) {
            continue;
        }
        let (focusable, seq_focusable) = elem_focusability(scope, el);
        if want_autofocus {
            if focusable && el_has_attr(scope, el, "autofocus") {
                return Some(el);
            }
        } else if seq_focusable {
            return Some(el);
        }
        if let Some(kids) =
            get_prop(scope, el, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, kids, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in (0..len).rev() {
                if let Some(c) = kids
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    stack.push(c);
                }
            }
        }
    }
    None
}

fn focus_dialog_element_directly(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if get_prop(scope, global, "__diting_focused").is_some_and(|v| v.strict_equals(el.into())) {
        return;
    }
    let prev = get_prop(scope, global, "__diting_focused").filter(|v| v.boolean_value(scope));
    if let Some(p) = prev {
        let _ = call_global(scope, global, "_fireBlurFamily", &[p, el.into()]);
    }
    set_prop(scope, global, "__diting_focused", el.into());
    set_prop(scope, global, "__diting_click_target", el.into());
}

fn dialog_save_prev_focus(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    dialog: Local<'_, v8::Object>,
) {
    let prev = get_prop(scope, global, "__diting_focused")
        .filter(|v| v.is_object())
        .or_else(|| {
            get_prop(scope, dialog, "ownerDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "activeElement"))
                .filter(|v| v.is_object())
        })
        .unwrap_or_else(|| v8::null(scope).into());
    def_own_hidden(scope, dialog, "_dialogPreviouslyFocused", prev);
}

fn dialog_focus_steps(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    dialog: Local<'_, v8::Object>,
) {
    if !get_prop(scope, dialog, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    if elem_is_unrendered_or_inert(scope, global, dialog) {
        return;
    }
    let target = if el_has_attr(scope, dialog, "autofocus") {
        dialog
    } else if let Some(af) = find_dialog_focus_target(scope, global, dialog, true) {
        af
    } else if let Some(sf) = find_dialog_focus_target(scope, global, dialog, false) {
        sf
    } else {
        dialog
    };
    if target.strict_equals(dialog.into()) {
        if el_has_attr(scope, dialog, "tabindex") {
            let _ = call_method(scope, dialog, "focus", &[]);
        } else {
            focus_dialog_element_directly(scope, global, dialog);
        }
    } else {
        let _ = call_method(scope, target, "focus", &[]);
    }
}

fn dialog_restore_focus(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    dialog: Local<'_, v8::Object>,
) {
    let prev = get_prop(scope, dialog, "_dialogPreviouslyFocused")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let nl = v8::null(scope);
    def_own_hidden(scope, dialog, "_dialogPreviouslyFocused", nl.into());
    if let Some(p) = prev {
        let ln = get_prop(scope, p, "localName")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let connected = get_prop(scope, p, "isConnected").is_some_and(|v| v.boolean_value(scope));
        if connected
            && ln != "body"
            && ln != "html"
            && !elem_is_unrendered_or_inert(scope, global, p)
        {
            let _ = call_method(scope, p, "focus", &[]);
            return;
        }
    }
    if let Some(cur) = get_prop(scope, global, "__diting_focused")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let inside = cur.strict_equals(dialog.into())
            || call_method(scope, dialog, "contains", &[cur.into()])
                .is_some_and(|v| v.boolean_value(scope));
        if inside {
            let _ = call_global(scope, global, "_fireBlurFamily", &[cur.into(), nl.into()]);
            set_prop(scope, global, "__diting_focused", nl.into());
        }
    }
}

unsafe extern "C" fn cb_dialog_timer_fire(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(el) = arr
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let mode = arr
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    match mode {
        1 => {
            if let Some(ev_ctor) =
                get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let init = v8::Object::new(tc);
                set_bool(tc, init, "bubbles", false);
                set_bool(tc, init, "cancelable", false);
                let tv = v8_str(tc, "close");
                if let Some(ev) = ev_ctor.new_instance(tc, &[tv.into(), init.into()]) {
                    mark_event_trusted(tc, ev);
                    let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
                }
            }
        }
        _ => {
            let expected_gen = arr
                .get_index(tc, 2)
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0);
            let Some(pending) = get_prop(tc, el, "_dialogTogglePending")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let cur_gen = pending
                .get_index(tc, 2)
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0);
            if expected_gen != 0 && cur_gen != expected_gen {
                return;
            }
            let old_s = pending
                .get_index(tc, 0)
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_else(|| "closed".to_string());
            let new_s = pending
                .get_index(tc, 1)
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_else(|| "open".to_string());
            let nl = v8::null(tc);
            def_own_hidden(tc, el, "_dialogTogglePending", nl.into());
            if let Some(ev) = make_toggle_event(tc, global, "toggle", &old_s, &new_s, false) {
                let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
            }
        }
    }
}

fn dialog_close_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    result: Local<'_, v8::Value>,
    fire_close: bool,
) {
    let coerced_ret = if result.is_undefined() {
        None
    } else {
        let Some(rs) = result.to_string(scope) else {
            return;
        };
        Some(rs)
    };
    if !el_has_attr(scope, el, "open") {
        return;
    }
    if let Some(bev) = make_toggle_event(scope, global, "beforetoggle", "open", "closed", false) {
        let _ = call_method(scope, el, "dispatchEvent", &[bev.into()]);
    }
    if !el_has_attr(scope, el, "open") {
        return;
    }
    el_rm_attr(scope, el, "open");
    let bf = v8::Boolean::new(scope, false);
    def_own_hidden(scope, el, "_dialogModal", bf.into());
    sync_modal_dialog_flag(scope, global, el, false);
    if let Some(rs) = coerced_ret {
        set_prop(scope, el, "_returnValue", rs.into());
    }
    dialog_restore_focus(scope, global, el);
    queue_dialog_toggle_event(scope, global, el, "open", "closed");
    if fire_close {
        schedule_dialog_timer(scope, global, el, 1, 0);
    }
}

unsafe extern "C" fn cb_dialog_open_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set_bool(el_has_attr(scope, args.this(), "open"));
}

unsafe extern "C" fn cb_dialog_open_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if args.get(0).boolean_value(scope) {
        if !el_has_attr(scope, this, "open") {
            el_set_attr(scope, this, "open", "");
        }
    } else if el_has_attr(scope, this, "open") {
        el_rm_attr(scope, this, "open");
        set_bool(scope, this, "_dialogModal", false);
        sync_modal_dialog_flag(scope, global, this, false);
    }
}

unsafe extern "C" fn cb_dialog_ret_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let v = get_prop(scope, args.this(), "_returnValue")
        .filter(|x| !x.is_null_or_undefined())
        .unwrap_or_else(|| v8_str(scope, "").into());
    rv.set(v);
}

unsafe extern "C" fn cb_dialog_ret_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(s_js) = args.get(0).to_string(scope) else {
        return;
    };
    def_own_hidden(scope, args.this(), "_returnValue", s_js.into());
}

unsafe extern "C" fn cb_dialog_closedby_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let v = el_get_attr(scope, args.this(), "closedby")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let out = if matches!(v.as_str(), "any" | "closerequest" | "none") {
        v.as_str()
    } else {
        "auto"
    };
    rv.set(v8_str(scope, out).into());
}

unsafe extern "C" fn cb_dialog_closedby_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(s_js) = args.get(0).to_string(scope) else {
        return;
    };
    let s = s_js.to_rust_string_lossy(scope);
    el_set_attr(scope, args.this(), "closedby", &s);
}

unsafe extern "C" fn cb_dialog_show(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if el_has_attr(scope, this, "open") {
        if get_prop(scope, this, "_dialogModal").is_some_and(|v| v.boolean_value(scope)) {
            svg_throw_dom(
                scope,
                "The dialog is already open as a modal dialog.",
                "InvalidStateError",
            );
        }
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(bev) = make_toggle_event(scope, global, "beforetoggle", "closed", "open", true) {
        let ok = call_method(scope, this, "dispatchEvent", &[bev.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(true);
        if !ok {
            return;
        }
    }
    if el_has_attr(scope, this, "open") {
        return;
    }
    dialog_save_prev_focus(scope, global, this);
    el_set_attr(scope, this, "open", "");
    let bf = v8::Boolean::new(scope, false);
    def_own_hidden(scope, this, "_dialogModal", bf.into());
    dialog_focus_steps(scope, global, this);
    queue_dialog_toggle_event(scope, global, this, "closed", "open");
}

unsafe extern "C" fn cb_dialog_show_modal(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if el_has_attr(scope, this, "open") {
        svg_throw_dom(scope, "The dialog is already open.", "InvalidStateError");
        return;
    }
    if !dialog_is_active_doc(scope, this) {
        svg_throw_dom(
            scope,
            "The dialog is not connected to an active document.",
            "InvalidStateError",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(bev) = make_toggle_event(scope, global, "beforetoggle", "closed", "open", true) {
        let ok = call_method(scope, this, "dispatchEvent", &[bev.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(true);
        if !ok {
            return;
        }
    }
    if el_has_attr(scope, this, "open") || !dialog_is_active_doc(scope, this) {
        return;
    }
    dialog_save_prev_focus(scope, global, this);
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_dialogModal", bt.into());
    sync_modal_dialog_flag(scope, global, this, true);
    el_set_attr(scope, this, "open", "");
    dialog_focus_steps(scope, global, this);
    queue_dialog_toggle_event(scope, global, this, "closed", "open");
}

unsafe extern "C" fn cb_dialog_close_mth(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if mode == 0 {
        dialog_close_impl(scope, global, this, args.get(0), true);
        return;
    }
    if !el_has_attr(scope, this, "open")
        || !get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, this, "_dialogCancelFiring").is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_dialogCancelFiring", bt.into());
    let mut canceled = false;
    let caught = {
        v8::tc_scope!(let tc, scope);
        if let Some(ev_ctor) =
            get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let init = v8::Object::new(tc);
            set_bool(tc, init, "bubbles", false);
            set_bool(tc, init, "cancelable", true);
            let tv = v8_str(tc, "cancel");
            if let Some(ev) = ev_ctor.new_instance(tc, &[tv.into(), init.into()]) {
                mark_event_trusted(tc, ev);
                let _ = call_method(tc, this, "dispatchEvent", &[ev.into()]);
                if !tc.has_caught() {
                    canceled =
                        get_prop(tc, ev, "defaultPrevented").is_some_and(|v| v.boolean_value(tc));
                }
            }
        }
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            ex
        } else {
            None
        }
    };
    set_bool(scope, this, "_dialogCancelFiring", false);
    if let Some(ex) = caught {
        scope.throw_exception(ex);
        return;
    }
    if !canceled
        && el_has_attr(scope, this, "open")
        && get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope))
    {
        dialog_close_impl(scope, global, this, args.get(0), true);
    }
}

pub(crate) fn install_html_dialog(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some((_, dg_proto)) =
        mint_and_bind(scope, global, "HTMLDialogElement", &["dialog"], None, None)
    {
        svg_dacc(
            scope,
            dg_proto,
            "open",
            cb_dialog_open_get,
            Some(cb_dialog_open_set),
            None,
        );
        svg_dacc(
            scope,
            dg_proto,
            "returnValue",
            cb_dialog_ret_get,
            Some(cb_dialog_ret_set),
            None,
        );
        svg_dacc(
            scope,
            dg_proto,
            "closedBy",
            cb_dialog_closedby_get,
            Some(cb_dialog_closedby_set),
            None,
        );
        svg_dmth(scope, dg_proto, "show", 0, cb_dialog_show, None);
        svg_dmth(scope, dg_proto, "showModal", 0, cb_dialog_show_modal, None);
        let m0 = v8::Integer::new(scope, 0);
        let m1 = v8::Integer::new(scope, 1);
        svg_dmth(
            scope,
            dg_proto,
            "close",
            1,
            cb_dialog_close_mth,
            Some(m0.into()),
        );
        svg_dmth(
            scope,
            dg_proto,
            "requestClose",
            1,
            cb_dialog_close_mth,
            Some(m1.into()),
        );
    }
}
