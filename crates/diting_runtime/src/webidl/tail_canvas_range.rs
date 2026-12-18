//! Native Rust implementation of `tail_members.js` canvas & range faces (Phase D1b):
//! `HTMLCanvasElement`, `OffscreenCanvas`, `Path2D.roundRect`, `createValueRange`, and `OpaqueRange`.

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::{
    illegal_invocation as illegal, throw_dom_exception, throw_type_error as fail,
};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{
    alloc_patch_slot, as_obj, cb_enter, check_brand, check_obj, def_attr_rw, def_m_i32,
    def_method_if_missing, get_fn, get_obj, install_on_handlers, new_global, new_wm,
    obj_create_proto, proto_of, require_args, seat_after, seat_proto_str, to_number_or_fail,
};
use super::v8_util::read_slot_obj;
use super::value_families::is_instance_of_global;
use v8::{FunctionCallbackInfo, Local};

pub(crate) fn tail_canvas_range_external_refs() -> [RawCb; 4] {
    [
        cb_canvas_method,
        cb_path2d_round_rect,
        cb_create_value_range,
        cb_opaque_method,
    ]
}

// Action tags: 0=NoCache, 1=CheckElemOnly, 2=TransformMatrix, 3=Noop, 4=PrepareOnly, 5=OffscreenReject
const CANVAS_EL_SPECS: &[(&str, &str, i32, bool, u8)] = &[
    ("HTMLCanvasElement", "captureElementImage", 1, false, 0),
    ("HTMLCanvasElement", "clearElementGeometry", 1, true, 1),
    (
        "HTMLCanvasElement",
        "getElementImageDefaultSize",
        1,
        true,
        0,
    ),
    ("HTMLCanvasElement", "getElementTransform", 1, false, 2),
    ("HTMLCanvasElement", "requestPaint", 0, false, 3),
    ("HTMLCanvasElement", "updateElementGeometry", 1, true, 4),
    ("OffscreenCanvas", "clearElementGeometry", 1, true, 1),
    ("OffscreenCanvas", "getElementImageDefaultSize", 1, true, 5),
    ("OffscreenCanvas", "updateElementGeometry", 1, true, 1),
];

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

fn nearest_canvas<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mut cur = get_obj(scope, el, "parentNode");
    while let Some(node) = cur {
        let is_ln = get_prop(scope, node, "localName")
            .is_some_and(|x| x.is_string() && x.to_rust_string_lossy(scope) == "canvas");
        let is_tn = get_prop(scope, node, "tagName").is_some_and(|x| {
            x.is_string() && x.to_rust_string_lossy(scope).eq_ignore_ascii_case("CANVAS")
        });
        if is_ln || is_tn {
            return Some(node);
        }
        cur = get_obj(scope, node, "parentNode");
    }
    None
}

fn check_canvas_el_drawable(
    scope: &mut v8::PinScope<'_, '_>,
    iface: &str,
    canvas: Local<v8::Object>,
    el: Local<v8::Object>,
    method: &str,
    msg_name: &str,
) -> bool {
    let ck = v8_str(scope, "content");
    let drawable = call_method(scope, canvas, "getAttribute", &[ck.into()]).is_some_and(|v| {
        !v.is_null_or_undefined()
            && v.to_rust_string_lossy(scope)
                .eq_ignore_ascii_case("drawable")
    });
    if !drawable {
        fail_el_state(
            scope,
            iface,
            method,
            &format!("{msg_name} requires the canvas to have the content=drawable attribute."),
        );
        return false;
    }
    let dk = v8_str(scope, "drawable");
    if !call_method(scope, el, "hasAttribute", &[dk.into()]).is_some_and(|v| v.boolean_value(scope))
    {
        fail_el_state(
            scope,
            iface,
            method,
            &format!("Descendants passed to {msg_name} must have the 'drawable' attribute."),
        );
        return false;
    }
    if !nearest_canvas(scope, el).is_some_and(|nc| nc.strict_equals(canvas.into())) {
        fail_el_state(
            scope,
            iface,
            method,
            "The element can only be drawn into its nearest ancestor <canvas>.",
        );
        return false;
    }
    true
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
    check_canvas_el_drawable(
        scope,
        "HTMLCanvasElement",
        canvas,
        as_obj(el_val).unwrap(),
        method,
        method,
    )
}

