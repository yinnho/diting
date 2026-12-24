//! Native Event subclass ladder (`UIEvent`, `MouseEvent`, `KeyboardEvent`, `FocusEvent`,
//! `InputEvent`, `ErrorEvent`, `WheelEvent`, `CompositionEvent`, `PopStateEvent`, `HashChangeEvent`,
//! `MessageEvent`, `CloseEvent`, `ClipboardEvent`, `SubmitEvent`, `ToggleEvent`, `PromiseRejectionEvent`)
//! plus private-slot event accessors and Deno unhandled-rejection routing.
//!
//! Replaces: `event_classes.js`

use crate::webidl::core::v8_helpers::rv_opt;
use v8::{self, FunctionCallbackArguments, Local};

use super::dom_wrap_sel::{def_acc_data, mk_ctor, mk_fn};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_evx_prop_get, cb_evx_prop_set,
    cb_unhandled_rejection, cb_handled_rejection, cb_ev_sub_ctor, cb_init_ui_event,
    cb_init_mouse_event, cb_mouse_xy_get, cb_init_kbd_comp_event,
);

use crate::webidl::core::v8_util::{
    as_arr, as_obj, evx_get, evx_set, prop_bool, prop_f64, prop_fn, prop_obj, set_prop_bool,
    set_prop_str, webidl_cb,
};

fn evx_lookup_or_throw<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let got = evx_get(scope, this.into());
    if got.is_none() {
        throw_type_error(scope, "Illegal invocation");
    }
    got
}

webidl_cb!(fn cb_evx_prop_get(scope, args, mut rv) -> Option<()> {
    let s = evx_lookup_or_throw(scope, args.this())?;
    rv_opt(&mut rv, s.get(scope, args.data()));
});

webidl_cb!(fn cb_evx_prop_set(scope, args) -> Option<()> {
    let s = evx_lookup_or_throw(scope, args.this())?;
    s.set(scope, args.data(), args.get(0));
});

pub(crate) fn install_evx_accessors(
    scope: &mut v8::PinScope<'_, '_>,
    ctor: Local<'_, v8::Object>,
    keys: &[&str],
    writable: bool,
) {
    let Some(proto) = prop_obj(scope, ctor, "prototype") else {
        return;
    };
    for &k in keys {
        let d: Local<v8::Value> = v8_str(scope, k).into();
        def_acc_data(
            scope,
            proto,
            k,
            cb_evx_prop_get,
            if writable {
                Some(cb_evx_prop_set)
            } else {
                None
            },
            Some(d),
        );
    }
}

// =========================================================================
// Unhandled / handled promise rejection routing
// =========================================================================

fn rejection_dispatch_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    promise: Local<'_, v8::Value>,
) -> Local<'s, v8::Object> {
    if let Some(po) = as_obj(promise) {
        if let Some(iwin) =
            crate::webidl::core::v8_util::priv_get_obj(scope, po, b"diting#promiseRealmWin")
        {
            if !iwin.strict_equals(global.into()) {
                return crate::webidl::iframe::iframe_proxy::event_target_for_iframe_win(
                    scope, global, iwin,
                );
            }
        }
        if let Some(pctx) = po.get_creation_context(scope) {
            let pg = pctx.global(scope);
            if !pg.strict_equals(global.into()) {
                if let Some(iwin) =
                    crate::webidl::iframe::iframe_context::win_for_child_global(scope, pg)
                {
                    return crate::webidl::iframe::iframe_proxy::event_target_for_iframe_win(
                        scope, global, iwin,
                    );
                }
            }
        }
    }
    global
}

