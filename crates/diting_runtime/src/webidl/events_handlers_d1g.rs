//! Phase D1g: GlobalEventHandlers `on*` belt and Pointer/Touch event family.
//!
//! Replaces:
//! - `on_handlers.js`
//! - `pointer_touch.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::{throw_type_error, unsigned_long};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{alloc_patch_slot, define_accessor, proto_of, read_patch_slot};
use super::value_families::{push_hide_list, reflect_construct, require_args};

pub(crate) fn events_handlers_d1g_external_refs() -> [RawCb; 14] {
    [
        cb_on_handlers_deferred,
        cb_on_handler_get,
        cb_on_handler_set,
        cb_pointer_event_ctor,
        cb_ptr_cap_for,
        cb_ptr_cap_release,
        cb_el_set_ptr_cap,
        cb_el_release_ptr_cap,
        cb_el_has_ptr_cap,
        cb_touch_ctor,
        cb_touch_event_ctor,
        cb_touch_list_ctor,
        cb_touch_list_length_get,
        cb_touch_list_item,
    ]
}

use super::v8_util::mark_native_val as mark_native;

// ============================================================================
// 1. on_handlers.js
// ============================================================================

const GLOBAL_EVENT_NAMES: &[&str] = &[
    "abort",
    "animationcancel",
    "animationend",
    "animationiteration",
    "animationstart",
    "auxclick",
    "beforeinput",
    "beforematch",
    "beforetoggle",
    "blur",
    "cancel",
    "canplay",
    "canplaythrough",
    "change",
    "click",
    "close",
    "contextlost",
    "contextmenu",
    "contextrestored",
    "copy",
    "cuechange",
    "cut",
    "dblclick",
    "drag",
    "dragend",
    "dragenter",
    "dragexit",
    "dragleave",
    "dragover",
    "dragstart",
    "drop",
    "durationchange",
    "emptied",
    "ended",
    "error",
    "focus",
    "focusin",
    "focusout",
    "formdata",
    "gotpointercapture",
    "input",
    "invalid",
    "keydown",
    "keypress",
    "keyup",
    "load",
    "loadeddata",
    "loadedmetadata",
    "loadstart",
    "lostpointercapture",
    "mousedown",
    "mouseenter",
    "mouseleave",
    "mousemove",
    "mouseout",
    "mouseover",
    "mouseup",
    "paste",
    "pause",
    "play",
    "playing",
    "pointercancel",
    "pointerdown",
    "pointerenter",
    "pointerleave",
    "pointermove",
    "pointerout",
    "pointerover",
    "pointerrawupdate",
    "pointerup",
    "progress",
    "ratechange",
    "reset",
    "resize",
    "scroll",
    "scrollend",
    "securitypolicyviolation",
    "seeked",
    "seeking",
    "select",
    "selectionchange",
    "selectstart",
    "slotchange",
    "stalled",
    "submit",
    "suspend",
    "timeupdate",
    "toggle",
    "touchcancel",
    "touchend",
    "touchmove",
    "touchstart",
    "transitioncancel",
    "transitionend",
    "transitionrun",
    "transitionstart",
    "volumechange",
    "waiting",
    "wheel",
];

const WINDOW_EVENT_NAMES: &[&str] = &[
    "abort",
    "afterprint",
    "animationcancel",
    "animationend",
    "animationiteration",
    "animationstart",
    "appinstalled",
    "auxclick",
    "beforeinput",
    "beforeinstallprompt",
    "beforematch",
    "beforeprint",
    "beforetoggle",
    "beforeunload",
    "beforexrselect",
    "blur",
    "cancel",
    "canplay",
    "canplaythrough",
    "change",
    "click",
    "close",
    "command",
    "contentvisibilityautostatechange",
    "contextlost",
    "contextmenu",
    "contextrestored",
    "cuechange",
    "dblclick",
    "devicemotion",
    "deviceorientation",
    "deviceorientationabsolute",
    "drag",
    "dragend",
    "dragenter",
    "dragleave",
    "dragover",
    "dragstart",
    "drop",
    "durationchange",
    "emptied",
    "ended",
    "error",
    "focus",
    "formdata",
    "gamepadconnected",
    "gamepaddisconnected",
    "gotpointercapture",
    "hashchange",
    "input",
    "invalid",
    "keydown",
    "keypress",
    "keyup",
    "languagechange",
    "load",
    "loadeddata",
    "loadedmetadata",
    "loadstart",
    "lostpointercapture",
    "message",
    "messageerror",
    "mousedown",
    "mouseenter",
    "mouseleave",
    "mousemove",
    "mouseout",
    "mouseover",
    "mouseup",
    "mousewheel",
    "offline",
    "online",
    "pagehide",
    "pagereveal",
    "pageshow",
    "pageswap",
    "pause",
    "play",
    "playing",
    "pointercancel",
    "pointerdown",
    "pointerenter",
    "pointerleave",
    "pointermove",
    "pointerout",
    "pointerover",
    "pointerrawupdate",
    "pointerup",
    "popstate",
    "progress",
    "ratechange",
    "rejectionhandled",
    "reset",
    "resize",
    "scroll",
    "scrollend",
    "scrollsnapchange",
    "scrollsnapchanging",
    "search",
    "securitypolicyviolation",
    "seeked",
    "seeking",
    "select",
    "selectionchange",
    "selectstart",
    "slotchange",
    "stalled",
    "storage",
    "submit",
    "suspend",
    "timeupdate",
    "toggle",
    "transitioncancel",
    "transitionend",
    "transitionrun",
    "transitionstart",
    "unhandledrejection",
    "unload",
    "volumechange",
    "waiting",
    "webkitanimationend",
    "webkitanimationiteration",
    "webkitanimationstart",
    "webkittransitionend",
    "wheel",
];

