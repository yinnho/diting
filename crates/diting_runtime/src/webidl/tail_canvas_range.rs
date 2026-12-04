//! Native Rust implementation of `tail_members.js` canvas & range faces (Phase D1b):
//! `HTMLCanvasElement`, `OffscreenCanvas`, `Path2D.roundRect`, `createValueRange`, and `OpaqueRange`.

use super::convert::{
    illegal_invocation as illegal, throw_dom_exception, throw_type_error as fail,
};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{
    alloc_patch_slot, check_obj, def_method_if_missing, def_rw_if_missing, install_on_handlers,
    new_wm, obj_create_proto, proto_of, read_patch_slot, require_args, seat_after,
    seat_proto_order,
};
use super::value_families::is_instance_of_global;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub(crate) fn tail_canvas_range_external_refs() -> [RawCb; 11] {
    [
        cb_canvas_capture_stream,
        cb_canvas_transfer_offscreen,
        cb_path2d_round_rect,
        cb_canvas_content_get,
        cb_canvas_content_set,
        cb_canvas_el_method,
        cb_canvas_draw_el_image,
        cb_create_value_range,
        cb_opaque_disconnect,
        cb_opaque_gbcr,
        cb_opaque_gcr,
    ]
}

unsafe extern "C" fn cb_canvas_capture_stream(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !check_obj(scope, args.this().into()) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let mk = v8::String::new(scope, "MediaStream").unwrap();
    if let Some(mc) = global
        .get(scope, mk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(inst) = mc.new_instance(scope, &[]) {
            ReturnValue::from_function_callback_info(info).set(inst.into());
        }
    }
}