webidl_cb!(fn cb_unhandled_rejection(scope, global, args, mut rv) {
    let promise = args.get(0);
    let reason = args.get(1);
    let target = rejection_dispatch_target(scope, global, promise);
    if let Some(pre) = prop_fn(scope, global, "PromiseRejectionEvent") {
        let init = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        set_prop(scope, init, "promise", promise);
        set_prop(scope, init, "reason", reason);
        set_prop(scope, init, "cancelable", tv.into());
        let ty = v8_str(scope, "unhandledrejection");
        if let Some(ev) = pre.new_instance(scope, &[ty.into(), init.into()]) {
            let _ = call_method(scope, target, "dispatchEvent", &[ev.into()]);
            let dp = prop_bool(scope, ev, "defaultPrevented");
            if !dp {
                if let Some(cons) = prop_obj(scope, global, "console") {
                    let msg = v8_str(scope, "Uncaught (in promise)");
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(tc, cons, "error", &[msg.into(), reason]);
                }
            }
        }
    }
    rv.set_bool(true);
});

webidl_cb!(fn cb_handled_rejection(scope, global, args) {
    let promise = args.get(0);
    let reason = args.get(1);
    let target = rejection_dispatch_target(scope, global, promise);
    if let Some(pre) = prop_fn(scope, global, "PromiseRejectionEvent") {
        let init = v8::Object::new(scope);
        set_prop(scope, init, "promise", promise);
        set_prop(scope, init, "reason", reason);
        let ty = v8_str(scope, "rejectionhandled");
        if let Some(ev) = pre.new_instance(scope, &[ty.into(), init.into()]) {
            let _ = call_method(scope, target, "dispatchEvent", &[ev.into()]);
        }
    }
});

// =========================================================================
// Event subclass constructors (Reflect.construct(Event, [t, o], newTarget))
// =========================================================================
// Kinds:
//  0: UIEvent
//  1: MouseEvent
//  2: KeyboardEvent
//  3: FocusEvent
//  4: InputEvent
//  5: ErrorEvent
//  6: WheelEvent
//  7: CompositionEvent
//  8: PopStateEvent
//  9: HashChangeEvent
// 10: MessageEvent
// 11: CloseEvent
// 12: ClipboardEvent
// 13: SubmitEvent
// 14: ToggleEvent
// 15: PromiseRejectionEvent

fn opt_or_null<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    o: Option<Local<'s, v8::Object>>,
    k: &str,
) -> Local<'s, v8::Value> {
    o.and_then(|obj| get_prop(scope, obj, k))
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::null(scope).into())
}

fn opt_or_zero<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    o: Option<Local<'s, v8::Object>>,
    k: &str,
) -> Local<'s, v8::Value> {
    o.and_then(|obj| get_prop(scope, obj, k))
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::Integer::new(scope, 0).into())
}

fn opt_or_empty<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    o: Option<Local<'s, v8::Object>>,
    k: &str,
) -> Local<'s, v8::Value> {
    if let Some(v) = o
        .and_then(|obj| get_prop(scope, obj, k))
        .filter(|v| !v.is_undefined())
    {
        if let Some(s) = v.to_string(scope) {
            return s.into();
        }
    }
    v8_str(scope, "").into()
}

fn opt_bool<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    o: Option<Local<'s, v8::Object>>,
    k: &str,
) -> Local<'s, v8::Value> {
    let b = o
        .and_then(|obj| get_prop(scope, obj, k))
        .is_some_and(|v| v.boolean_value(scope));
    v8::Boolean::new(scope, b).into()
}