// packed data = (mode << 10) | idx
// mode 0: Element (__onHandlers, inlineFallback = true), GLOBAL_EVENT_NAMES[idx]
// mode 1: Document (__onHandlers, inlineFallback = false), GLOBAL_EVENT_NAMES[idx]
// mode 2: Window (__windowOnHandlers, inlineFallback = false), WINDOW_EVENT_NAMES[idx]
fn unpack_on_handler(packed: i32) -> Option<(i32, &'static str, &'static str, bool)> {
    let mode = packed >> 10;
    let idx = (packed & 0x3FF) as usize;
    match mode {
        0 => Some((mode, GLOBAL_EVENT_NAMES.get(idx)?, "__onHandlers", true)),
        1 => Some((mode, GLOBAL_EVENT_NAMES.get(idx)?, "__onHandlers", false)),
        2 => Some((
            mode,
            WINDOW_EVENT_NAMES.get(idx)?,
            "__windowOnHandlers",
            false,
        )),
        _ => None,
    }
}

fn check_on_handler_receiver(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    mode: i32,
) -> bool {
    let ok = match mode {
        0 => {
            get_prop(scope, this, "_nid").is_some_and(|v| v.is_number())
                && super::value_families::is_instance_of_global(
                    scope,
                    global,
                    this.into(),
                    "Element",
                )
        }
        1 => {
            get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(this.into()))
                || (super::value_families::is_instance_of_global(
                    scope,
                    global,
                    this.into(),
                    "Document",
                ) && (get_prop(scope, this, "_nid").is_some_and(|v| v.is_number())
                    || get_prop(scope, this, "_iframeEl")
                        .is_some_and(|v| !v.is_null_or_undefined())
                    || get_prop(scope, this, "_root").is_some_and(|v| !v.is_null_or_undefined())))
        }
        2 => {
            this.strict_equals(global.into())
                || super::iframe_proxy_d1n::unwrap_window_proxy_el(scope, global, this).is_some()
                || get_prop(scope, this, "_isIframeWin").is_some_and(|v| v.boolean_value(scope))
                || get_prop(scope, this, "frameElement")
                    .is_some_and(|v| v.is_object() && !v.is_null())
        }
        _ => true,
    };
    if !ok {
        super::convert::throw_type_error(scope, "Illegal invocation");
    }
    ok
}

unsafe extern "C" fn cb_on_handler_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let Some((mode, ev_name, store_key, inline_fb)) = unpack_on_handler(packed) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !check_on_handler_receiver(scope, global, this, mode) {
        return;
    }
    let prop_name = format!("on{ev_name}");
    let prop_k = v8_str(scope, &prop_name);
    if let Some(store) =
        get_prop(scope, this, store_key).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if store.has_own_property(scope, prop_k.into()) == Some(true) {
            if let Some(v) = store.get(scope, prop_k.into()) {
                rv.set(v);
                return;
            }
        }
    }
    if inline_fb && get_prop(scope, this, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
    {
        if let Some(v) = call_global(
            scope,
            global,
            "__diting_resolveInlineHandler",
            &[this.into(), prop_k.into()],
        ) {
            rv.set(v);
            return;
        }
    }
    rv.set_null();
}

