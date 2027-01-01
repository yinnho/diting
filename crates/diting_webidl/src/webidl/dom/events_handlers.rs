//! GlobalEventHandlers `on*` belt and Pointer/Touch event family.
//!
//! Replaces:
//! - `on_handlers.js`
//! - `pointer_touch.js`

use crate::webidl::core::v8_util::{priv_call, priv_get_map, priv_get_obj, priv_set};
use std::sync::atomic::{AtomicBool, Ordering};
use v8::{self, Local, Name};

static ANY_PTR_CAPTURE_EVER: AtomicBool = AtomicBool::new(false);

use super::dom_shims_core::install_hidden_val;
use crate::webidl::core::convert::{long, throw_dom_exception, throw_type_error, unsigned_long};
use crate::webidl::core::value_families::{reflect_construct, require_args};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{RawCb, make_native_fn};
use crate::webidl::window::tail_chrome157::make_ctor;
use crate::webidl::window::tail_dom_canvas::{define_accessor, proto_of};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_on_handlers_deferred, cb_on_handler_get, cb_on_handler_set, cb_pointer_event_ctor,
    cb_ptr_cap_for, cb_ptr_cap_release, cb_el_set_ptr_cap, cb_el_release_ptr_cap,
    cb_el_has_ptr_cap, cb_touch_ctor, cb_touch_event_ctor, cb_touch_list_length_get,
    cb_touch_list_item,
);

use crate::webidl::core::v8_util::{
    as_arr, as_obj, evx_get, evx_set, mark_native_val as mark_native, prop_bool, prop_fn, prop_i32,
    prop_obj, prop_u32, set_prop_bool, webidl_cb,
};

// ============================================================================
// 1. on_handlers.js
// ============================================================================

#[rustfmt::skip]
const GLOBAL_EVENT_NAMES: &[&str] = &[
    "abort", "animationcancel", "animationend", "animationiteration", "animationstart",
    "auxclick", "beforeinput", "beforematch", "beforetoggle", "blur", "cancel", "canplay",
    "canplaythrough", "change", "click", "close", "contextlost", "contextmenu",
    "contextrestored", "copy", "cuechange", "cut", "dblclick", "drag", "dragend", "dragenter",
    "dragexit", "dragleave", "dragover", "dragstart", "drop", "durationchange", "emptied",
    "ended", "error", "focus", "focusin", "focusout", "formdata", "gotpointercapture", "input",
    "invalid", "keydown", "keypress", "keyup", "load", "loadeddata", "loadedmetadata",
    "loadstart", "lostpointercapture", "mousedown", "mouseenter", "mouseleave", "mousemove",
    "mouseout", "mouseover", "mouseup", "paste", "pause", "play", "playing", "pointercancel",
    "pointerdown", "pointerenter", "pointerleave", "pointermove", "pointerout", "pointerover",
    "pointerrawupdate", "pointerup", "progress", "ratechange", "reset", "resize", "scroll",
    "scrollend", "securitypolicyviolation", "seeked", "seeking", "select", "selectionchange",
    "selectstart", "slotchange", "stalled", "submit", "suspend", "timeupdate", "toggle",
    "touchcancel", "touchend", "touchmove", "touchstart", "transitioncancel", "transitionend",
    "transitionrun", "transitionstart", "volumechange", "waiting", "wheel",
];

#[rustfmt::skip]
const WINDOW_EVENT_NAMES: &[&str] = &[
    "abort", "afterprint", "animationcancel", "animationend", "animationiteration",
    "animationstart", "appinstalled", "auxclick", "beforeinput", "beforeinstallprompt",
    "beforematch", "beforeprint", "beforetoggle", "beforeunload", "beforexrselect", "blur",
    "cancel", "canplay", "canplaythrough", "change", "click", "close", "command",
    "contentvisibilityautostatechange", "contextlost", "contextmenu", "contextrestored",
    "cuechange", "dblclick", "devicemotion", "deviceorientation", "deviceorientationabsolute",
    "drag", "dragend", "dragenter", "dragleave", "dragover", "dragstart", "drop",
    "durationchange", "emptied", "ended", "error", "focus", "formdata", "gamepadconnected",
    "gamepaddisconnected", "gotpointercapture", "hashchange", "input", "invalid", "keydown",
    "keypress", "keyup", "languagechange", "load", "loadeddata", "loadedmetadata", "loadstart",
    "lostpointercapture", "message", "messageerror", "mousedown", "mouseenter", "mouseleave",
    "mousemove", "mouseout", "mouseover", "mouseup", "mousewheel", "offline", "online",
    "pagehide", "pagereveal", "pageshow", "pageswap", "pause", "play", "playing",
    "pointercancel", "pointerdown", "pointerenter", "pointerleave", "pointermove", "pointerout",
    "pointerover", "pointerrawupdate", "pointerup", "popstate", "progress", "ratechange",
    "rejectionhandled", "reset", "resize", "scroll", "scrollend", "scrollsnapchange",
    "scrollsnapchanging", "search", "securitypolicyviolation", "seeked", "seeking", "select",
    "selectionchange", "selectstart", "slotchange", "stalled", "storage", "submit", "suspend",
    "timeupdate", "toggle", "transitioncancel", "transitionend", "transitionrun",
    "transitionstart", "unhandledrejection", "unload", "volumechange", "waiting",
    "webkitanimationend", "webkitanimationiteration", "webkitanimationstart",
    "webkittransitionend", "wheel",
];