webidl_cb!(fn cb_ev_sub_ctor(scope, args, mut rv) -> Option<()> {
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct event: Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }

    // FormDataEvent requires `init` with `'formData' in Object(init)`
    if kind == 16 {
        if args.length() < 2 {
            let argc = args.length();
            let msg = format!(
                "Failed to construct 'FormDataEvent': 2 arguments required, but only {argc} present."
            );
            throw_type_error(scope, &msg);
            return None;
        }
        let init_v = args.get(1);
        let fd_v = (!init_v.is_null_or_undefined())
            .then(|| init_v.to_object(scope))
            .flatten()
            .and_then(|obj| get_prop(scope, obj, "formData"))
            .filter(|v| !v.is_null_or_undefined());
        let is_fd = fd_v.is_some_and(|v| {
            prop_obj(scope, global, "FormData")
                .and_then(|c| as_obj(v).and_then(|o| o.instance_of(scope, c)))
                .unwrap_or(false)
        });
        if !is_fd {
            throw_type_error(
                scope,
                "Failed to construct 'FormDataEvent': Failed to read the 'formData' property from 'FormDataEventInit': Required member is undefined.",
            );
            return None;
        }
    }

    // PromiseRejectionEvent requires `init` with `'promise' in Object(init)`
    if kind == 15 {
        let init_v = args.get(1);
        let has_promise = args.length() >= 2 && !init_v.is_null_or_undefined() && {
            let pk = v8_str(scope, "promise");
            if let Some(obj) = init_v.to_object(scope) {
                obj.has(scope, pk.into()).unwrap_or(false)
            } else {
                false
            }
        };
        if !has_promise {
            throw_type_error(
                scope,
                "Failed to construct 'PromiseRejectionEvent': required member promise is undefined.",
            );
            return None;
        }
    }

    let t = args.get(0);
    let o_raw = args.get(1);
    let o_arg: Local<v8::Value> = if o_raw.is_undefined() || (kind == 8 && o_raw.is_null()) {
        v8::Object::new(scope).into()
    } else {
        o_raw
    };
    let o = as_obj(o_arg);

    let (Some(refl), Some(ev_ctor)) = (
        prop_obj(scope, global, "Reflect"),
        get_prop(scope, global, "Event"),
    ) else {
        return None;
    };
    let call_arr = v8::Array::new(scope, 2);
    call_arr.set_index(scope, 0, t);
    call_arr.set_index(scope, 1, o_arg);
    let new_target = args.new_target();
    let inst = call_method(
        scope,
        refl,
        "construct",
        &[ev_ctor, call_arr.into(), new_target],
    )
    .and_then(as_obj)?;

    let s = v8::Object::new(scope);
    let mut set_s = true;
    match kind {
        0 => {
            let v = opt_or_null(scope, o, "view");
            let d = opt_or_zero(scope, o, "detail");
            set_prop(scope, s, "view", v);
            set_prop(scope, s, "detail", d);
        }
        1 | 6 => {
            for k in ["view", "relatedTarget"] {
                let v = opt_or_null(scope, o, k);
                set_prop(scope, s, k, v);
            }
            for k in [
                "detail", "screenX", "screenY", "clientX", "clientY", "button", "buttons",
            ] {
                let v = opt_or_zero(scope, o, k);
                set_prop(scope, s, k, v);
            }
            for k in ["ctrlKey", "altKey", "shiftKey", "metaKey"] {
                let v = opt_bool(scope, o, k);
                set_prop(scope, s, k, v);
            }
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, s, "offsetX", z.into());
            set_prop(scope, s, "offsetY", z.into());
            if kind == 6 {
                for k in ["deltaX", "deltaY", "deltaZ", "deltaMode"] {
                    let v = opt_or_zero(scope, o, k);
                    set_prop(scope, s, k, v);
                }
            }
        }
        2 => {
            let v = opt_or_null(scope, o, "view");
            set_prop(scope, s, "view", v);
            for k in ["detail", "location", "keyCode", "charCode", "which"] {
                let val = opt_or_zero(scope, o, k);
                set_prop(scope, s, k, val);
            }
            for k in ["key", "code"] {
                let val = opt_or_empty(scope, o, k);
                set_prop(scope, s, k, val);
            }
            for k in ["ctrlKey", "altKey", "shiftKey", "metaKey", "repeat"] {
                let val = opt_bool(scope, o, k);
                set_prop(scope, s, k, val);
            }
        }
        3 => {
            let v = opt_or_null(scope, o, "view");
            let d = opt_or_zero(scope, o, "detail");
            let rt = opt_or_null(scope, o, "relatedTarget");
            set_prop(scope, s, "view", v);
            set_prop(scope, s, "detail", d);
            set_prop(scope, s, "relatedTarget", rt);
        }
        4 => {
            let v = opt_or_null(scope, o, "view");
            let d = opt_or_zero(scope, o, "detail");
            let data = opt_or_null(scope, o, "data");
            let it = opt_or_empty(scope, o, "inputType");
            set_prop(scope, s, "view", v);
            set_prop(scope, s, "detail", d);
            set_prop(scope, s, "data", data);
            set_prop(scope, s, "inputType", it);
        }
        5 => {
            let msg = opt_or_empty(scope, o, "message");
            let fn_ = opt_or_empty(scope, o, "filename");
            let ln = opt_or_zero(scope, o, "lineno");
            let cn = opt_or_zero(scope, o, "colno");
            let err = opt_or_null(scope, o, "error");
            set_prop(scope, s, "message", msg);
            set_prop(scope, s, "filename", fn_);
            set_prop(scope, s, "lineno", ln);
            set_prop(scope, s, "colno", cn);
            set_prop(scope, s, "error", err);
        }
        7 => {
            let v = opt_or_null(scope, o, "view");
            let d = opt_or_zero(scope, o, "detail");
            let data = opt_or_empty(scope, o, "data");
            set_prop(scope, s, "view", v);
            set_prop(scope, s, "detail", d);
            set_prop(scope, s, "data", data);
        }
        8 => {
            let sk = v8_str(scope, "state");
            let st = o
                .filter(|obj| obj.has(scope, sk.into()).unwrap_or(false))
                .and_then(|obj| obj.get(scope, sk.into()))
                .unwrap_or_else(|| v8::null(scope).into());
            set_prop(scope, s, "state", st);
        }
        10 => {
            let keep_undef = o
                .and_then(|obj| get_prop(scope, obj, "__rawUndefinedData"))
                .is_some_and(|v| v.boolean_value(scope));
            let data = match o.and_then(|obj| get_prop(scope, obj, "data")) {
                Some(v) if !v.is_undefined() || keep_undef => v,
                _ => v8::null(scope).into(),
            };
            let origin_s = o
                .and_then(|obj| get_prop(scope, obj, "origin"))
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let leid_s = o
                .and_then(|obj| get_prop(scope, obj, "lastEventId"))
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let src = o
                .and_then(|obj| get_prop(scope, obj, "source"))
                .filter(|v| !v.is_undefined())
                .unwrap_or_else(|| v8::null(scope).into());
            let ports_arr = if let Some(raw_p) = o
                .and_then(|obj| get_prop(scope, obj, "ports"))
                .filter(|v| !v.is_undefined())
            {
                if let Some(arr) = as_arr(raw_p) {
                    const MAX_EVENT_PORTS: u32 = 4_096;
                    if arr.length() > MAX_EVENT_PORTS {
                        let msg = v8_str(
                            scope,
                            "Failed to construct 'MessageEvent': 'ports' sequence exceeds maximum length.",
                        );
                        let err = v8::Exception::range_error(scope, msg);
                        scope.throw_exception(err);
                        return None;
                    }
                    let n = arr.length();
                    let copy = v8::Array::new(scope, n as i32);
                    for i in 0..n {
                        if let Some(el) = arr.get_index(scope, i) {
                            copy.set_index(scope, i, el);
                        }
                    }
                    copy
                } else {
                    v8::Array::new(scope, 0)
                }
            } else {
                v8::Array::new(scope, 0)
            };
            let _ = ports_arr.set_integrity_level(scope, v8::IntegrityLevel::Frozen);
            let ov = v8_str(scope, &origin_s);
            let lv = v8_str(scope, &leid_s);
            set_prop(scope, s, "data", data);
            set_prop(scope, s, "origin", ov.into());
            set_prop(scope, s, "lastEventId", lv.into());
            set_prop(scope, s, "source", src);
            set_prop(scope, s, "ports", ports_arr.into());
        }
        11 => {
            let wc = opt_bool(scope, o, "wasClean");
            let code = o
                .and_then(|obj| get_prop(scope, obj, "code"))
                .filter(|v| !v.is_undefined())
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let reason_v = opt_or_empty(scope, o, "reason");
            let cv = v8::Integer::new(scope, code);
            set_prop(scope, s, "wasClean", wc);
            set_prop(scope, s, "code", cv.into());
            set_prop(scope, s, "reason", reason_v);
        }
        14 => {
            let os = o
                .and_then(|obj| get_prop(scope, obj, "oldState"))
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let ns = o
                .and_then(|obj| get_prop(scope, obj, "newState"))
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let src = opt_or_null(scope, o, "source");
            let osv = v8_str(scope, &os);
            let nsv = v8_str(scope, &ns);
            set_prop(scope, s, "oldState", osv.into());
            set_prop(scope, s, "newState", nsv.into());
            set_prop(scope, s, "source", src);
        }
        17 => {
            let gp = opt_or_null(scope, o, "gamepad");
            set_prop(scope, s, "gamepad", gp);
        }
        18 => {
            let acc = opt_or_null(scope, o, "acceleration");
            let acc_g = opt_or_null(scope, o, "accelerationIncludingGravity");
            let rot = opt_or_null(scope, o, "rotationRate");
            let iv = o
                .and_then(|obj| get_prop(scope, obj, "interval"))
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite())
                .unwrap_or(0.0);
            let iv_v = v8::Number::new(scope, iv);
            set_prop(scope, s, "acceleration", acc);
            set_prop(scope, s, "accelerationIncludingGravity", acc_g);
            set_prop(scope, s, "rotationRate", rot);
            set_prop(scope, s, "interval", iv_v.into());
        }
        19 => {
            let alpha = opt_or_null(scope, o, "alpha");
            let beta = opt_or_null(scope, o, "beta");
            let gamma = opt_or_null(scope, o, "gamma");
            let abs = opt_bool(scope, o, "absolute");
            set_prop(scope, s, "alpha", alpha);
            set_prop(scope, s, "beta", beta);
            set_prop(scope, s, "gamma", gamma);
            set_prop(scope, s, "absolute", abs);
        }
        15 => {
            let prom = o
                .and_then(|obj| get_prop(scope, obj, "promise"))
                .unwrap_or_else(|| v8::undefined(scope).into());
            let rsn = o
                .and_then(|obj| get_prop(scope, obj, "reason"))
                .unwrap_or_else(|| v8::undefined(scope).into());
            set_prop(scope, s, "promise", prom);
            set_prop(scope, s, "reason", rsn);
        }
        16 => {
            let fd = o
                .and_then(|obj| get_prop(scope, obj, "formData"))
                .unwrap_or_else(|| v8::null(scope).into());
            set_prop(scope, s, "formData", fd);
        }
        _ => {
            set_s = false;
        }
    }
    if set_s {
        evx_set(scope, inst.into(), s);
    }
    rv.set(inst.into());
});