unsafe extern "C" fn cb_on_handler_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let Some((mode, ev_name, store_key, _)) = unpack_on_handler(packed) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !check_on_handler_receiver(scope, global, this, mode) {
        return;
    }
    let fn_arg = args.get(0);
    let stored: Local<'_, v8::Value> = if fn_arg.is_function() {
        crate::native::event_target::stamp_incumbent_on_handler(scope, fn_arg);
        fn_arg
    } else {
        v8::null(scope).into()
    };
    let store = match get_prop(scope, this, store_key)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(s) => s,
        None => {
            let s = v8::Object::new(scope);
            set_prop(scope, this, store_key, s.into());
            s
        }
    };
    let prop_name = format!("on{ev_name}");
    set_prop(scope, store, &prop_name, stored);
    // Chrome 157 (knife93): the four legacy `onwebkit*` attributes are stored
    // on the object but never fire as event handler listeners.
    if !matches!(
        ev_name,
        "webkitanimationend"
            | "webkitanimationiteration"
            | "webkitanimationstart"
            | "webkittransitionend"
    ) {
        crate::native::event_target::sync_on_handler_listener(scope, this, ev_name, stored);
    }
}

fn install_on_handlers_on(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    names: &[&str],
    mode: i32,
) {
    for (idx, &ev_name) in names.iter().enumerate() {
        let prop_name = format!("on{ev_name}");
        let k = v8_str(scope, &prop_name);
        if target.has_own_property(scope, k.into()) == Some(true) {
            continue;
        }
        let packed = (mode << 10) | (idx as i32);
        let d = v8::Integer::new(scope, packed);
        let gn = format!("get {prop_name}");
        let sn = format!("set {prop_name}");
        let g = make_native_fn(scope, cb_on_handler_get, &gn, 0, Some(d.into()));
        let s = make_native_fn(scope, cb_on_handler_set, &sn, 1, Some(d.into()));
        let kn: Local<Name> = k.into();
        define_accessor(scope, target, kn, g, s);
    }
}

unsafe extern "C" fn cb_on_handlers_deferred(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(el_proto) = proto_of(scope, global, "Element") {
        install_on_handlers_on(scope, el_proto, GLOBAL_EVENT_NAMES, 0);
    }
    if let Some(doc_proto) = proto_of(scope, global, "Document") {
        install_on_handlers_on(scope, doc_proto, GLOBAL_EVENT_NAMES, 1);
    }
}

pub fn install_on_handlers_belt(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(cb) = make_native_fn(scope, cb_on_handlers_deferred, "", 0, None) {
        let _ = call_global(scope, global, "__diting_domDeferred", &[cb.into()]);
    }
    install_on_handlers_on(scope, global, WINDOW_EVENT_NAMES, 2);

    let win_vals: Vec<Local<'_, v8::Value>> = WINDOW_EVENT_NAMES
        .iter()
        .map(|s| v8_str(scope, s).into())
        .collect();
    let win_arr = v8::Array::new_with_elements(scope, &win_vals);
    install_hidden_val(scope, global, "_WINDOW_EVENT_NAMES", win_arr.into());
}

// ============================================================================
// 2. pointer_touch.js
// ============================================================================

fn num_or_default(
    scope: &mut v8::PinScope<'_, '_>,
    opts: Local<'_, v8::Object>,
    name: &str,
    default: f64,
) -> Option<f64> {
    let k = v8_str(scope, name);
    let v = opts.get(scope, k.into())?;
    if v.is_undefined() {
        return Some(default);
    }
    let n = v.number_value(scope)?;
    Some(if n.is_nan() { 0.0 } else { n })
}

fn num_val_or_default<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    opts: Local<'_, v8::Object>,
    name: &str,
    default: f64,
) -> Option<Local<'s, v8::Number>> {
    let n = num_or_default(scope, opts, name, default)?;
    Some(v8::Number::new(scope, n))
}