const TOUCH_EVENT_NAMES: &[&str] = &["touchstart", "touchmove", "touchend", "touchcancel"];

// packed data = (mode << 10) | idx
// mode 0: Element (__onHandlers, inlineFallback = true), GLOBAL_EVENT_NAMES[idx]
// mode 1: Document (__onHandlers, inlineFallback = false), GLOBAL_EVENT_NAMES[idx]
// mode 2: Window (__windowOnHandlers, inlineFallback = false), WINDOW_EVENT_NAMES[idx]
// mode 3: Window touch (__windowOnHandlers, inlineFallback = false), TOUCH_EVENT_NAMES[idx]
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
        3 => Some((
            mode,
            TOUCH_EVENT_NAMES.get(idx)?,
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
            crate::dom_wrapper::dom_node_nid(scope, this).is_some()
                && crate::webidl::core::value_families::is_instance_of_global(
                    scope,
                    global,
                    this.into(),
                    "Element",
                )
        }
        1 => {
            get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(this.into()))
                || (crate::webidl::core::value_families::is_instance_of_global(
                    scope,
                    global,
                    this.into(),
                    "Document",
                ) && (crate::dom_wrapper::dom_node_nid(scope, this).is_some()
                    || get_prop(scope, this, "_iframeEl")
                        .is_some_and(|v| !v.is_null_or_undefined())
                    || get_prop(scope, this, "_root").is_some_and(|v| !v.is_null_or_undefined())))
        }
        2 | 3 => {
            this.strict_equals(global.into())
                || crate::webidl::iframe::iframe_proxy::unwrap_window_proxy_el(scope, global, this)
                    .is_some()
                || prop_bool(scope, this, "_isIframeWin")
                || get_prop(scope, this, "frameElement")
                    .is_some_and(|v| v.is_object() && !v.is_null())
        }
        _ => true,
    };
    if !ok {
        crate::webidl::core::convert::throw_type_error(scope, "Illegal invocation");
    }
    ok
}

webidl_cb!(fn cb_on_handler_get(scope, args, mut rv) {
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
    if let Some(store) = prop_obj(scope, this, store_key)
        && store.has_own_property(scope, prop_k.into()) == Some(true)
            && let Some(v) = store.get(scope, prop_k.into()) {
                rv.set(v);
                return;
            }
    if inline_fb && prop_i32(scope, this, "nodeType") == Some(1)
        && let Some(v) = priv_call(
            scope,
            global,
            b"diting#g:resolveInlineHandler",
            &[this.into(), prop_k.into()],
        ) {
            rv.set(v);
            return;
        }
    rv.set_null();
});

webidl_cb!(fn cb_on_handler_set(scope, args) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let (mode, ev_name, store_key, _) = unpack_on_handler(packed)?;
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !check_on_handler_receiver(scope, global, this, mode) {
        return None;
    }
    let fn_arg = args.get(0);
    let stored: Local<'_, v8::Value> = if fn_arg.is_function() {
        crate::native::event_target::stamp_incumbent_on_handler(scope, fn_arg);
        fn_arg
    } else {
        v8::null(scope).into()
    };
    let store = match prop_obj(scope, this, store_key) {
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
});

fn install_on_handlers_on(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    names: &[&str],
    mode: i32,
) {
    for (idx, &ev_name) in names.iter().enumerate() {
        if (mode == 0 || mode == 1) && TOUCH_EVENT_NAMES.contains(&ev_name) {
            continue;
        }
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

/// Synchronize `ontouchstart`/`ontouchmove`/`ontouchend`/`ontouchcancel`
/// `GlobalEventHandlers` accessor properties across `window`,
/// `Document.prototype`, `HTMLElement.prototype`, and `Element.prototype`,
/// recording `diting#g:touchEnabled` on `global` for child iframe mirroring.
pub(crate) fn sync_touch_on_handlers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    enabled: bool,
) {
    let flag = v8::Boolean::new(scope, enabled);
    priv_set(scope, global, b"diting#g:touchEnabled", flag.into());

    let doc_proto = proto_of(scope, global, "Document");
    let html_proto = proto_of(scope, global, "HTMLElement");
    let el_proto = proto_of(scope, global, "Element");
    let svg_proto = proto_of(scope, global, "SVGElement");

    if !enabled {
        let mut targets: Vec<Local<'_, v8::Object>> = Vec::with_capacity(5);
        targets.push(global);
        for p in [doc_proto, html_proto, el_proto, svg_proto]
            .into_iter()
            .flatten()
        {
            targets.push(p);
        }
        for target in targets {
            for &ev_name in TOUCH_EVENT_NAMES {
                let prop_name = format!("on{ev_name}");
                let k = v8_str(scope, &prop_name);
                if target.has_own_property(scope, k.into()) == Some(true) {
                    let _ = target.delete(scope, k.into());
                }
            }
        }
        return;
    }

    install_on_handlers_on(scope, global, TOUCH_EVENT_NAMES, 3);
    let install_touch_subset =
        |sc: &mut v8::PinScope<'_, '_>, target: Local<'_, v8::Object>, mode: i32| {
            for &ev_name in TOUCH_EVENT_NAMES {
                let Some(idx) = GLOBAL_EVENT_NAMES.iter().position(|&n| n == ev_name) else {
                    continue;
                };
                let prop_name = format!("on{ev_name}");
                let k = v8_str(sc, &prop_name);
                if target.has_own_property(sc, k.into()) == Some(true) {
                    continue;
                }
                let packed = (mode << 10) | (idx as i32);
                let d = v8::Integer::new(sc, packed);
                let gn = format!("get {prop_name}");
                let sn = format!("set {prop_name}");
                let g = make_native_fn(sc, cb_on_handler_get, &gn, 0, Some(d.into()));
                let s = make_native_fn(sc, cb_on_handler_set, &sn, 1, Some(d.into()));
                let kn: Local<Name> = k.into();
                define_accessor(sc, target, kn, g, s);
            }
        };
    if let Some(p) = doc_proto {
        install_touch_subset(scope, p, 1);
    }
    if let Some(p) = html_proto {
        install_touch_subset(scope, p, 0);
    }
    if let Some(p) = el_proto {
        install_touch_subset(scope, p, 0);
    }
}