webidl_cb!(fn cb_init_ui_event(scope, args) -> Option<()> {
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'initUIEvent' on 'UIEvent': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let this = args.this();
    let _ = call_method(
        scope,
        this,
        "initEvent",
        &[args.get(0), args.get(1), args.get(2)],
    );
    let s = evx_lookup_or_throw(scope, this)?;
    let view = if args.get(3).is_undefined() {
        v8::null(scope).into()
    } else {
        args.get(3)
    };
    let detail = if args.get(4).boolean_value(scope) {
        args.get(4)
    } else {
        v8::Integer::new(scope, 0).into()
    };
    set_prop(scope, s, "view", view);
    set_prop(scope, s, "detail", detail);
});

webidl_cb!(fn cb_init_mouse_event(scope, args) {
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'initMouseEvent' on 'MouseEvent': 1 argument required, but only 0 present.",
        );
        return;
    }
    let this = args.this();
    let _ = call_method(
        scope,
        this,
        "initEvent",
        &[args.get(0), args.get(1), args.get(2)],
    );
    let Some(s) = evx_lookup_or_throw(scope, this) else {
        return;
    };
    fn v_or_zero<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        args: &FunctionCallbackArguments<'s>,
        idx: i32,
    ) -> Local<'s, v8::Value> {
        let v = args.get(idx);
        if v.boolean_value(sc) {
            v
        } else {
            v8::Integer::new(sc, 0).into()
        }
    }
    let view = if args.get(3).is_undefined() {
        v8::null(scope).into()
    } else {
        args.get(3)
    };
    set_prop(scope, s, "view", view);
    for (k, i) in [
        ("detail", 4),
        ("screenX", 5),
        ("screenY", 6),
        ("clientX", 7),
        ("clientY", 8),
        ("button", 13),
    ] {
        let v = v_or_zero(scope, &args, i);
        set_prop(scope, s, k, v);
    }
    for (k, i) in [
        ("ctrlKey", 9),
        ("altKey", 10),
        ("shiftKey", 11),
        ("metaKey", 12),
    ] {
        let b = args.get(i).boolean_value(scope);
        set_prop_bool(scope, s, k, b);
    }
    let rt = if args.get(14).is_undefined() {
        v8::null(scope).into()
    } else {
        args.get(14)
    };
    set_prop(scope, s, "relatedTarget", rt);
});