unsafe extern "C" fn cb_pointer_event_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor PointerEvent cannot be invoked without 'new'",
        );
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'PointerEvent': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let type_arg = args.get(0);
    let opts_raw = args.get(1);
    let opts = if opts_raw.is_null_or_undefined() {
        v8::Object::new(scope)
    } else if let Ok(o) = Local::<v8::Object>::try_from(opts_raw) {
        o
    } else {
        throw_type_error(
            scope,
            "Failed to construct 'PointerEvent': The provided value is not of type 'PointerEventInit'.",
        );
        return;
    };
    let nt = args.new_target();
    let Some(inst_v) = reflect_construct(scope, global, "MouseEvent", &[type_arg, opts.into()], nt)
    else {
        return;
    };
    let Ok(inst) = Local::<v8::Object>::try_from(inst_v) else {
        return;
    };
    let existing = get_prop(scope, global, "_evx")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|evx| call_method(scope, evx, "get", &[inst.into()]))
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(s_v) = call_global(scope, global, "_evxGuard", &[existing]) {
        if let Ok(s) = Local::<v8::Object>::try_from(s_v) {
            let Some(pid) = num_val_or_default(scope, opts, "pointerId", 0.0) else {
                return;
            };
            let Some(w) = num_val_or_default(scope, opts, "width", 1.0) else {
                return;
            };
            let Some(h) = num_val_or_default(scope, opts, "height", 1.0) else {
                return;
            };
            let Some(pr) = num_val_or_default(scope, opts, "pressure", 0.0) else {
                return;
            };
            let pt_k = v8_str(scope, "pointerType");
            let Some(pt_raw) = opts.get(scope, pt_k.into()) else {
                return;
            };
            let pt: Local<v8::Value> = if pt_raw.is_undefined() {
                v8_str(scope, "").into()
            } else {
                let Some(ps) = pt_raw.to_string(scope) else {
                    return;
                };
                ps.into()
            };
            let ip_k = v8_str(scope, "isPrimary");
            let Some(ip_raw) = opts.get(scope, ip_k.into()) else {
                return;
            };
            let ip = ip_raw.boolean_value(scope);
            let ipv = v8::Boolean::new(scope, ip);
            set_prop(scope, s, "pointerId", pid.into());
            set_prop(scope, s, "width", w.into());
            set_prop(scope, s, "height", h.into());
            set_prop(scope, s, "pressure", pr.into());
            set_prop(scope, s, "pointerType", pt);
            set_prop(scope, s, "isPrimary", ipv.into());
        }
    }
    rv.set(inst.into());
}

fn dispatch_pointer_capture_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_type: &str,
    id: Local<'_, v8::Value>,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(pe_ctor) =
        get_prop(tc, global, "PointerEvent").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let t = v8_str(tc, ev_type);
        let init = v8::Object::new(tc);
        set_prop(tc, init, "pointerId", id);
        if let Some(ev) = pe_ctor.new_instance(tc, &[t.into(), init.into()]) {
            let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_ptr_cap_for(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(map) =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        rv.set_null();
        return;
    };
    let id = args.get(0);
    let Some(el_v) = map.get(scope, id) else {
        rv.set_null();
        return;
    };
    let Ok(el) = Local::<v8::Object>::try_from(el_v) else {
        rv.set_null();
        return;
    };
    if !get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        let _ = map.delete(scope, id);
        rv.set_null();
        return;
    }
    rv.set(el_v);
}

unsafe extern "C" fn cb_ptr_cap_release(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(map) =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let id = args.get(0);
    let Some(el_v) = map.get(scope, id) else {
        return;
    };
    let Ok(el) = Local::<v8::Object>::try_from(el_v) else {
        return;
    };
    let _ = map.delete(scope, id);
    dispatch_pointer_capture_ev(scope, global, el, "lostpointercapture", id);
}

unsafe extern "C" fn cb_el_set_ptr_cap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Element",
        "setPointerCapture",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(map) =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let id = args.get(0);
    let this = args.this();
    let _ = map.set(scope, id, this.into());
    dispatch_pointer_capture_ev(scope, global, this, "gotpointercapture", id);
}

unsafe extern "C" fn cb_el_release_ptr_cap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Element",
        "releasePointerCapture",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(map) =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let id = args.get(0);
    if map
        .get(scope, id)
        .is_some_and(|v| v.strict_equals(args.this().into()))
    {
        let _ = call_global(scope, global, "__diting_pointerCaptureRelease", &[id]);
    }
}

unsafe extern "C" fn cb_el_has_ptr_cap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Element",
        "hasPointerCapture",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let has = read_patch_slot(scope, global, slot)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .and_then(|map| map.get(scope, args.get(0)))
        .is_some_and(|v| v.strict_equals(args.this().into()));
    rv.set_bool(has);
}