webidl_cb!(fn cb_on_handlers_deferred(scope, global, _) {
    if let Some(el_proto) = proto_of(scope, global, "Element") {
        install_on_handlers_on(scope, el_proto, GLOBAL_EVENT_NAMES, 0);
    }
    if let Some(doc_proto) = proto_of(scope, global, "Document") {
        install_on_handlers_on(scope, doc_proto, GLOBAL_EVENT_NAMES, 1);
    }
});

pub fn install_on_handlers_belt(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(cb) = make_native_fn(scope, cb_on_handlers_deferred, "", 0, None) {
        let _ = priv_call(scope, global, b"diting#g:domDeferred", &[cb.into()]);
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

webidl_cb!(fn cb_pointer_event_ctor(scope, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor PointerEvent cannot be invoked without 'new'",
        );
        return None;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'PointerEvent': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let type_arg = args.get(0);
    let opts_raw = args.get(1);
    let opts = if opts_raw.is_null_or_undefined() {
        v8::Object::new(scope)
    } else if let Some(o) = as_obj(opts_raw) {
        o
    } else {
        throw_type_error(
            scope,
            "Failed to construct 'PointerEvent': The provided value is not of type 'PointerEventInit'.",
        );
        return None;
    };
    let nt = args.new_target();
    let inst_v = reflect_construct(scope, global, "MouseEvent", &[type_arg, opts.into()], nt)?;
    let inst = as_obj(inst_v)?;
    let Some(s) = evx_get(scope, inst.into()) else {
        throw_type_error(scope, "Illegal invocation");
        return None;
    };
    let pid = num_val_or_default(scope, opts, "pointerId", 0.0)?;
    let w = num_val_or_default(scope, opts, "width", 1.0)?;
    let h = num_val_or_default(scope, opts, "height", 1.0)?;
    let pr = num_val_or_default(scope, opts, "pressure", 0.0)?;
    let pt_raw = get_prop(scope, opts, "pointerType")?;
    let pt: Local<v8::Value> = if pt_raw.is_undefined() {
        v8_str(scope, "").into()
    } else {
        let ps = pt_raw.to_string(scope)?;
        ps.into()
    };
    let ip_raw = get_prop(scope, opts, "isPrimary")?;
    let ip = ip_raw.boolean_value(scope);
    let ipv = v8::Boolean::new(scope, ip);
    set_prop(scope, s, "pointerId", pid.into());
    set_prop(scope, s, "width", w.into());
    set_prop(scope, s, "height", h.into());
    set_prop(scope, s, "pressure", pr.into());
    set_prop(scope, s, "pointerType", pt);
    set_prop(scope, s, "isPrimary", ipv.into());
    rv.set(inst.into());
});

fn ptr_cap_top_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
        .unwrap_or(global)
}

fn coerce_ptr_id<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
    prefix: &str,
) -> Option<Local<'s, v8::Value>> {
    let n = long(scope, val, prefix)?;
    Some(v8::Integer::new(scope, n).into())
}