// 0..=8: CANVAS_EL_SPECS, 9: captureStream, 10: transferControlToOffscreen,
// 11/12: CanvasRenderingContext2D / OffscreenCanvasRenderingContext2D drawElementImage
unsafe extern "C" fn cb_canvas_method(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    match kind {
        0..=8 => {
            let &(iface, method, _, union, action) = &CANVAS_EL_SPECS[kind as usize];
            if action == 3 || !require_args(scope, &args, 1, method, iface) {
                return;
            }
            let el = args.get(0);
            match action {
                0 => {
                    if prepare_canvas_el(scope, global, this, el, method, union) {
                        fail_el_state(scope, iface, method, "No cached paint record for element.");
                    }
                }
                1 => {
                    if !is_instance_of_global(scope, global, el, "Element") {
                        fail_el_type(scope, iface, method, union);
                    }
                }
                2 => {
                    if prepare_canvas_el(scope, global, this, el, method, union) {
                        if let Some(m) = new_global(scope, global, "DOMMatrix", &[]) {
                            rv.set(m.into());
                        }
                    }
                }
                4 => {
                    let _ = prepare_canvas_el(scope, global, this, el, method, union);
                }
                5 => {
                    if !is_instance_of_global(scope, global, el, "Element") {
                        fail_el_type(scope, iface, method, union);
                    } else {
                        fail_el_state(
                            scope,
                            iface,
                            method,
                            "Elements cannot be drawn into an OffscreenCanvas.",
                        );
                    }
                }
                _ => {}
            }
        }
        9 => {
            if let Some(inst) = new_global(scope, global, "MediaStream", &[]) {
                rv.set(inst.into());
            }
        }
        10 => {
            if get_prop(scope, this, "_ctxType").is_some_and(|v| v.boolean_value(scope)) {
                fail_el_state(
                    scope,
                    "HTMLCanvasElement",
                    "transferControlToOffscreen",
                    "Cannot transfer control from a canvas that has a rendering context.",
                );
                return;
            }
            let w = get_prop(scope, this, "width").unwrap_or_else(|| v8::undefined(scope).into());
            let h = get_prop(scope, this, "height").unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(inst) = new_global(scope, global, "OffscreenCanvas", &[w, h]) {
                rv.set(inst.into());
            }
        }
        11 | 12 => {
            let offscreen = kind == 12;
            let iface = if offscreen {
                "OffscreenCanvasRenderingContext2D"
            } else {
                "CanvasRenderingContext2D"
            };
            if !require_args(scope, &args, 3, "drawElementImage", iface) {
                return;
            }
            let el_val = args.get(0);
            if !is_instance_of_global(scope, global, el_val, "Element") {
                fail_el_type(scope, iface, "drawElementImage", true);
                return;
            }
            let prefix = format!("Failed to execute 'drawElementImage' on '{iface}'");
            for i in 1..=2 {
                if to_number_or_fail(scope, args.get(i), &prefix).is_none() {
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
            let Some(canvas) = get_obj(scope, this, "canvas")
                .filter(|&c| get_prop(scope, c, "getAttribute").is_some_and(|v| v.is_function()))
            else {
                illegal(scope);
                return;
            };
            if check_canvas_el_drawable(
                scope,
                iface,
                canvas,
                as_obj(el_val).unwrap(),
                "drawElementImage",
                "DrawElementImage",
            ) {
                fail_el_state(
                    scope,
                    iface,
                    "drawElementImage",
                    "No cached paint record for element.",
                );
            }
        }
        _ => {}
    }
}

fn v8_num<'s>(sc: &mut v8::PinScope<'s, '_>, v: f64) -> Local<'s, v8::Value> {
    v8::Number::new(sc, v).into()
}

unsafe extern "C" fn cb_path2d_round_rect(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args);
    let this = args.this();
    if !check_obj(scope, this.into()) || !require_args(scope, &args, 4, "roundRect", "Path2D") {
        return;
    }
    let (Some(x), Some(y), Some(w), Some(h)) = (
        args.get(0).number_value(scope),
        args.get(1).number_value(scope),
        args.get(2).number_value(scope),
        args.get(3).number_value(scope),
    ) else {
        return;
    };
    let radii = args.get(4);
    let raw_r = if radii.is_array() {
        Local::<v8::Array>::try_from(radii)
            .ok()
            .and_then(|a| a.get_index(scope, 0))
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0)
    } else if radii.is_number() {
        radii.number_value(scope).unwrap_or(0.0)
    } else if let Some(o) = as_obj(radii) {
        get_prop(scope, o, "x")
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0)
    } else {
        0.0
    };
    let r = (w.abs() / 2.0).min(h.abs() / 2.0).min(raw_r).max(0.0);
    let (Some(move_to), Some(line_to)) =
        (get_fn(scope, this, "moveTo"), get_fn(scope, this, "lineTo"))
    else {
        return;
    };
    let (arc_to, close_path) = (
        get_fn(scope, this, "arcTo"),
        get_fn(scope, this, "closePath"),
    );
    let p0 = [v8_num(scope, x + r), v8_num(scope, y)];
    let _ = move_to.call(scope, this.into(), &p0);
    for (lx, ly, ax1, ay1, ax2, ay2) in [
        (x + w - r, y, x + w, y, x + w, y + r),
        (x + w, y + h - r, x + w, y + h, x + w - r, y + h),
        (x + r, y + h, x, y + h, x, y + h - r),
        (x, y + r, x, y, x + r, y),
    ] {
        let lp = [v8_num(scope, lx), v8_num(scope, ly)];
        let _ = line_to.call(scope, this.into(), &lp);
        if let Some(af) = arc_to {
            let ap = [
                v8_num(scope, ax1),
                v8_num(scope, ay1),
                v8_num(scope, ax2),
                v8_num(scope, ay2),
                v8_num(scope, r),
            ];
            let _ = af.call(scope, this.into(), &ap);
        }
    }
    if let Some(cf) = close_path {
        let _ = cf.call(scope, this.into(), &[]);
    }
}