unsafe extern "C" fn cb_touch_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor Touch cannot be invoked without 'new'",
        );
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'Touch': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let opts_raw = args.get(0);
    let opts = if !opts_raw.is_null_or_undefined() {
        if let Ok(o) = Local::<v8::Object>::try_from(opts_raw) {
            o
        } else {
            throw_type_error(
                scope,
                "Failed to construct 'Touch': The provided value is not of type 'TouchInit'.",
            );
            return;
        }
    } else {
        throw_type_error(
            scope,
            "Failed to construct 'Touch': The provided value is not of type 'TouchInit'.",
        );
        return;
    };
    if let Some(s_v) = call_global(scope, global, "__diting_liftSlot", &[this.into()]) {
        if let Ok(s) = Local::<v8::Object>::try_from(s_v) {
            let Some(ident) = num_val_or_default(scope, opts, "identifier", 0.0) else {
                return;
            };
            let tk = v8_str(scope, "target");
            let Some(target_raw) = opts.get(scope, tk.into()) else {
                return;
            };
            let target = if target_raw.is_undefined() {
                v8::null(scope).into()
            } else {
                target_raw
            };
            let Some(cx) = num_or_default(scope, opts, "clientX", 0.0) else {
                return;
            };
            let Some(cy) = num_or_default(scope, opts, "clientY", 0.0) else {
                return;
            };
            let cx_v = v8::Number::new(scope, cx);
            let cy_v = v8::Number::new(scope, cy);
            let Some(sx_v) = num_val_or_default(scope, opts, "screenX", cx) else {
                return;
            };
            let Some(sy_v) = num_val_or_default(scope, opts, "screenY", cy) else {
                return;
            };
            let Some(px_v) = num_val_or_default(scope, opts, "pageX", cx) else {
                return;
            };
            let Some(py_v) = num_val_or_default(scope, opts, "pageY", cy) else {
                return;
            };
            let Some(rx) = num_val_or_default(scope, opts, "radiusX", 1.0) else {
                return;
            };
            let Some(ry) = num_val_or_default(scope, opts, "radiusY", 1.0) else {
                return;
            };
            let Some(ra) = num_val_or_default(scope, opts, "rotationAngle", 0.0) else {
                return;
            };
            let Some(fo) = num_val_or_default(scope, opts, "force", 0.0) else {
                return;
            };
            set_prop(scope, s, "identifier", ident.into());
            set_prop(scope, s, "target", target);
            set_prop(scope, s, "clientX", cx_v.into());
            set_prop(scope, s, "clientY", cy_v.into());
            set_prop(scope, s, "screenX", sx_v.into());
            set_prop(scope, s, "screenY", sy_v.into());
            set_prop(scope, s, "pageX", px_v.into());
            set_prop(scope, s, "pageY", py_v.into());
            set_prop(scope, s, "radiusX", rx.into());
            set_prop(scope, s, "radiusY", ry.into());
            set_prop(scope, s, "rotationAngle", ra.into());
            set_prop(scope, s, "force", fo.into());
        }
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_touch_list_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    throw_type_error(
        scope,
        "Failed to construct 'TouchList': Illegal constructor",
    );
}

unsafe extern "C" fn cb_touch_list_length_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let k = v8_str(scope, "diting#touch-list-len");
    let pk = v8::Private::for_api(scope, Some(k));
    let Some(v) = args.this().get_private(scope, pk).filter(|v| v.is_number()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    rv.set(v);
}

unsafe extern "C" fn cb_touch_list_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let k = v8_str(scope, "diting#touch-list-len");
    let pk = v8::Private::for_api(scope, Some(k));
    let Some(len_v) = args.this().get_private(scope, pk).filter(|v| v.is_number()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let pre = "Failed to execute 'item' on 'TouchList'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(idx_f) = unsigned_long(scope, args.get(0), pre) else {
        return;
    };
    let idx = idx_f as u32;
    let len = len_v.uint32_value(scope).unwrap_or(0);
    if idx < len {
        if let Some(v) = args.this().get_index(scope, idx) {
            if !v.is_undefined() {
                rv.set(v);
                return;
            }
        }
    }
    rv.set_null();
}