fn dispatch_pointer_capture_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_type: &str,
    id: Local<'_, v8::Value>,
) {
    v8::tc_scope!(let tc, scope);
    let g_loc = Local::new(tc, global);
    let top_global = ptr_cap_top_global(tc, g_loc);
    let pe_ctor = priv_get_obj(tc, top_global, b"diting#g:inputNatives")
        .and_then(|nat| prop_fn(tc, nat, "PointerEvent"))
        .or_else(|| prop_fn(tc, top_global, "PointerEvent"));
    if let Some(pe_ctor) = pe_ctor {
        let iwin = prop_obj(tc, el, "ownerDocument")
            .or_else(|| prop_obj(tc, el, "_ownerDoc"))
            .and_then(|doc| priv_get_obj(tc, doc, b"diting#iframeEl"))
            .and_then(|ifr| priv_get_obj(tc, ifr, b"diting#iframeWin"));
        let target_win = iwin.unwrap_or(top_global);
        let t = v8_str(tc, ev_type);
        let init = v8::Object::new(tc);
        let tv = v8::Boolean::new(tc, true);
        set_prop(tc, init, "pointerId", id);
        set_prop(tc, init, "bubbles", tv.into());
        set_prop(tc, init, "composed", tv.into());
        set_prop(tc, init, "view", target_win.into());
        if let Some(ev) = pe_ctor.new_instance(tc, &[t.into(), init.into()]) {
            if let Some(st) = crate::native::event::state_of(tc, ev) {
                let tr = v8::Boolean::new(tc, true);
                st.set_index(tc, crate::native::event::S_TRUSTED, tr.into());
            }
            if let Some(w) = iwin {
                crate::webidl::iframe::iframe_proto::reproto_host_obj_to_iframe(
                    tc, top_global, w, ev,
                );
            }
            let disp_fn = iwin
                .and_then(|w| priv_get_obj(tc, w, b"diting#g:inputNatives"))
                .and_then(|nat| prop_fn(tc, nat, "dispatchEvent"))
                .or_else(|| {
                    priv_get_obj(tc, top_global, b"diting#g:inputNatives")
                        .and_then(|nat| prop_fn(tc, nat, "dispatchEvent"))
                });
            if let Some(df) = disp_fn {
                let _ = df.call(tc, el.into(), &[ev.into()]);
            } else {
                let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
            }
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

webidl_cb!(fn cb_ptr_cap_for(scope, global, args, mut rv) {
    let top = ptr_cap_top_global(scope, global);
    let Some(map) = priv_get_map(scope, top, b"diting#s:ptr_caps") else {
        rv.set_null();
        return;
    };
    let Some(id) = coerce_ptr_id(scope, args.get(0), "Failed to execute 'pointerCaptureFor'") else {
        return;
    };
    let Some(el_v) = map.get(scope, id) else {
        rv.set_null();
        return;
    };
    let Some(el) = as_obj(el_v) else {
        rv.set_null();
        return;
    };
    if !prop_bool(scope, el, "isConnected") {
        let _ = map.delete(scope, id);
        rv.set_null();
        return;
    }
    rv.set(el_v);
});

webidl_cb!(fn cb_ptr_cap_release(scope, global, args) -> Option<()> {
    let top = ptr_cap_top_global(scope, global);
    let map = priv_get_map(scope, top, b"diting#s:ptr_caps")?;
    let id = coerce_ptr_id(scope, args.get(0), "Failed to execute 'pointerCaptureRelease'")?;
    let el_v = map.get(scope, id)?;
    let el = as_obj(el_v)?;
    let _ = map.delete(scope, id);
    dispatch_pointer_capture_ev(scope, top, el, "lostpointercapture", id);
});

webidl_cb!(fn cb_el_set_ptr_cap(scope, args) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Element",
        "setPointerCapture",
    ) {
        return None;
    }
    let id = coerce_ptr_id(
        scope,
        args.get(0),
        "Failed to execute 'setPointerCapture' on 'Element'",
    )?;
    let this = args.this();
    if !prop_bool(scope, this, "isConnected") {
        throw_dom_exception(
            scope,
            "Failed to execute 'setPointerCapture' on 'Element': The element is not connected to a document.",
            "InvalidStateError",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let top = ptr_cap_top_global(scope, global);
    let map = priv_get_map(scope, top, b"diting#s:ptr_caps")?;
    if let Some(prev) = map.get(scope, id).and_then(as_obj) {
        if prev.strict_equals(this.into()) {
            return Some(());
        }
        let _ = map.delete(scope, id);
        dispatch_pointer_capture_ev(scope, top, prev, "lostpointercapture", id);
    }
    let _ = map.set(scope, id, this.into());
    ANY_PTR_CAPTURE_EVER.store(true, Ordering::Relaxed);
    dispatch_pointer_capture_ev(scope, top, this, "gotpointercapture", id);
});

webidl_cb!(fn cb_el_release_ptr_cap(scope, args) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Element",
        "releasePointerCapture",
    ) {
        return None;
    }
    let id = coerce_ptr_id(
        scope,
        args.get(0),
        "Failed to execute 'releasePointerCapture' on 'Element'",
    )?;
    let global = scope.get_current_context().global(scope);
    let top = ptr_cap_top_global(scope, global);
    let map = priv_get_map(scope, top, b"diting#s:ptr_caps")?;
    if map
        .get(scope, id)
        .is_some_and(|v| v.strict_equals(args.this().into()))
    {
        let _ = crate::webidl::core::v8_util::priv_call(
            scope,
            top,
            b"diting#g:pointerCaptureRelease",
            &[id],
        );
    }
});

webidl_cb!(fn cb_el_has_ptr_cap(scope, args, mut rv) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Element",
        "hasPointerCapture",
    ) {
        return;
    }
    let Some(id) = coerce_ptr_id(
        scope,
        args.get(0),
        "Failed to execute 'hasPointerCapture' on 'Element'",
    ) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let top = ptr_cap_top_global(scope, global);
    let has = priv_get_map(scope, top, b"diting#s:ptr_caps")
        .and_then(|map| map.get(scope, id))
        .is_some_and(|v| v.strict_equals(args.this().into()));
    rv.set_bool(has);
});