unsafe extern "C" fn cb_canvas_transfer_offscreen(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let ck = v8::String::new(scope, "_ctxType").unwrap();
    if this
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        throw_dom_exception(
            scope,
            "Failed to execute 'transferControlToOffscreen' on 'HTMLCanvasElement': Cannot transfer control from a canvas that has a rendering context.",
            "InvalidStateError",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let ok = v8::String::new(scope, "OffscreenCanvas").unwrap();
    let wk = v8::String::new(scope, "width").unwrap();
    let hk = v8::String::new(scope, "height").unwrap();
    let w = this
        .get(scope, wk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let h = this
        .get(scope, hk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(oc) = global
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(inst) = oc.new_instance(scope, &[w, h]) {
            ReturnValue::from_function_callback_info(info).set(inst.into());
        }
    }
}

unsafe extern "C" fn cb_path2d_round_rect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    if !require_args(scope, &args, 4, "roundRect", "Path2D") {
        return;
    }
    let Some(x) = args.get(0).number_value(scope) else {
        return;
    };
    let Some(y) = args.get(1).number_value(scope) else {
        return;
    };
    let Some(w) = args.get(2).number_value(scope) else {
        return;
    };
    let Some(h) = args.get(3).number_value(scope) else {
        return;
    };
    let radii = args.get(4);
    let raw_r = if radii.is_array() {
        let arr = Local::<v8::Array>::try_from(radii).unwrap();
        let n = arr
            .get_index(scope, 0)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        if n.is_nan() {
            0.0
        } else {
            n
        }
    } else if radii.is_number() {
        radii.number_value(scope).unwrap_or(0.0)
    } else if radii.is_object() {
        let o = Local::<v8::Object>::try_from(radii).unwrap();
        let xk = v8::String::new(scope, "x").unwrap();
        let n = o
            .get(scope, xk.into())
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        if n.is_nan() {
            0.0
        } else {
            n
        }
    } else {
        0.0
    };
    let r = (w.abs() / 2.0).min(h.abs() / 2.0).min(raw_r).max(0.0);
    let mk = v8::String::new(scope, "moveTo").unwrap();
    let Some(move_to) = this
        .get(scope, mk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let lk = v8::String::new(scope, "lineTo").unwrap();
    let Some(line_to) = this
        .get(scope, lk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let ak = v8::String::new(scope, "arcTo").unwrap();
    let arc_to = this
        .get(scope, ak.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let ck = v8::String::new(scope, "closePath").unwrap();
    let close_path = this
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());

    fn n<'s>(sc: &mut v8::PinScope<'s, '_>, v: f64) -> Local<'s, v8::Value> {
        v8::Number::new(sc, v).into()
    }
    let a1 = n(scope, x + r);
    let a2 = n(scope, y);
    let _ = move_to.call(scope, this.into(), &[a1, a2]);
    let b1 = n(scope, x + w - r);
    let b2 = n(scope, y);
    let _ = line_to.call(scope, this.into(), &[b1, b2]);
    if let Some(af) = arc_to {
        let p = [
            n(scope, x + w),
            n(scope, y),
            n(scope, x + w),
            n(scope, y + r),
            n(scope, r),
        ];
        let _ = af.call(scope, this.into(), &p);
    }
    let c1 = n(scope, x + w);
    let c2 = n(scope, y + h - r);
    let _ = line_to.call(scope, this.into(), &[c1, c2]);
    if let Some(af) = arc_to {
        let p = [
            n(scope, x + w),
            n(scope, y + h),
            n(scope, x + w - r),
            n(scope, y + h),
            n(scope, r),
        ];
        let _ = af.call(scope, this.into(), &p);
    }
    let d1 = n(scope, x + r);
    let d2 = n(scope, y + h);
    let _ = line_to.call(scope, this.into(), &[d1, d2]);
    if let Some(af) = arc_to {
        let p = [
            n(scope, x),
            n(scope, y + h),
            n(scope, x),
            n(scope, y + h - r),
            n(scope, r),
        ];
        let _ = af.call(scope, this.into(), &p);
    }
    let e1 = n(scope, x);
    let e2 = n(scope, y + r);
    let _ = line_to.call(scope, this.into(), &[e1, e2]);
    if let Some(af) = arc_to {
        let p = [
            n(scope, x),
            n(scope, y),
            n(scope, x + r),
            n(scope, y),
            n(scope, r),
        ];
        let _ = af.call(scope, this.into(), &p);
    }
    if let Some(cf) = close_path {
        let _ = cf.call(scope, this.into(), &[]);
    }
}

// ---------------------------------------------------------------------------
// 4. Chrome 157 element-image canvas face
// ---------------------------------------------------------------------------

fn fail_el_type(scope: &mut v8::PinScope<'_, '_>, iface: &str, method: &str, union: bool) {
    let tail = if union {
        "The provided value is not of type '(Element or ElementImage)'."
    } else {
        "parameter 1 is not of type 'Element'."
    };
    fail(
        scope,
        &format!("Failed to execute '{method}' on '{iface}': {tail}"),
    );
}

fn fail_el_state(scope: &mut v8::PinScope<'_, '_>, iface: &str, method: &str, msg: &str) {
    throw_dom_exception(
        scope,
        &format!("Failed to execute '{method}' on '{iface}': {msg}"),
        "InvalidStateError",
    );
}

fn canvas_is_drawable(scope: &mut v8::PinScope<'_, '_>, canvas: Local<v8::Object>) -> bool {
    let gk = v8::String::new(scope, "getAttribute").unwrap();
    let Some(gf) = canvas
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return false;
    };
    let ck = v8::String::new(scope, "content").unwrap();
    let Some(v) = gf.call(scope, canvas.into(), &[ck.into()]) else {
        return false;
    };
    !v.is_null_or_undefined()
        && v.to_rust_string_lossy(scope)
            .eq_ignore_ascii_case("drawable")
}

fn elem_has_drawable(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> bool {
    let hk = v8::String::new(scope, "hasAttribute").unwrap();
    let Some(hf) = el
        .get(scope, hk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return false;
    };
    let dk = v8::String::new(scope, "drawable").unwrap();
    hf.call(scope, el.into(), &[dk.into()])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

fn nearest_canvas<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = v8::String::new(scope, "parentNode").unwrap();
    let lk = v8::String::new(scope, "localName").unwrap();
    let tk = v8::String::new(scope, "tagName").unwrap();
    let mut cur = el.get(scope, pk.into());
    while let Some(v) = cur {
        let Ok(node) = Local::<v8::Object>::try_from(v) else {
            break;
        };
        let is_ln = node
            .get(scope, lk.into())
            .map(|x| x.is_string() && x.to_rust_string_lossy(scope) == "canvas")
            .unwrap_or(false);
        let is_tn = node
            .get(scope, tk.into())
            .map(|x| x.is_string() && x.to_rust_string_lossy(scope).eq_ignore_ascii_case("CANVAS"))
            .unwrap_or(false);
        if is_ln || is_tn {
            return Some(node);
        }
        cur = node.get(scope, pk.into());
    }
    None
}

fn prepare_canvas_el(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    canvas: Local<v8::Object>,
    el_val: Local<v8::Value>,
    method: &str,
    union: bool,
) -> bool {
    if !is_instance_of_global(scope, global, el_val, "Element") {
        fail_el_type(scope, "HTMLCanvasElement", method, union);
        return false;
    }
    if !canvas_is_drawable(scope, canvas) {
        fail_el_state(
            scope,
            "HTMLCanvasElement",
            method,
            &format!("{method} requires the canvas to have the content=drawable attribute."),
        );
        return false;
    }
    let el = Local::<v8::Object>::try_from(el_val).unwrap();
    if !elem_has_drawable(scope, el) {
        fail_el_state(
            scope,
            "HTMLCanvasElement",
            method,
            &format!("Descendants passed to {method} must have the 'drawable' attribute."),
        );
        return false;
    }
    let same = nearest_canvas(scope, el)
        .map(|nc| nc.strict_equals(canvas.into()))
        .unwrap_or(false);
    if !same {
        fail_el_state(
            scope,
            "HTMLCanvasElement",
            method,
            "The element can only be drawn into its nearest ancestor <canvas>.",
        );
        return false;
    }
    true
}

unsafe extern "C" fn cb_canvas_content_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let s = if canvas_is_drawable(scope, this) {
        "drawable"
    } else {
        "fallback"
    };
    let out = v8::String::new(scope, s).unwrap();
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_canvas_content_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let Some(sv) = args.get(0).to_string(scope) else {
        return;
    };
    let sk = v8::String::new(scope, "setAttribute").unwrap();
    let ck = v8::String::new(scope, "content").unwrap();
    if let Some(sf) = this
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = sf.call(scope, this.into(), &[ck.into(), sv.into()]);
    }
}

// Kind codes for cb_canvas_el_method:
// 0: HTMLCanvasElement.captureElementImage
// 1: HTMLCanvasElement.clearElementGeometry
// 2: HTMLCanvasElement.getElementImageDefaultSize
// 3: HTMLCanvasElement.getElementTransform
// 4: HTMLCanvasElement.requestPaint
// 5: HTMLCanvasElement.updateElementGeometry
// 6: OffscreenCanvas.clearElementGeometry
// 7: OffscreenCanvas.getElementImageDefaultSize
// 8: OffscreenCanvas.updateElementGeometry
unsafe extern "C" fn cb_canvas_el_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    match kind {
        0 => {
            if !require_args(scope, &args, 1, "captureElementImage", "HTMLCanvasElement") {
                return;
            }
            if prepare_canvas_el(
                scope,
                global,
                this,
                args.get(0),
                "captureElementImage",
                false,
            ) {
                fail_el_state(
                    scope,
                    "HTMLCanvasElement",
                    "captureElementImage",
                    "No cached paint record for element.",
                );
            }
        }
        1 => {
            if !require_args(scope, &args, 1, "clearElementGeometry", "HTMLCanvasElement") {
                return;
            }
            if !is_instance_of_global(scope, global, args.get(0), "Element") {
                fail_el_type(scope, "HTMLCanvasElement", "clearElementGeometry", true);
            }
        }
        2 => {
            if !require_args(
                scope,
                &args,
                1,
                "getElementImageDefaultSize",
                "HTMLCanvasElement",
            ) {
                return;
            }
            if prepare_canvas_el(
                scope,
                global,
                this,
                args.get(0),
                "getElementImageDefaultSize",
                true,
            ) {
                fail_el_state(
                    scope,
                    "HTMLCanvasElement",
                    "getElementImageDefaultSize",
                    "No cached paint record for element.",
                );
            }
        }
        3 => {
            if !require_args(scope, &args, 1, "getElementTransform", "HTMLCanvasElement") {
                return;
            }
            if prepare_canvas_el(
                scope,
                global,
                this,
                args.get(0),
                "getElementTransform",
                false,
            ) {
                let dk = v8::String::new(scope, "DOMMatrix").unwrap();
                if let Some(dm) = global
                    .get(scope, dk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    if let Some(m) = dm.new_instance(scope, &[]) {
                        ReturnValue::from_function_callback_info(info).set(m.into());
                    }
                }
            }
        }
        4 => {}
        5 => {
            if !require_args(
                scope,
                &args,
                1,
                "updateElementGeometry",
                "HTMLCanvasElement",
            ) {
                return;
            }
            let _ = prepare_canvas_el(
                scope,
                global,
                this,
                args.get(0),
                "updateElementGeometry",
                true,
            );
        }
        6 => {
            if !require_args(scope, &args, 1, "clearElementGeometry", "OffscreenCanvas") {
                return;
            }
            if !is_instance_of_global(scope, global, args.get(0), "Element") {
                fail_el_type(scope, "OffscreenCanvas", "clearElementGeometry", true);
            }
        }
        7 => {
            if !require_args(
                scope,
                &args,
                1,
                "getElementImageDefaultSize",
                "OffscreenCanvas",
            ) {
                return;
            }
            if !is_instance_of_global(scope, global, args.get(0), "Element") {
                fail_el_type(scope, "OffscreenCanvas", "getElementImageDefaultSize", true);
                return;
            }
            fail_el_state(
                scope,
                "OffscreenCanvas",
                "getElementImageDefaultSize",
                "Elements cannot be drawn into an OffscreenCanvas.",
            );
        }
        8 => {
            if !require_args(scope, &args, 1, "updateElementGeometry", "OffscreenCanvas") {
                return;
            }
            if !is_instance_of_global(scope, global, args.get(0), "Element") {
                fail_el_type(scope, "OffscreenCanvas", "updateElementGeometry", true);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_canvas_draw_el_image(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let offscreen = args.data().int32_value(scope).unwrap_or(0) != 0;
    let iface = if offscreen {
        "OffscreenCanvasRenderingContext2D"
    } else {
        "CanvasRenderingContext2D"
    };
    if !require_args(scope, &args, 3, "drawElementImage", iface) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let el_val = args.get(0);
    if !is_instance_of_global(scope, global, el_val, "Element") {
        fail_el_type(scope, iface, "drawElementImage", true);
        return;
    }
    for i in 1..=2 {
        let v = args.get(i);
        if v.is_symbol() {
            fail(
                scope,
                &format!("Failed to execute 'drawElementImage' on '{iface}': Cannot convert a Symbol value to a number"),
            );
            return;
        }
        let err_msg = {
            v8::tc_scope!(let tc, scope);
            if v.number_value(tc).is_none() {
                let msg = tc
                    .exception()
                    .and_then(|e| Local::<v8::Object>::try_from(e).ok())
                    .and_then(|o| {
                        let mk = v8::String::new(tc, "message").unwrap();
                        o.get(tc, mk.into()).map(|m| m.to_rust_string_lossy(tc))
                    })
                    .unwrap_or_default();
                tc.reset();
                Some(msg)
            } else {
                None
            }
        };
        if let Some(msg) = err_msg {
            fail(
                scope,
                &format!("Failed to execute 'drawElementImage' on '{iface}': {msg}"),
            );
            return;
        }
    }
    if offscreen {
        fail_el_state(
            scope,
            iface,
            "drawElementImage",
            "Elements cannot be drawn into an OffscreenCanvas.",
        );
        return;
    }
    let ck = v8::String::new(scope, "canvas").unwrap();
    let gk = v8::String::new(scope, "getAttribute").unwrap();
    let Some(canvas) = this
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    if !canvas
        .get(scope, gk.into())
        .map(|v| v.is_function())
        .unwrap_or(false)
    {
        illegal(scope);
        return;
    }
    if !canvas_is_drawable(scope, canvas) {
        fail_el_state(
            scope,
            iface,
            "drawElementImage",
            "DrawElementImage requires the canvas to have the content=drawable attribute.",
        );
        return;
    }
    let el = Local::<v8::Object>::try_from(el_val).unwrap();
    if !elem_has_drawable(scope, el) {
        fail_el_state(
            scope,
            iface,
            "drawElementImage",
            "Descendants passed to DrawElementImage must have the 'drawable' attribute.",
        );
        return;
    }
    let same = nearest_canvas(scope, el)
        .map(|nc| nc.strict_equals(canvas.into()))
        .unwrap_or(false);
    if !same {
        fail_el_state(
            scope,
            iface,
            "drawElementImage",
            "The element can only be drawn into its nearest ancestor <canvas>.",
        );
        return;
    }
    fail_el_state(
        scope,
        iface,
        "drawElementImage",
        "No cached paint record for element.",
    );
}

// ---------------------------------------------------------------------------
// 5. createValueRange & OpaqueRange
// ---------------------------------------------------------------------------

fn to_idl_long(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, iface: &str) -> Option<i64> {
    let parsed: Result<f64, String> = {
        v8::tc_scope!(let tc, scope);
        match v.number_value(tc) {
            Some(n) => Ok(n),
            None => {
                let msg = tc
                    .exception()
                    .and_then(|e| Local::<v8::Object>::try_from(e).ok())
                    .and_then(|o| {
                        let mk = v8::String::new(tc, "message").unwrap();
                        o.get(tc, mk.into()).map(|m| m.to_rust_string_lossy(tc))
                    })
                    .unwrap_or_default();
                tc.reset();
                Err(msg)
            }
        }
    };
    let n = match parsed {
        Ok(n) => n,
        Err(msg) => {
            fail(
                scope,
                &format!("Failed to execute 'createValueRange' on '{iface}': {msg}"),
            );
            return None;
        }
    };
    if !n.is_finite() || n == 0.0 {
        return Some(0);
    }
    let t = n.trunc();
    if t > 2_147_483_647.0 {
        return Some(2_147_483_647);
    }
    if t < -2_147_483_648.0 {
        return Some(-2_147_483_648);
    }
    Some(t as i64)
}

unsafe extern "C" fn cb_create_value_range(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let cn = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "HTMLInputElement"
    } else {
        "HTMLTextAreaElement"
    };
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), cn) {
        illegal(scope);
        return;
    }
    if !require_args(scope, &args, 2, "createValueRange", cn) {
        return;
    }
    let vk = v8::String::new(scope, "value").unwrap();
    let val_len = match this.get(scope, vk.into()) {
        Some(v) if !v.is_null_or_undefined() => {
            let Some(vs) = v.to_string(scope) else {
                return;
            };
            vs.length() as i64
        }
        _ => 0,
    };
    let Some(s) = to_idl_long(scope, args.get(0), cn) else {
        return;
    };
    let Some(mut e) = to_idl_long(scope, args.get(1), cn) else {
        return;
    };
    if !(s >= 0 && e >= 0 && s <= val_len && e <= val_len) {
        throw_dom_exception(
            scope,
            &format!("Failed to execute 'createValueRange' on '{cn}': Start or end offset exceeds value length."),
            "IndexSizeError",
        );
        return;
    }
    if e < s {
        e = s;
    }
    let Some(or_proto) = proto_of(scope, global, "OpaqueRange") else {
        return;
    };
    let Some(r) = obj_create_proto(scope, or_proto) else {
        return;
    };
    let sok = v8::String::new(scope, "_so").unwrap();
    let eok = v8::String::new(scope, "_eo").unwrap();
    let sv = v8::Number::new(scope, s as f64);
    let ev = v8::Number::new(scope, e as f64);
    r.set(scope, sok.into(), sv.into());
    r.set(scope, eok.into(), ev.into());
    ReturnValue::from_function_callback_info(info).set(r.into());
}

unsafe extern "C" fn cb_opaque_disconnect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "OpaqueRange") {
        illegal(scope);
        return;
    }
    let sok = v8::String::new(scope, "_so").unwrap();
    let eok = v8::String::new(scope, "_eo").unwrap();
    let z = v8::Integer::new(scope, 0);
    this.set(scope, sok.into(), z.into());
    this.set(scope, eok.into(), z.into());
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(wm) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let tv = v8::Boolean::new(scope, true);
        wm_set(scope, wm, this.into(), tv.into());
    }
}