fn make_touch_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    raw: Option<Local<'s, v8::Value>>,
) -> Local<'s, v8::Value> {
    let obj = v8::Object::new(scope);
    if let Some(tl_proto) = proto_of(scope, global, "TouchList") {
        let _ = obj.set_prototype(scope, tl_proto.into());
    }
    let mut len: u32 = 0;
    if let Some(v) = raw.filter(|v| !v.is_null_or_undefined()) {
        if let Ok(arr) = Local::<v8::Array>::try_from(v) {
            len = arr.length();
            for i in 0..len {
                if let Some(el) = arr.get_index(scope, i) {
                    obj.set_index(scope, i, el);
                }
            }
        } else if let Ok(src) = Local::<v8::Object>::try_from(v) {
            let slen = get_prop(scope, src, "length")
                .and_then(|x| x.uint32_value(scope))
                .unwrap_or(0);
            len = slen;
            for i in 0..len {
                if let Some(el) = src.get_index(scope, i) {
                    obj.set_index(scope, i, el);
                }
            }
        }
    }
    let k = v8_str(scope, "diting#touch-list-len");
    let pk = v8::Private::for_api(scope, Some(k));
    let lv = v8::Integer::new_from_unsigned(scope, len);
    obj.set_private(scope, pk, lv.into());
    obj.into()
}

unsafe extern "C" fn cb_touch_event_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor TouchEvent cannot be invoked without 'new'",
        );
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'TouchEvent': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let type_arg = args.get(0);
    let opts_raw = args.get(1);
    let opts = if opts_raw.is_null_or_undefined() {
        v8::Object::new(scope)
    } else if let Ok(o) = Local::<v8::Object>::try_from(opts_raw) {
        o
    } else {
        throw_type_error(
            scope,
            "Failed to construct 'TouchEvent': The provided value is not of type 'TouchEventInit'.",
        );
        return;
    };
    let nt = args.new_target();
    let Some(inst_v) = reflect_construct(scope, global, "UIEvent", &[type_arg, opts.into()], nt)
    else {
        return;
    };
    let Ok(inst) = Local::<v8::Object>::try_from(inst_v) else {
        return;
    };
    let raw_touches = get_prop(scope, opts, "touches");
    let raw_target = get_prop(scope, opts, "targetTouches");
    let raw_changed = get_prop(scope, opts, "changedTouches");
    let touches = make_touch_list(scope, global, raw_touches);
    let target_touches = make_touch_list(scope, global, raw_target);
    let changed_touches = make_touch_list(scope, global, raw_changed);

    let rec = v8::Object::new(scope);
    set_prop(scope, rec, "touches", touches);
    set_prop(scope, rec, "targetTouches", target_touches);
    set_prop(scope, rec, "changedTouches", changed_touches);
    for key in ["altKey", "ctrlKey", "metaKey", "shiftKey"] {
        let b = get_prop(scope, opts, key).is_some_and(|v| v.boolean_value(scope));
        let bv = v8::Boolean::new(scope, b);
        set_prop(scope, rec, key, bv.into());
    }
    if let Some(evx) =
        get_prop(scope, global, "_evx").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, evx, "set", &[inst.into(), rec.into()]);
    }
    rv.set(inst.into());
}