webidl_cb!(fn cb_touch_ctor(scope, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor Touch cannot be invoked without 'new'",
        );
        return None;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'Touch': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let this = args.this();
    let opts_raw = args.get(0);
    let opts = if !opts_raw.is_null_or_undefined() {
        if let Some(o) = as_obj(opts_raw) {
            o
        } else {
            throw_type_error(
                scope,
                "Failed to construct 'Touch': The provided value is not of type 'TouchInit'.",
            );
            return None;
        }
    } else {
        throw_type_error(
            scope,
            "Failed to construct 'Touch': The provided value is not of type 'TouchInit'.",
        );
        return None;
    };
    {
        let s = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this);
        {
            let ident = num_val_or_default(scope, opts, "identifier", 0.0)?;
            let target_raw = get_prop(scope, opts, "target")?;
            let target = if target_raw.is_undefined() {
                v8::null(scope).into()
            } else {
                target_raw
            };
            let cx = num_or_default(scope, opts, "clientX", 0.0)?;
            let cy = num_or_default(scope, opts, "clientY", 0.0)?;
            let cx_v = v8::Number::new(scope, cx);
            let cy_v = v8::Number::new(scope, cy);
            let sx_v = num_val_or_default(scope, opts, "screenX", cx)?;
            let sy_v = num_val_or_default(scope, opts, "screenY", cy)?;
            let px_v = num_val_or_default(scope, opts, "pageX", cx)?;
            let py_v = num_val_or_default(scope, opts, "pageY", cy)?;
            let rx = num_val_or_default(scope, opts, "radiusX", 1.0)?;
            let ry = num_val_or_default(scope, opts, "radiusY", 1.0)?;
            let ra = num_val_or_default(scope, opts, "rotationAngle", 0.0)?;
            let fo = num_val_or_default(scope, opts, "force", 0.0)?;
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
});

webidl_cb!(fn cb_touch_list_length_get(scope, args, mut rv) {
    let k = v8_str(scope, "diting#touch-list-len");
    let pk = v8::Private::for_api(scope, Some(k));
    let Some(v) = args.this().get_private(scope, pk).filter(|v| v.is_number()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    rv.set(v);
});

webidl_cb!(fn cb_touch_list_item(scope, args, mut rv) {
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
    if idx < len
        && let Some(v) = args.this().get_index(scope, idx)
            && !v.is_undefined() {
                rv.set(v);
                return;
            }
    rv.set_null();
});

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
        if let Some(arr) = as_arr(v) {
            len = arr.length();
            for i in 0..len {
                if let Some(el) = arr.get_index(scope, i) {
                    obj.set_index(scope, i, el);
                }
            }
        } else if let Some(src) = as_obj(v) {
            let slen = prop_u32(scope, src, "length").unwrap_or(0);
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

webidl_cb!(fn cb_touch_event_ctor(scope, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor TouchEvent cannot be invoked without 'new'",
        );
        return None;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'TouchEvent': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let type_arg = args.get(0);
    let opts_raw = args.get(1);
    let opts = if opts_raw.is_null_or_undefined() {
        v8::Object::new(scope)
    } else if let Some(o) = as_obj(opts_raw) {
        o
    } else {
        throw_type_error(
            scope,
            "Failed to construct 'TouchEvent': The provided value is not of type 'TouchEventInit'.",
        );
        return None;
    };
    let nt = args.new_target();
    let inst_v = reflect_construct(scope, global, "UIEvent", &[type_arg, opts.into()], nt)?;
    let inst = as_obj(inst_v)?;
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
        let b = prop_bool(scope, opts, key);
        set_prop_bool(scope, rec, key, b);
    }
    if let Some(st) = crate::native::event::state_of(scope, inst) {
        st.set_flag(crate::native::event::F_NO_EVX, false);
    }
    evx_set(scope, inst.into(), rec);
    rv.set(inst.into());
});