webidl_cb!(fn cb_mouse_xy_get(scope, args, mut rv) {
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    match kind {
        0 => {
            rv_opt(&mut rv, get_prop(scope, this, "clientX"));
        }
        1 => {
            rv_opt(&mut rv, get_prop(scope, this, "clientY"));
        }
        2 => {
            let cx = prop_f64(scope, this, "clientX").unwrap_or(0.0);
            let sx = get_prop(scope, global, "scrollX")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| {
                    get_prop(scope, global, "pageXOffset").filter(|v| v.boolean_value(scope))
                })
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            rv.set_double(cx + sx);
        }
        3 => {
            let cy = prop_f64(scope, this, "clientY").unwrap_or(0.0);
            let sy = get_prop(scope, global, "scrollY")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| {
                    get_prop(scope, global, "pageYOffset").filter(|v| v.boolean_value(scope))
                })
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            rv.set_double(cy + sy);
        }
        _ => {}
    }
});

webidl_cb!(fn cb_init_kbd_comp_event(scope, args) -> Option<()> {
    let is_comp = args.data().int32_value(scope).unwrap_or(0) != 0;
    if args.length() < 1 {
        let msg = if is_comp {
            "Failed to execute 'initCompositionEvent' on 'CompositionEvent': 1 argument required, but only 0 present."
        } else {
            "Failed to execute 'initKeyboardEvent' on 'KeyboardEvent': 1 argument required, but only 0 present."
        };
        throw_type_error(scope, msg);
        return None;
    }
    let this = args.this();
    let _ = call_method(
        scope,
        this,
        "initEvent",
        &[args.get(0), args.get(1), args.get(2)],
    );
    let s = evx_lookup_or_throw(scope, this)?;
    let view = if args.get(3).is_undefined() {
        v8::null(scope).into()
    } else {
        args.get(3)
    };
    set_prop(scope, s, "view", view);
    if is_comp {
        let ds = if args.get(4).is_undefined() {
            String::new()
        } else {
            args.get(4).to_rust_string_lossy(scope)
        };
        set_prop_str(scope, s, "data", &ds);
    } else {
        let ks = if args.get(4).is_undefined() {
            String::new()
        } else {
            args.get(4).to_rust_string_lossy(scope)
        };
        set_prop_str(scope, s, "key", &ks);
        let loc = if args.get(5).boolean_value(scope) {
            args.get(5)
        } else {
            v8::Integer::new(scope, 0).into()
        };
        set_prop(scope, s, "location", loc);
        for (k, i) in [
            ("ctrlKey", 6),
            ("altKey", 7),
            ("shiftKey", 8),
            ("metaKey", 9),
        ] {
            let b = args.get(i).boolean_value(scope);
            set_prop_bool(scope, s, k, b);
        }
    }
});