fn to_idl_long(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, iface: &str) -> Option<i64> {
    let n = to_number_or_fail(
        scope,
        v,
        &format!("Failed to execute 'createValueRange' on '{iface}'"),
    )?;
    Some(if !n.is_finite() || n == 0.0 {
        0
    } else {
        n.trunc().clamp(-2_147_483_648.0, 2_147_483_647.0) as i64
    })
}

unsafe extern "C" fn cb_create_value_range(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let cn = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "HTMLInputElement"
    } else {
        "HTMLTextAreaElement"
    };
    let this = args.this();
    if !check_brand(scope, global, this.into(), cn)
        || !require_args(scope, &args, 2, "createValueRange", cn)
    {
        return;
    }
    let val_len = match get_prop(scope, this, "value") {
        Some(v) if !v.is_null_or_undefined() => {
            let Some(vs) = v.to_string(scope) else {
                return;
            };
            vs.length() as i64
        }
        _ => 0,
    };
    let (Some(s), Some(mut e)) = (
        to_idl_long(scope, args.get(0), cn),
        to_idl_long(scope, args.get(1), cn),
    ) else {
        return;
    };
    if s < 0 || e < 0 || s > val_len || e > val_len {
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
    let Some(r) = proto_of(scope, global, "OpaqueRange").and_then(|p| obj_create_proto(scope, p))
    else {
        return;
    };
    let (sv, ev) = (
        v8::Number::new(scope, s as f64),
        v8::Number::new(scope, e as f64),
    );
    set_prop(scope, r, "_so", sv.into());
    set_prop(scope, r, "_eo", ev.into());
    rv.set(r.into());
}