pub fn install_pointer_touch(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    // 1. PointerEvent extends MouseEvent
    if let Some(pe_ctor) = make_ctor(scope, cb_pointer_event_ctor, "PointerEvent", 1, None) {
        let pe_proto = prop_obj(scope, pe_ctor.into(), "prototype").unwrap();
        if let Some(me_ctor) = get_prop(scope, global, "MouseEvent") {
            let _ = pe_ctor.set_prototype(scope, me_ctor);
        }
        if let Some(me_proto) = proto_of(scope, global, "MouseEvent") {
            let _ = pe_proto.set_prototype(scope, me_proto.into());
        }
        set_prop(scope, global, "PointerEvent", pe_ctor.into());
        super::event_classes::install_evx_accessors(
            scope,
            pe_ctor.into(),
            &[
                "pointerId",
                "width",
                "height",
                "pressure",
                "pointerType",
                "isPrimary",
            ],
            true,
        );
    }

    // 2. Pointer capture on Element.prototype
    if let Some(el_proto) = proto_of(scope, global, "Element") {
        let has_spc = prop_bool(scope, el_proto, "setPointerCapture");
        if !has_spc {
            let caps = v8::Map::new(scope);
            priv_set(scope, global, b"diting#s:ptr_caps", caps.into());
            if let Some(f) = make_native_fn(scope, cb_ptr_cap_for, "pointerCaptureFor", 1, None) {
                priv_set(scope, global, b"diting#g:pointerCaptureFor", f.into());
                crate::webidl::core::v8_util::cdp_ns_set(
                    scope,
                    global,
                    "pointerCaptureFor",
                    f.into(),
                );
            }
            if let Some(f) =
                make_native_fn(scope, cb_ptr_cap_release, "pointerCaptureRelease", 1, None)
            {
                priv_set(scope, global, b"diting#g:pointerCaptureRelease", f.into());
                crate::webidl::core::v8_util::cdp_ns_set(
                    scope,
                    global,
                    "pointerCaptureRelease",
                    f.into(),
                );
            }
            for (name, cb) in [
                ("setPointerCapture", cb_el_set_ptr_cap as RawCb),
                ("releasePointerCapture", cb_el_release_ptr_cap as RawCb),
                ("hasPointerCapture", cb_el_has_ptr_cap as RawCb),
            ] {
                if let Some(f) = make_native_fn(scope, cb, name, 1, None) {
                    set_prop(scope, el_proto, name, f.into());
                    mark_native(scope, global, f.into());
                }
            }
        }
    }

    // 3. Touch & TouchList
    if let Some(t_ctor) = make_ctor(scope, cb_touch_ctor, "Touch", 0, None) {
        set_prop(scope, global, "Touch", t_ctor.into());
    }
    let _cb_d_0: v8::Local<v8::Value> =
        crate::webidl::core::v8_util::istr(scope, b"TouchList").into();
    if let Some(tl_ctor) = make_ctor(
        scope,
        crate::webidl::core::v8_util::cb_illegal_ctor_named,
        "TouchList",
        0,
        Some(_cb_d_0),
    ) {
        if let Some(tl_proto) = prop_obj(scope, tl_ctor.into(), "prototype") {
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
        let te_proto = prop_obj(scope, te_ctor.into(), "prototype").unwrap();
        if let Some(ue_ctor) = get_prop(scope, global, "UIEvent") {
            let _ = te_ctor.set_prototype(scope, ue_ctor);
        }
        if let Some(ue_proto) = proto_of(scope, global, "UIEvent") {
            let _ = te_proto.set_prototype(scope, ue_proto.into());
        }
        set_prop(scope, global, "TouchEvent", te_ctor.into());
        super::event_classes::install_evx_accessors(
            scope,
            te_ctor.into(),
            &[
                "touches",
                "targetTouches",
                "changedTouches",
                "altKey",
                "ctrlKey",
                "metaKey",
                "shiftKey",
            ],
            false,
        );
    }
}

pub(crate) fn is_window_event_name(ty: &str) -> bool {
    WINDOW_EVENT_NAMES.binary_search(&ty).is_ok()
}

pub(crate) fn iframe_doc_is_fully_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> bool {
    if let Some(active) = crate::dom_wrapper::iframe_fast_doc_is_fully_active(scope, doc) {
        return active;
    }
    let main_doc = crate::dom_wrapper::cached_main_doc_fast(scope)
        .map(Local::<v8::Value>::from)
        .or_else(|| get_prop(scope, global, "document"));
    let k_unloading = crate::webidl::core::v8_util::istr(scope, b"_iframeUnloading");
    let mut cur_doc = doc;
    for _ in 0..32 {
        if main_doc.is_some_and(|d| d.strict_equals(cur_doc.into())) {
            return true;
        }
        let Some(el) = priv_get_obj(scope, cur_doc, b"diting#iframeEl") else {
            return true;
        };
        if el
            .get(scope, k_unloading.into())
            .is_some_and(|v| v.boolean_value(scope))
        {
            return true;
        }
        if crate::webidl::core::v8_util::priv_get_bool(scope, el, b"diting#isAuxPopup") {
            return !priv_get_obj(scope, el, b"diting#iframeWin")
                .is_some_and(|w| prop_bool(scope, w, "closed"));
        }
        if crate::webidl::core::v8_util::priv_get(scope, el, b"diting#iframeDoc")
            .filter(|v| v.is_object() && !v.is_null())
            .is_some_and(|d| !d.strict_equals(cur_doc.into()))
        {
            return false;
        }
        // Fast pure-Rust check for direct child <iframe> connected in the main DomTree.
        if let Some((el_nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
            && el_nid >= 0
            && crate::webidl::core::v8_util::owner_doc_get(scope, el.into()).is_none()
            && crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.is_connected(el_nid))
                == Some(true)
        {
            return true;
        }
        let Some(parent_doc) = prop_obj(scope, el, "ownerDocument") else {
            return false;
        };
        let attached = if main_doc.is_some_and(|d| d.strict_equals(parent_doc.into())) {
            prop_bool(scope, el, "isConnected")
        } else {
            let mut cur = get_prop(scope, el, "parentNode");
            let mut ok = false;
            for _ in 0..512 {
                let Some(co) = cur.and_then(as_obj) else {
                    break;
                };
                if co.strict_equals(parent_doc.into()) || prop_bool(scope, co, "_isIframeDocRoot") {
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

pub(crate) fn install_selection_on_handlers_overrides(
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

pub(crate) fn has_active_pointer_captures(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    if !ANY_PTR_CAPTURE_EVER.load(Ordering::Relaxed) {
        return false;
    }
    let g_loc = Local::new(scope, global);
    let top = ptr_cap_top_global(scope, g_loc);
    priv_get_map(scope, top, b"diting#s:ptr_caps").is_some_and(|m| m.size() > 0)
}

fn doc_is_or_within(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    ancestor_doc: Local<'_, v8::Object>,
) -> bool {
    let mut cur = Local::new(scope, doc);
    for _ in 0..32 {
        if cur.strict_equals(ancestor_doc.into()) {
            return true;
        }
        let Some(next) = priv_get_obj(scope, cur, b"diting#iframeEl").and_then(|ifr| {
            prop_obj(scope, ifr, "_ownerDoc").or_else(|| prop_obj(scope, ifr, "ownerDocument"))
        }) else {
            return false;
        };
        if next.strict_equals(cur.into()) {
            return false;
        }
        cur = next;
    }
    false
}

pub(crate) fn release_pointer_capture_for_doc(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    old_doc: Local<'_, v8::Object>,
) {
    if !ANY_PTR_CAPTURE_EVER.load(Ordering::Relaxed) {
        return;
    }
    v8::tc_scope!(let tc, scope);
    let Some(map) = priv_get_map(tc, top_global, b"diting#s:ptr_caps") else {
        return;
    };
    if map.size() == 0 {
        return;
    }
    let arr = map.as_array(tc);
    let len = arr.length();
    let mut to_delete: Vec<Local<v8::Value>> = Vec::new();
    let mut i = 0u32;
    while i + 1 < len {
        if let (Some(pid), Some(el_v)) = (arr.get_index(tc, i), arr.get_index(tc, i + 1))
            && let Some(el) = as_obj(el_v)
            && let Some(doc) =
                prop_obj(tc, el, "_ownerDoc").or_else(|| prop_obj(tc, el, "ownerDocument"))
            && doc_is_or_within(tc, doc, old_doc)
        {
            to_delete.push(pid);
        }
        i += 2;
    }
    for pid in to_delete {
        let _ = map.delete(tc, pid);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

pub(crate) fn release_pointer_capture_subtree(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
) {
    if !ANY_PTR_CAPTURE_EVER.load(Ordering::Relaxed) {
        return;
    }
    let g_loc = Local::new(scope, global);
    let top = ptr_cap_top_global(scope, g_loc);
    let Some(map) = priv_get_map(scope, top, b"diting#s:ptr_caps") else {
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
        if let (Some(pid), Some(el_v)) = (arr.get_index(scope, i), arr.get_index(scope, i + 1))
            && let Some(el) = as_obj(el_v)
            && super::range_ops::is_shadow_including_descendant(scope, el, root)
        {
            to_release.push(pid);
        }
        i += 2;
    }
    for pid in to_release {
        let _ = crate::webidl::core::v8_util::priv_call(
            scope,
            top,
            b"diting#g:pointerCaptureRelease",
            &[pid],
        );
    }
}

/// Pure-Rust zero-`Object::Get` / zero-`priv_get` fully-active check for
/// `WindowProxy`, `_IframeWindow`, and child `v8::Context` globals (`JSGlobalProxy`).
/// Returns `Some(true)` only when provably live & connected to main document;
/// returns `None` to fall back to the full JS/DOM slow path.
#[inline]
fn iframe_win_is_fully_active_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<bool> {
    if win.strict_equals(global.into()) {
        return Some(true);
    }
    if win.is_proxy() {
        return crate::webidl::iframe::iframe_proxy::fast_window_proxy_active_and_win(scope, win)
            .map(|(active, _)| active);
    }
    let backing = match crate::dom_wrapper::iframe_fast_unwrap_win(scope, win) {
        crate::dom_wrapper::UnwrapWinLookup::Unwrapped(w) => w,
        crate::dom_wrapper::UnwrapWinLookup::AlreadyBackingWin => Local::new(scope, win),
        crate::dom_wrapper::UnwrapWinLookup::Fallback => return None,
    };
    if backing.strict_equals(global.into()) {
        return Some(true);
    }
    let rid = crate::dom_wrapper::iframe_fast_win_realm_id(scope, backing)?;
    let doc = crate::dom_wrapper::iframe_fast_doc_for_rid(scope, rid)?;
    if crate::dom_wrapper::iframe_fast_doc_win(scope, doc)
        .is_some_and(|dw| dw.strict_equals(backing.into()))
        && crate::dom_wrapper::iframe_fast_doc_is_fully_active(scope, doc) == Some(true)
    {
        return Some(true);
    }
    None
}

pub(crate) fn iframe_win_is_fully_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> bool {
    if let Some(active) = iframe_win_is_fully_active_fast(scope, global, win) {
        return active;
    }
    if win.is_proxy()
        && let Some(el) =
            crate::webidl::iframe::iframe_proxy::unwrap_window_proxy_el(scope, global, win)
    {
        if let Some(doc) = prop_obj(scope, el, "_iframeDoc") {
            return iframe_doc_is_fully_active(scope, global, doc);
        }
        return prop_bool(scope, el, "isConnected") || prop_bool(scope, el, "_iframeUnloading");
    }
    let win =
        crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, Local::new(scope, win));
    if win.strict_equals(global.into()) {
        return true;
    }
    if prop_bool(scope, win, "closed") {
        return false;
    }
    if let Some(el) = prop_obj(scope, win, "frameElement")
        && let Some(cur_w) = prop_obj(scope, el, "_iframeWin")
    {
        let cur_proxy = get_prop(scope, el, "_iframeWinProxy");
        if !cur_w.strict_equals(win.into())
            && !cur_proxy.is_some_and(|p| p.strict_equals(win.into()))
        {
            return false;
        }
    }
    if let Some(doc) = prop_obj(scope, win, "document")
        && get_prop(scope, doc, "_iframeEl").is_some_and(|v| v.is_object() && !v.is_null())
    {
        return iframe_doc_is_fully_active(scope, global, doc);
    }
    crate::webidl::iframe::iframe_proxy::is_iframe_win_live(scope, win)
}

pub(crate) fn target_is_fully_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) -> bool {
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return true;
    }
    if target.strict_equals(global.into()) {
        return true;
    }
    let fast_obj = if target.is_proxy() {
        if let Some((active, _)) =
            crate::webidl::iframe::iframe_proxy::fast_window_proxy_active_and_win(scope, target)
        {
            return active;
        }
        crate::webidl::core::dispatch::unwrap_platform_proxy(scope, target)
    } else {
        Some(target)
    };
    if let Some(fo) = fast_obj
        && let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(fo)
    {
        // fast-path: packed DOM wrappers (including unwrapped `<form>`/`<select>` proxies)
        // bypass JS `nodeType`/`ownerDocument`, falling back to `ownerDocument` / `prop_i32("nodeType")` below.
        if (brand & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0 {
            if let Some(active) = crate::dom_wrapper::iframe_fast_doc_is_fully_active(scope, fo) {
                return active;
            }
        } else {
            if let Some(active) = crate::dom_wrapper::iframe_fast_node_is_fully_active(scope, nid) {
                return active;
            }
            let pk = crate::webidl::core::v8_util::priv_key_bytes(
                scope,
                crate::webidl::core::v8_util::PRIV_OWNER_DOC,
            );
            if let Some(d) = fo.get_private(scope, pk).and_then(as_obj) {
                if let Some(active) = crate::dom_wrapper::iframe_fast_doc_is_fully_active(scope, d)
                {
                    return active;
                }
                if priv_get_obj(scope, d, b"diting#iframeEl").is_some() {
                    return iframe_doc_is_fully_active(scope, global, d);
                }
                return true;
            }
            let rid = crate::dom_wrapper::node_creation_realm(scope, nid);
            if rid != 0
                && let Some(d) = crate::dom_wrapper::iframe_fast_doc_for_rid(scope, rid)
                && let Some(active) = crate::dom_wrapper::iframe_fast_doc_is_fully_active(scope, d)
            {
                return active;
            }
            if let Some(d) = prop_obj(scope, target, "ownerDocument")
                && get_prop(scope, d, "_iframeEl").is_some_and(|v| v.is_object() && !v.is_null())
            {
                return iframe_doc_is_fully_active(scope, global, d);
            }
            return true;
        }
    } else if !target.is_proxy() {
        if let Some(active) = crate::dom_wrapper::iframe_fast_doc_is_fully_active(scope, target) {
            return active;
        }
        if let Some(active) = iframe_win_is_fully_active_fast(scope, global, target) {
            return active;
        }
    }
    let nt = prop_i32(scope, target, "nodeType").unwrap_or(0);
    if nt > 0 {
        let doc = if nt == 9 {
            Some(target)
        } else {
            prop_obj(scope, target, "ownerDocument")
        };
        if let Some(d) = doc
            && get_prop(scope, d, "_iframeEl").is_some_and(|v| v.is_object() && !v.is_null())
        {
            return iframe_doc_is_fully_active(scope, global, d);
        }
        return true;
    }
    if let Some(rw) = prop_obj(scope, target, "_realmWin") {
        return iframe_win_is_fully_active(scope, global, rw);
    }
    if let Some(cw) =
        crate::webidl::iframe::iframe_context::object_iframe_win(scope, global, target)
    {
        return iframe_win_is_fully_active(scope, global, cw);
    }
    if get_prop(scope, target, "frameElement").is_some_and(|v| v.is_object() && !v.is_null())
        || prop_bool(scope, target, "_isIframeWin")
    {
        return iframe_win_is_fully_active(scope, global, target);
    }
    true
}