pub fn install_pointer_touch(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    // 1. PointerEvent extends MouseEvent
    if let Some(pe_ctor) = make_ctor(scope, cb_pointer_event_ctor, "PointerEvent", 1, None) {
        let pe_proto = get_prop(scope, pe_ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        if let Some(me_ctor) = get_prop(scope, global, "MouseEvent") {
            let _ = pe_ctor.set_prototype(scope, me_ctor);
        }
        if let Some(me_proto) = proto_of(scope, global, "MouseEvent") {
            let _ = pe_proto.set_prototype(scope, me_proto.into());
        }
        set_prop(scope, global, "PointerEvent", pe_ctor.into());
        let props: Vec<Local<'_, v8::Value>> = [
            "pointerId",
            "width",
            "height",
            "pressure",
            "pointerType",
            "isPrimary",
        ]
        .iter()
        .map(|s| v8_str(scope, s).into())
        .collect();
        let arr = v8::Array::new_with_elements(scope, &props);
        let _ = call_global(scope, global, "_evxProps", &[pe_ctor.into(), arr.into()]);
    }

    // 2. Pointer capture on Element.prototype
    if let Some(el_proto) = proto_of(scope, global, "Element") {
        let has_spc =
            get_prop(scope, el_proto, "setPointerCapture").is_some_and(|v| v.boolean_value(scope));
        if !has_spc {
            let caps = v8::Map::new(scope);
            let slot = alloc_patch_slot(scope, global, caps.into());
            let smi = v8::Integer::new(scope, slot);
            set_prop(scope, global, "__diting_ptrCaps", caps.into());
            if let Some(f) = make_native_fn(
                scope,
                cb_ptr_cap_for,
                "__diting_pointerCaptureFor",
                1,
                Some(smi.into()),
            ) {
                set_prop(scope, global, "__diting_pointerCaptureFor", f.into());
            }
            if let Some(f) = make_native_fn(
                scope,
                cb_ptr_cap_release,
                "__diting_pointerCaptureRelease",
                1,
                Some(smi.into()),
            ) {
                set_prop(scope, global, "__diting_pointerCaptureRelease", f.into());
            }
            for (name, cb) in [
                ("setPointerCapture", cb_el_set_ptr_cap as RawCb),
                ("releasePointerCapture", cb_el_release_ptr_cap as RawCb),
                ("hasPointerCapture", cb_el_has_ptr_cap as RawCb),
            ] {
                if let Some(f) = make_native_fn(scope, cb, name, 1, Some(smi.into())) {
                    set_prop(scope, el_proto, name, f.into());
                    mark_native(scope, global, f.into());
                    super::finalize_ladders::mark_self_arity(scope, f, "Element", name, 1, false);
                }
            }
        }
    }

    // 3. Touch & TouchList
    if let Some(t_ctor) = make_ctor(scope, cb_touch_ctor, "Touch", 0, None) {
        set_prop(scope, global, "Touch", t_ctor.into());
    }
    if let Some(tl_ctor) = make_ctor(scope, cb_touch_list_ctor, "TouchList", 0, None) {
        if let Some(tl_proto) = get_prop(scope, tl_ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(lg) = make_native_fn(scope, cb_touch_list_length_get, "get length", 0, None)
            {
                let lk: Local<Name> = v8_str(scope, "length").into();
                define_accessor(scope, tl_proto, lk, Some(lg), None);
            }
            if let Some(itf) = make_native_fn(scope, cb_touch_list_item, "item", 1, None) {
                set_prop(scope, tl_proto, "item", itf.into());
                mark_native(scope, global, itf.into());
            }
        }
        set_prop(scope, global, "TouchList", tl_ctor.into());
    }

    // 4. TouchEvent extends UIEvent
    if let Some(te_ctor) = make_ctor(scope, cb_touch_event_ctor, "TouchEvent", 1, None) {
        let te_proto = get_prop(scope, te_ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        if let Some(ue_ctor) = get_prop(scope, global, "UIEvent") {
            let _ = te_ctor.set_prototype(scope, ue_ctor);
        }
        if let Some(ue_proto) = proto_of(scope, global, "UIEvent") {
            let _ = te_proto.set_prototype(scope, ue_proto.into());
        }
        set_prop(scope, global, "TouchEvent", te_ctor.into());
        let props: Vec<Local<'_, v8::Value>> = [
            "touches",
            "targetTouches",
            "changedTouches",
            "altKey",
            "ctrlKey",
            "metaKey",
            "shiftKey",
        ]
        .iter()
        .map(|s| v8_str(scope, s).into())
        .collect();
        let arr = v8::Array::new_with_elements(scope, &props);
        let _ = call_global(scope, global, "_evxRo", &[te_ctor.into(), arr.into()]);
    }

    push_hide_list(scope, global, "__diting_ptrCaps");
    push_hide_list(scope, global, "__diting_pointerCaptureFor");
    push_hide_list(scope, global, "__diting_pointerCaptureRelease");
}

pub(super) fn iframe_doc_is_fully_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> bool {
    let mut cur_doc = doc;
    for _ in 0..32 {
        if get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(cur_doc.into())) {
            return true;
        }
        let Some(el) = get_prop(scope, cur_doc, "_iframeEl")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return true;
        };
        if get_prop(scope, el, "_iframeDoc")
            .filter(|v| v.is_object() && !v.is_null())
            .is_some_and(|d| !d.strict_equals(cur_doc.into()))
        {
            return false;
        }
        let Some(parent_doc) = get_prop(scope, el, "ownerDocument")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return false;
        };
        let attached = if get_prop(scope, global, "document")
            .is_some_and(|d| d.strict_equals(parent_doc.into()))
        {
            get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope))
        } else {
            let mut cur = get_prop(scope, el, "parentNode");
            let mut ok = false;
            for _ in 0..512 {
                let Some(co) = cur.and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
                    break;
                };
                if co.strict_equals(parent_doc.into())
                    || get_prop(scope, co, "_isIframeDocRoot")
                        .is_some_and(|v| v.boolean_value(scope))
                {
                    ok = true;
                    break;
                }
                cur = get_prop(scope, co, "parentNode");
            }
            ok
        };
        if !attached {
            return false;
        }
        cur_doc = parent_doc;
    }
    false
}