fn make_ev_subclass<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    len: i32,
    kind: i32,
    parent_name: &str,
) -> Local<'s, v8::Function> {
    let d: Local<v8::Value> = v8::Integer::new(scope, kind).into();
    let ctor = mk_ctor(scope, cb_ev_sub_ctor, name, len, d);
    if let Some(parent) = prop_obj(scope, global, parent_name) {
        if let (Some(cp), Some(pp)) = (
            prop_obj(scope, ctor.into(), "prototype"),
            get_prop(scope, parent, "prototype"),
        ) {
            cp.set_prototype(scope, pp);
            ctor.set_prototype(scope, parent.into());
        }
    }
    set_prop(scope, global, name, ctor.into());
    ctor
}

pub fn install_event_classes(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    // Register unhandledrejection / rejectionhandled directly with the VM prelude hooks.
    if get_prop(scope, global, "__diting_set_unhandled_rejection_handler")
        .is_some_and(|v| v.is_function())
    {
        let uh = make_native_fn(scope, cb_unhandled_rejection, "", 2, None).unwrap();
        let _ = call_method(
            scope,
            global,
            "__diting_set_unhandled_rejection_handler",
            &[uh.into()],
        );
    }
    if get_prop(scope, global, "__diting_set_handled_rejection_handler")
        .is_some_and(|v| v.is_function())
    {
        let hd = make_native_fn(scope, cb_handled_rejection, "", 1, None).unwrap();
        let _ = call_method(
            scope,
            global,
            "__diting_set_handled_rejection_handler",
            &[hd.into()],
        );
    }

    // 1. UIEvent
    let uie = make_ev_subclass(scope, global, "UIEvent", 1, 0, "Event");
    let uie_p = prop_obj(scope, uie.into(), "prototype").unwrap();
    let f_iui = make_native_fn(scope, cb_init_ui_event, "initUIEvent", 5, None).unwrap();
    set_prop(scope, uie_p, "initUIEvent", f_iui.into());
    install_evx_accessors(scope, uie.into(), &["view", "detail"], true);

    // 2. MouseEvent
    let me = make_ev_subclass(scope, global, "MouseEvent", 1, 1, "UIEvent");
    let me_p = prop_obj(scope, me.into(), "prototype").unwrap();
    let f_ime = make_native_fn(scope, cb_init_mouse_event, "initMouseEvent", 15, None).unwrap();
    set_prop(scope, me_p, "initMouseEvent", f_ime.into());
    install_evx_accessors(
        scope,
        me.into(),
        &[
            "view",
            "detail",
            "screenX",
            "screenY",
            "clientX",
            "clientY",
            "ctrlKey",
            "altKey",
            "shiftKey",
            "metaKey",
            "button",
            "buttons",
            "relatedTarget",
            "offsetX",
            "offsetY",
        ],
        true,
    );
    for (name, k) in [("x", 0), ("y", 1), ("pageX", 2), ("pageY", 3)] {
        let d: Local<v8::Value> = v8::Integer::new(scope, k).into();
        def_acc_data(scope, me_p, name, cb_mouse_xy_get, None, Some(d));
    }

    // 3. KeyboardEvent
    let ke = make_ev_subclass(scope, global, "KeyboardEvent", 1, 2, "UIEvent");
    let ke_p = prop_obj(scope, ke.into(), "prototype").unwrap();
    let d_ke: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let f_ike = mk_fn(scope, cb_init_kbd_comp_event, "initKeyboardEvent", 10, d_ke);
    set_prop(scope, ke_p, "initKeyboardEvent", f_ike.into());
    install_evx_accessors(
        scope,
        ke.into(),
        &[
            "view", "detail", "key", "code", "location", "ctrlKey", "altKey", "shiftKey",
            "metaKey", "repeat", "keyCode", "charCode", "which",
        ],
        true,
    );

    // 4. FocusEvent / InputEvent / ErrorEvent / WheelEvent / CompositionEvent
    let fe = make_ev_subclass(scope, global, "FocusEvent", 1, 3, "UIEvent");
    install_evx_accessors(scope, fe.into(), &["relatedTarget"], true);

    let ie = make_ev_subclass(scope, global, "InputEvent", 1, 4, "UIEvent");
    install_evx_accessors(scope, ie.into(), &["data", "inputType"], true);

    let ee = make_ev_subclass(scope, global, "ErrorEvent", 1, 5, "Event");
    install_evx_accessors(
        scope,
        ee.into(),
        &["message", "filename", "lineno", "colno", "error"],
        false,
    );

    let we = make_ev_subclass(scope, global, "WheelEvent", 1, 6, "MouseEvent");
    install_evx_accessors(
        scope,
        we.into(),
        &["deltaX", "deltaY", "deltaZ", "deltaMode"],
        true,
    );

    let ce = make_ev_subclass(scope, global, "CompositionEvent", 1, 7, "UIEvent");
    let ce_p = prop_obj(scope, ce.into(), "prototype").unwrap();
    let d_ce: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    let f_ice = mk_fn(
        scope,
        cb_init_kbd_comp_event,
        "initCompositionEvent",
        5,
        d_ce,
    );
    set_prop(scope, ce_p, "initCompositionEvent", f_ice.into());
    install_evx_accessors(scope, ce.into(), &["view", "detail", "data"], true);

    // 5. PopState / HashChange / Message / Close / Clipboard / Submit / Toggle / PromiseRejection
    let ps = make_ev_subclass(scope, global, "PopStateEvent", 2, 8, "Event");
    install_evx_accessors(scope, ps.into(), &["state"], true);

    let _ = make_ev_subclass(scope, global, "HashChangeEvent", 1, 9, "Event");

    let msg_e = make_ev_subclass(scope, global, "MessageEvent", 1, 10, "Event");
    install_evx_accessors(
        scope,
        msg_e.into(),
        &["data", "origin", "lastEventId", "source", "ports"],
        false,
    );

    let cl_e = make_ev_subclass(scope, global, "CloseEvent", 1, 11, "Event");
    install_evx_accessors(scope, cl_e.into(), &["wasClean", "code", "reason"], false);

    let _ = make_ev_subclass(scope, global, "ClipboardEvent", 1, 12, "Event");
    let _ = make_ev_subclass(scope, global, "SubmitEvent", 1, 13, "Event");

    let te = make_ev_subclass(scope, global, "ToggleEvent", 1, 14, "Event");
    install_evx_accessors(scope, te.into(), &["oldState", "newState", "source"], false);
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markNative",
        &[te.into()],
    );

    let pre = make_ev_subclass(scope, global, "PromiseRejectionEvent", 2, 15, "Event");
    install_evx_accessors(scope, pre.into(), &["promise", "reason"], false);
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markNative",
        &[pre.into()],
    );

    let fde = make_ev_subclass(scope, global, "FormDataEvent", 2, 16, "Event");
    install_evx_accessors(scope, fde.into(), &["formData"], false);
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markNative",
        &[fde.into()],
    );

    let gpe = make_ev_subclass(scope, global, "GamepadEvent", 1, 17, "Event");
    install_evx_accessors(scope, gpe.into(), &["gamepad"], false);
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markNative",
        &[gpe.into()],
    );

    let dme = make_ev_subclass(scope, global, "DeviceMotionEvent", 1, 18, "Event");
    install_evx_accessors(
        scope,
        dme.into(),
        &[
            "acceleration",
            "accelerationIncludingGravity",
            "rotationRate",
            "interval",
        ],
        false,
    );
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markNative",
        &[dme.into()],
    );

    let doe = make_ev_subclass(scope, global, "DeviceOrientationEvent", 1, 19, "Event");
    install_evx_accessors(
        scope,
        doe.into(),
        &["alpha", "beta", "gamma", "absolute"],
        false,
    );
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markNative",
        &[doe.into()],
    );
}