unsafe extern "C" fn cb_opaque_gbcr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(scope, global, args.this().into(), "OpaqueRange") {
        illegal(scope);
        return;
    }
    let dk = v8::String::new(scope, "DOMRect").unwrap();
    if let Some(dc) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(r) = dc.new_instance(scope, &[]) {
            ReturnValue::from_function_callback_info(info).set(r.into());
        }
    }
}

unsafe extern "C" fn cb_opaque_gcr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "OpaqueRange") {
        illegal(scope);
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let is_dead = read_patch_slot(scope, global, idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, this.into()))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let rects = if is_dead {
        v8::Array::new(scope, 0)
    } else {
        let dk = v8::String::new(scope, "DOMRect").unwrap();
        let arr = v8::Array::new(scope, 1);
        if let Some(dc) = global
            .get(scope, dk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(r) = dc.new_instance(scope, &[]) {
                arr.set_index(scope, 0, r.into());
            }
        }
        arr
    };
    let mk = v8::String::new(scope, "__diting_mkRectList").unwrap();
    if let Some(mf) = global
        .get(scope, mk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(res) = mf.call(scope, global.into(), &[rects.into()]) {
            ReturnValue::from_function_callback_info(info).set(res);
        }
    }
}

// ---------------------------------------------------------------------------