pub(super) fn install_selection_on_handlers_overrides(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let install_one = |sc: &mut v8::PinScope<'_, '_>,
                       target: Local<'_, v8::Object>,
                       names: &[&str],
                       mode: i32,
                       ev_name: &str| {
        let Some(idx) = names.iter().position(|&n| n == ev_name) else {
            return;
        };
        let packed = (mode << 10) | (idx as i32);
        let data: Local<v8::Value> = v8::Integer::new(sc, packed).into();
        let prop = format!("on{ev_name}");
        let gname = format!("get {prop}");
        let sname = format!("set {prop}");
        let g = make_native_fn(sc, cb_on_handler_get, &gname, 0, Some(data));
        let s = make_native_fn(sc, cb_on_handler_set, &sname, 1, Some(data));
        let k: Local<Name> = v8_str(sc, &prop).into();
        define_accessor(sc, target, k, g, s);
    };
    for ev_name in ["selectstart", "selectionchange"] {
        if let Some(hp) = proto_of(scope, global, "HTMLElement") {
            install_one(scope, hp, GLOBAL_EVENT_NAMES, 0, ev_name);
        }
        if let Some(dp) = proto_of(scope, global, "Document") {
            install_one(scope, dp, GLOBAL_EVENT_NAMES, 1, ev_name);
        }
        install_one(scope, global, WINDOW_EVENT_NAMES, 2, ev_name);
    }
}

pub(super) fn has_active_pointer_captures(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    get_prop(scope, global, "__diting_ptrCaps")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .is_some_and(|m| m.size() > 0)
}

pub(super) fn release_pointer_capture_subtree(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
) {
    let Some(map) = get_prop(scope, global, "__diting_ptrCaps")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    if map.size() == 0 {
        return;
    }
    let arr = map.as_array(scope);
    let len = arr.length();
    let mut to_release: Vec<Local<v8::Value>> = Vec::new();
    let mut i = 0u32;
    while i + 1 < len {
        if let (Some(pid), Some(el_v)) = (arr.get_index(scope, i), arr.get_index(scope, i + 1)) {
            if let Ok(el) = Local::<v8::Object>::try_from(el_v) {
                if super::range_ops_d1n::is_shadow_including_descendant(scope, el, root) {
                    to_release.push(pid);
                }
            }
        }
        i += 2;
    }
    for pid in to_release {
        let _ = call_global(scope, global, "__diting_pointerCaptureRelease", &[pid]);
    }
}

pub(super) fn iframe_win_is_fully_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> bool {
    if win.strict_equals(global.into()) {
        return true;
    }
    if let Some(el) = super::iframe_proxy_d1n::unwrap_window_proxy_el(scope, global, win) {
        if let Some(doc) =
            get_prop(scope, el, "_iframeDoc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return iframe_doc_is_fully_active(scope, global, doc);
        }
        return get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope));
    }
    if get_prop(scope, win, "closed").is_some_and(|v| v.boolean_value(scope)) {
        return false;
    }
    if let Some(el) =
        get_prop(scope, win, "frameElement").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(cur_w) =
            get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let cur_proxy = get_prop(scope, el, "_iframeWinProxy");
            if !cur_w.strict_equals(win.into())
                && !cur_proxy.is_some_and(|p| p.strict_equals(win.into()))
            {
                return false;
            }
        }
    }
    if let Some(doc) =
        get_prop(scope, win, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if get_prop(scope, doc, "_iframeEl").is_some_and(|v| v.is_object() && !v.is_null()) {
            return iframe_doc_is_fully_active(scope, global, doc);
        }
    }
    super::iframe_proxy_d1n::is_iframe_win_live(scope, win)
}

pub(super) fn target_is_fully_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) -> bool {
    if target.strict_equals(global.into()) {
        return true;
    }
    let nt = get_prop(scope, target, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt > 0 {
        let doc = if nt == 9 {
            Some(target)
        } else {
            get_prop(scope, target, "ownerDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        };
        if let Some(d) = doc {
            if get_prop(scope, d, "_iframeEl").is_some_and(|v| v.is_object() && !v.is_null()) {
                return iframe_doc_is_fully_active(scope, global, d);
            }
        }
        return true;
    }
    if let Some(rw) =
        get_prop(scope, target, "_realmWin").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return iframe_win_is_fully_active(scope, global, rw);
    }
    if get_prop(scope, target, "frameElement").is_some_and(|v| v.is_object() && !v.is_null())
        || get_prop(scope, target, "_isIframeWin").is_some_and(|v| v.boolean_value(scope))
    {
        return iframe_win_is_fully_active(scope, global, target);
    }
    true
}