// Data = (dead_wm_slot << 2) | op: 0=disconnect, 1=getBoundingClientRect, 2=getClientRects
unsafe extern "C" fn cb_opaque_method(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let this = args.this();
    if !check_brand(scope, global, this.into(), "OpaqueRange") {
        return;
    }
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let dslot = packed >> 2;
    match packed & 3 {
        0 => {
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, this, "_so", z.into());
            set_prop(scope, this, "_eo", z.into());
            if let Some(wm) = read_slot_obj(scope, global, dslot) {
                let tv = v8::Boolean::new(scope, true);
                wm_set(scope, wm, this.into(), tv.into());
            }
        }
        1 => {
            if let Some(r) = new_global(scope, global, "DOMRect", &[]) {
                rv.set(r.into());
            }
        }
        2 => {
            let is_dead = read_slot_obj(scope, global, dslot)
                .and_then(|wm| wm_get(scope, wm, this.into()))
                .is_some_and(|v| v.boolean_value(scope));
            let rects = if is_dead {
                v8::Array::new(scope, 0)
            } else {
                let arr = v8::Array::new(scope, 1);
                if let Some(r) = new_global(scope, global, "DOMRect", &[]) {
                    arr.set_index(scope, 0, r.into());
                }
                arr
            };
            if let Some(res) = call_global(scope, global, "__diting_mkRectList", &[rects.into()]) {
                rv.set(res);
            }
        }
        _ => {}
    }
}

pub(super) fn install_tail_canvas_range(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    wm: Local<v8::Object>,
) {
    if let Some(cp) = proto_of(scope, global, "HTMLCanvasElement") {
        def_m_i32(scope, cp, "captureStream", 0, cb_canvas_method, 9);
        def_m_i32(
            scope,
            cp,
            "transferControlToOffscreen",
            0,
            cb_canvas_method,
            10,
        );
        def_attr_rw(scope, global, cp, "content", "content", 2);
        install_on_handlers(
            scope,
            global,
            wm,
            "HTMLCanvasElement",
            &["paint", "elementgeometryupdate"],
        );
    }
    for (i, &(iface, method, len, _, _)) in CANVAS_EL_SPECS.iter().enumerate() {
        if let Some(p) = proto_of(scope, global, iface) {
            def_m_i32(scope, p, method, len, cb_canvas_method, i as i32);
        }
    }
    for (cn, kind) in [
        ("CanvasRenderingContext2D", 11),
        ("OffscreenCanvasRenderingContext2D", 12),
    ] {
        if let Some(p) = proto_of(scope, global, cn) {
            def_m_i32(scope, p, "drawElementImage", 3, cb_canvas_method, kind);
        }
    }
    if let Some(p2d) = proto_of(scope, global, "Path2D") {
        def_method_if_missing(scope, p2d, "roundRect", 4, cb_path2d_round_rect, None);
    }
    if proto_of(scope, global, "OpaqueRange").is_some() {
        for (code, cn, anchor) in [
            (0, "HTMLInputElement", "webkitEntries"),
            (1, "HTMLTextAreaElement", "setSelectionRange"),
        ] {
            if let Some(p) = proto_of(scope, global, cn) {
                def_m_i32(scope, p, "createValueRange", 2, cb_create_value_range, code);
                seat_after(scope, p, anchor, "createValueRange");
            }
        }
    }
    if let Some(orp) = proto_of(scope, global, "OpaqueRange") {
        if let Some(dead_wm) = new_wm(scope, global) {
            let dslot = alloc_patch_slot(scope, global, dead_wm.into());
            for (op, name) in [
                (0, "disconnect"),
                (1, "getBoundingClientRect"),
                (2, "getClientRects"),
            ] {
                def_m_i32(scope, orp, name, 0, cb_opaque_method, (dslot << 2) | op);
            }
            seat_proto_str(
                scope,
                orp,
                "disconnect getBoundingClientRect getClientRects constructor",
            );
        }
    }
}