pub(super) fn install_tail_canvas_range(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    wm: Local<v8::Object>,
) {
    if let Some(cp) = proto_of(scope, global, "HTMLCanvasElement") {
        def_method_if_missing(
            scope,
            cp,
            "captureStream",
            0,
            cb_canvas_capture_stream,
            None,
        );
        def_method_if_missing(
            scope,
            cp,
            "transferControlToOffscreen",
            0,
            cb_canvas_transfer_offscreen,
            None,
        );
        // 5. Chrome 157 element-image canvas face
        def_rw_if_missing(
            scope,
            cp,
            "content",
            cb_canvas_content_get,
            cb_canvas_content_set,
            None,
        );
        install_on_handlers(
            scope,
            global,
            wm,
            "HTMLCanvasElement",
            &["paint", "elementgeometryupdate"],
        );
        let canvas_methods: &[(&str, i32, i32)] = &[
            ("captureElementImage", 1, 0),
            ("clearElementGeometry", 1, 1),
            ("getElementImageDefaultSize", 1, 2),
            ("getElementTransform", 1, 3),
            ("requestPaint", 0, 4),
            ("updateElementGeometry", 1, 5),
        ];
        for &(name, len, kind) in canvas_methods {
            let d = v8::Integer::new(scope, kind);
            def_method_if_missing(scope, cp, name, len, cb_canvas_el_method, Some(d.into()));
        }
    }
    if let Some(ocp) = proto_of(scope, global, "OffscreenCanvas") {
        for &(name, kind) in &[
            ("clearElementGeometry", 6),
            ("getElementImageDefaultSize", 7),
            ("updateElementGeometry", 8),
        ] {
            let d = v8::Integer::new(scope, kind);
            def_method_if_missing(scope, ocp, name, 1, cb_canvas_el_method, Some(d.into()));
        }
    }
    if let Some(c2d) = proto_of(scope, global, "CanvasRenderingContext2D") {
        let d = v8::Integer::new(scope, 0);
        def_method_if_missing(
            scope,
            c2d,
            "drawElementImage",
            3,
            cb_canvas_draw_el_image,
            Some(d.into()),
        );
    }
    if let Some(o2d) = proto_of(scope, global, "OffscreenCanvasRenderingContext2D") {
        let d = v8::Integer::new(scope, 1);
        def_method_if_missing(
            scope,
            o2d,
            "drawElementImage",
            3,
            cb_canvas_draw_el_image,
            Some(d.into()),
        );
    }
    if let Some(p2d) = proto_of(scope, global, "Path2D") {
        def_method_if_missing(scope, p2d, "roundRect", 4, cb_path2d_round_rect, None);
    }

    // 6. createValueRange (HTMLInputElement / HTMLTextAreaElement)
    if proto_of(scope, global, "OpaqueRange").is_some() {
        for (code, cn, anchor) in [
            (0, "HTMLInputElement", "webkitEntries"),
            (1, "HTMLTextAreaElement", "setSelectionRange"),
        ] {
            if let Some(p) = proto_of(scope, global, cn) {
                let d = v8::Integer::new(scope, code);
                def_method_if_missing(
                    scope,
                    p,
                    "createValueRange",
                    2,
                    cb_create_value_range,
                    Some(d.into()),
                );
                seat_after(scope, p, anchor, "createValueRange");
            }
        }
    }

    // 7. OpaqueRange
    if let Some(orp) = proto_of(scope, global, "OpaqueRange") {
        if let Some(dead_wm) = new_wm(scope, global) {
            let dslot = alloc_patch_slot(scope, global, dead_wm.into());
            let dsmi = v8::Integer::new(scope, dslot);
            def_method_if_missing(
                scope,
                orp,
                "disconnect",
                0,
                cb_opaque_disconnect,
                Some(dsmi.into()),
            );
            def_method_if_missing(scope, orp, "getBoundingClientRect", 0, cb_opaque_gbcr, None);
            def_method_if_missing(
                scope,
                orp,
                "getClientRects",
                0,
                cb_opaque_gcr,
                Some(dsmi.into()),
            );
            seat_proto_order(
                scope,
                orp,
                &[
                    "disconnect",
                    "getBoundingClientRect",
                    "getClientRects",
                    "constructor",
                ],
            );
        }
    }
}
