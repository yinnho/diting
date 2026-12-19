//! Phase D1o: Native `CanvasRenderingContext2D` interface installation, `font`
//! prototype accessor, `__diting_canvasGetContext`, `__diting_canvasToDataURL`,
//! `__diting_canvasToBlob`, and `__diting_flush_canvas_bitmaps`.

use v8::{Local, PropertyAttribute};

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::canvas2d_draw_d1o::{c2d_state, init_c2d_state, install_c2d_draw_methods};
use super::canvas2d_text_d1o::{
    cb_c2d_fill_text, cb_c2d_measure_text, cb_c2d_stroke_text, install_text_metrics,
};
use super::finalize_window::{make_native_fn, new_weak_map, wm_get, wm_set, RawCb};
use super::value_families::{build_iface, seal_iface};
use super::webrtc_media_d1n::lift_slot;

crate::webidl::v8_util::ext_refs!(=>
    cb_c2d_ctor, cb_c2d_canvas_get, cb_c2d_font_acc, cb_c2d_parse_color, cb_gl_proxy_get,
    cb_canvas_get_context, cb_canvas_to_data_url_raw, cb_canvas_to_blob_raw,
    cb_flush_canvas_bitmaps,
);

use super::convert::throw_type_error as throw_type_err;

use super::v8_util::{
    as_fn, as_obj, idx_obj, prop_bool, prop_f64, prop_fn, prop_i32, prop_obj, prop_u32,
    set_prop_bool, set_prop_str, webidl_cb,
};

pub(super) use super::css_color::parse_canvas_color as parse_css_color;

pub(super) fn get_ops_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, global, "_OPS")
        .or_else(|| get_prop(scope, global, "__diting_ops"))
        .and_then(as_obj)
}

fn def_hidden_own(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, name);
    let _ = obj.define_own_property(scope, k.into(), val, PropertyAttribute::DONT_ENUM);
}

fn canvas_dim_or_default(
    scope: &mut v8::PinScope<'_, '_>,
    canvas: Local<'_, v8::Object>,
    prop: &str,
    def_val: i32,
) -> i32 {
    prop_i32(scope, canvas, prop)
        .filter(|&n| n != 0)
        .unwrap_or(def_val)
}

fn mint_c2d<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    canvas: Local<'_, v8::Object>,
    existing_this: Option<Local<'s, v8::Object>>,
) -> Option<Local<'s, v8::Object>> {
    let ctx = if let Some(t) = existing_this {
        t
    } else {
        let p = prop_obj(scope, global, "CanvasRenderingContext2D")
            .and_then(|c| get_prop(scope, c, "prototype"))
            .or_else(|| {
                prop_obj(scope, global, "OffscreenCanvasRenderingContext2D")
                    .and_then(|c| get_prop(scope, c, "prototype"))
            })?;
        let oc = prop_obj(scope, global, "Object")?;
        call_method(scope, oc, "create", &[p]).and_then(as_obj)?
    };
    if let Some(ls) = lift_slot(scope, global, ctx) {
        set_prop(scope, ls, "canvas", canvas.into());
    }
    let w = canvas_dim_or_default(scope, canvas, "width", 300);
    let h = canvas_dim_or_default(scope, canvas, "height", 150);
    init_c2d_state(scope, global, ctx, w, h, true);
    Some(ctx)
}

webidl_cb!(fn cb_c2d_ctor(scope, args) {
    if args.new_target().is_undefined() {
        throw_type_err(
            scope,
            "Class constructor CanvasRenderingContext2D cannot be invoked without 'new'",
        );
        return;
    }
    let c_arg = args.get(0);
    if c_arg.is_null_or_undefined() || !c_arg.is_object() {
        throw_type_err(
            scope,
            "Failed to construct 'CanvasRenderingContext2D': Illegal constructor",
        );
        return;
    }
    let Some(canvas) = as_obj(c_arg) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let _ = mint_c2d(scope, global, canvas, Some(args.this()));
});

webidl_cb!(fn cb_c2d_parse_color(scope, args, mut rv) {
    let raw = if args.get(0).is_null_or_undefined() {
        String::new()
    } else {
        args.get(0).to_rust_string_lossy(scope)
    };
    let [r, g, b, a] = parse_css_color(&raw);
    let arr = v8::Array::new(scope, 4);
    arr.set_index(scope, 0, v8::Integer::new(scope, i32::from(r)).into());
    arr.set_index(scope, 1, v8::Integer::new(scope, i32::from(g)).into());
    arr.set_index(scope, 2, v8::Integer::new(scope, i32::from(b)).into());
    arr.set_index(scope, 3, v8::Integer::new(scope, i32::from(a)).into());
    rv.set(arr.into());
});

webidl_cb!(fn cb_c2d_font_acc(scope, global, args, mut rv) {
    let Some(wm) = prop_obj(scope, global, "_dFontSlots") else {
        return;
    };
    if args.data().int32_value(scope).unwrap_or(0) == 0 {
        // get font
        let s = wm_get(scope, wm, args.this().into())
            .and_then(as_obj)
            .and_then(|sp| get_prop(scope, sp, "serial"))
            .unwrap_or_else(|| v8_str(scope, "10px sans-serif").into());
        rv.set(s);
    } else {
        // set font(v)
        let v = args.get(0);
        if let Some(sp) = call_global(scope, global, "_ditingParseFont", &[v])
            .filter(|x| !x.is_null_or_undefined())
        {
            wm_set(scope, wm, args.this().into(), sp);
        }
    }
});

webidl_cb!(fn cb_gl_proxy_get(scope, args, mut rv) {
    let target = args.get(0);
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if let Some(refl) = prop_obj(scope, global, "Reflect") {
        if let Some(res) = call_method(scope, refl, "get", &[target, prop, target]) {
            rv.set(res);
        }
    }
});

webidl_cb!(fn cb_canvas_get_context(scope, global, args, mut rv) {
    let this = args.this();

    // Fold pre-ctx own data `width`/`height` into HTML attribute if `setAttribute` exists
    if get_prop(scope, this, "setAttribute").is_some_and(|v| v.is_function()) {
        if let Some(oc) = prop_obj(scope, global, "Object") {
            for dim in ["width", "height"] {
                let dk = v8_str(scope, dim);
                if let Some(desc) = call_method(
                    scope,
                    oc,
                    "getOwnPropertyDescriptor",
                    &[this.into(), dk.into()],
                )
                .and_then(as_obj)
                {
                    let vk = v8_str(scope, "value");
                    let has_val = desc.has(scope, vk.into()).unwrap_or(false);
                    let cfg = prop_bool(scope, desc, "configurable");
                    if has_val && cfg {
                        let raw_n = prop_f64(scope, desc, "value").unwrap_or(f64::NAN);
                        let mut vi = if raw_n.is_finite() && raw_n >= 0.0 {
                            raw_n.floor() as i32
                        } else {
                            0
                        };
                        if vi > 32767 {
                            vi = 32767;
                        }
                        let vs = v8_str(scope, &vi.to_string());
                        let _ = call_method(scope, this, "setAttribute", &[dk.into(), vs.into()]);
                        v8::tc_scope!(let tc, scope);
                        this.delete(tc, dk.into());
                    }
                }
            }
        }
    }

    let type_arg = args.get(0);
    if !type_arg.is_string() {
        rv.set_null();
        return;
    }
    let type_s = type_arg.to_rust_string_lossy(scope);
    let ctx_norm = if type_s == "experimental-webgl" {
        "webgl"
    } else {
        type_s.as_str()
    };
    if let Some(existing_t) =
        get_prop(scope, this, "_ctxType").filter(|v| !v.is_null_or_undefined() && v.is_string())
    {
        if existing_t.to_rust_string_lossy(scope) != ctx_norm {
            rv.set_null();
            return;
        }
    }

    if type_s == "2d" {
        if let Some(existing) = get_prop(scope, this, "_ctx").filter(|v| !v.is_null_or_undefined())
        {
            rv.set(existing);
            return;
        }
        if let Some(ctx) = mint_c2d(scope, global, this, None) {
            let nv = v8_str(scope, ctx_norm);
            def_hidden_own(scope, this, "_ctxType", nv.into());
            def_hidden_own(scope, this, "_ctx", ctx.into());
            rv.set(ctx.into());
            return;
        }
        rv.set_null();
        return;
    }

    if matches!(type_s.as_str(), "webgl" | "experimental-webgl" | "webgl2") {
        if let Some(existing_gl) =
            get_prop(scope, this, "_glCtx").filter(|v| !v.is_null_or_undefined())
        {
            rv.set(existing_gl);
            return;
        }
        let iface_name = if type_s == "webgl2" {
            "WebGL2RenderingContext"
        } else {
            "WebGLRenderingContext"
        };
        let (Some(gl_proto), Some(oc)) = (
            prop_obj(scope, global, iface_name).and_then(|c| get_prop(scope, c, "prototype")),
            prop_obj(scope, global, "Object"),
        ) else {
            rv.set_null();
            return;
        };
        let base = v8::Object::new(scope);
        let _ = call_method(scope, oc, "setPrototypeOf", &[base.into(), gl_proto]);

        // Parse WebGLContextAttributes BEFORE installing on `this` so TypeError leaves `this` clean
        let attrs_out = v8::Object::new(scope);
        let opt_arg = args.get(1);
        if !opt_arg.is_null_or_undefined() && opt_arg.is_object() {
            if let Some(o) = as_obj(opt_arg) {
                for k in [
                    "alpha",
                    "antialias",
                    "depth",
                    "desynchronized",
                    "failIfMajorPerformanceCaveat",
                    "premultipliedAlpha",
                    "preserveDrawingBuffer",
                    "stencil",
                    "xrCompatible",
                ] {
                    if let Some(v) = get_prop(scope, o, k).filter(|x| !x.is_undefined()) {
                        let b = v.boolean_value(scope);
                        set_prop_bool(scope, attrs_out, k, b);
                    }
                }
                if let Some(pp_v) =
                    get_prop(scope, o, "powerPreference").filter(|x| !x.is_undefined())
                {
                    let Some(pp_v8) = pp_v.to_string(scope) else {
                        return;
                    };
                    let pp = pp_v8.to_rust_string_lossy(scope);
                    if !matches!(pp.as_str(), "default" | "high-performance" | "low-power") {
                        throw_type_err(
                            scope,
                            &format!(
                                "Failed to execute 'getContext' on 'HTMLCanvasElement': Failed to read the 'powerPreference' property from 'WebGLContextAttributes': The provided value '{pp}' is not a valid enum value of type WebGLPowerPreference."
                            ),
                        );
                        return;
                    }
                    set_prop(scope, attrs_out, "powerPreference", pp_v8.into());
                }
            }
        }

        let handler = v8::Object::new(scope);
        if let Some(gf) = make_native_fn(scope, cb_gl_proxy_get, "get", 2, None) {
            set_prop(scope, handler, "get", gf.into());
        }
        let Some(gl_proxy) = super::dispatch::new_platform_proxy(scope, base, handler) else {
            rv.set_null();
            return;
        };
        if let Some(wm) = prop_obj(scope, global, "_glBaseOf") {
            wm_set(scope, wm, gl_proxy.into(), base.into());
        }
        if let Some(wm) = prop_obj(scope, global, "_glCanvasMap") {
            wm_set(scope, wm, base.into(), this.into());
        }
        if let Some(wm) = prop_obj(scope, global, "_glAttrs") {
            let iw = prop_i32(scope, this, "width")
                .unwrap_or(300)
                .clamp(0, 16384);
            let ih = prop_i32(scope, this, "height")
                .unwrap_or(150)
                .clamp(0, 16384);
            let iwv = v8::Integer::new(scope, iw);
            let ihv = v8::Integer::new(scope, ih);
            set_prop(scope, attrs_out, "_initVpW", iwv.into());
            set_prop(scope, attrs_out, "_initVpH", ihv.into());
            wm_set(scope, wm, base.into(), attrs_out.into());
        }
        let nv = v8_str(scope, ctx_norm);
        def_hidden_own(scope, this, "_ctxType", nv.into());
        def_hidden_own(scope, this, "_glCtx", gl_proxy.into());
        rv.set(gl_proxy.into());
        return;
    }

    rv.set_null();
});

enum EncodedCanvas {
    Jpeg(Vec<u8>),
    Png(Vec<u8>),
}

fn encode_canvas_bytes(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    canvas: Local<'_, v8::Object>,
    type_val: Local<'_, v8::Value>,
    qual_val: Local<'_, v8::Value>,
) -> Option<EncodedCanvas> {
    let ops = get_ops_obj(scope, global)?;
    let jt = if type_val.is_null_or_undefined() {
        String::new()
    } else {
        type_val
            .to_rust_string_lossy(scope)
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    };
    let is_jpeg = matches!(jt.as_str(), "image/jpeg" | "image/jpg" | "jpeg" | "jpg");
    let q = if qual_val.is_number() {
        qual_val
            .number_value(scope)
            .filter(|&n| n.is_finite() && (0.0..=1.0).contains(&n))
            .unwrap_or(0.92)
    } else {
        0.92
    };

    if let Some(ctx) = prop_obj(scope, canvas, "_ctx") {
        if let Some(st) = c2d_state(scope, global, ctx) {
            let has_op = if is_jpeg {
                get_prop(scope, ops, "op_canvas_jpeg").is_some_and(|v| v.is_function())
            } else {
                get_prop(scope, ops, "op_canvas_png").is_some_and(|v| v.is_function())
            };
            if has_op {
                let w = prop_i32(scope, st, "w").unwrap_or(300);
                let h = prop_i32(scope, st, "h").unwrap_or(150);
                if let Some(ab) = get_prop(scope, st, "ab")
                    .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
                {
                    let px = v8::Uint8Array::new(scope, ab, 0, ab.byte_length())?;
                    let wv = v8::Integer::new(scope, w);
                    let hv = v8::Integer::new(scope, h);
                    if is_jpeg {
                        let qv = v8::Number::new(scope, q);
                        let jpg_opt = {
                            v8::tc_scope!(let tc, scope);
                            call_method(
                                tc,
                                ops,
                                "op_canvas_jpeg",
                                &[wv.into(), hv.into(), px.into(), qv.into()],
                            )
                            .filter(|_| !tc.has_caught())
                        };
                        if let Some(jv) = jpg_opt {
                            let bytes = super::fetch_helpers_d1j::read_bytes_from_val(scope, jv);
                            return Some(EncodedCanvas::Jpeg(bytes));
                        }
                    }
                    let png_opt = {
                        v8::tc_scope!(let tc, scope);
                        call_method(tc, ops, "op_canvas_png", &[wv.into(), hv.into(), px.into()])
                            .filter(|_| !tc.has_caught())
                    };
                    if let Some(pv) = png_opt {
                        let bytes = super::fetch_helpers_d1j::read_bytes_from_val(scope, pv);
                        return Some(EncodedCanvas::Png(bytes));
                    }
                }
            }
        }
    }

    // Blank canvas fallback via `op_canvas_png`
    if get_prop(scope, ops, "op_canvas_png").is_some_and(|v| v.is_function()) {
        let w = canvas_dim_or_default(scope, canvas, "width", 300).max(0);
        let h = canvas_dim_or_default(scope, canvas, "height", 150).max(0);
        let blen = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .filter(|&n| n <= 64 * 1024 * 1024)?;
        let ab = v8::ArrayBuffer::new(scope, blen);
        let px = v8::Uint8Array::new(scope, ab, 0, blen)?;
        let wv = v8::Integer::new(scope, w);
        let hv = v8::Integer::new(scope, h);
        let png_opt = {
            v8::tc_scope!(let tc, scope);
            call_method(tc, ops, "op_canvas_png", &[wv.into(), hv.into(), px.into()])
                .filter(|_| !tc.has_caught())
        };
        if let Some(pv) = png_opt {
            let bytes = super::fetch_helpers_d1j::read_bytes_from_val(scope, pv);
            return Some(EncodedCanvas::Png(bytes));
        }
    }
    None
}

webidl_cb!(fn cb_canvas_to_data_url_raw(scope, global, args, mut rv) {
    if let Some(enc) = encode_canvas_bytes(scope, global, args.this(), args.get(0), args.get(1)) {
        let s = match enc {
            EncodedCanvas::Jpeg(b) => {
                format!(
                    "data:image/jpeg;base64,{}",
                    super::fetch_helpers_d1j::encode_base64(&b)
                )
            }
            EncodedCanvas::Png(b) => {
                format!(
                    "data:image/png;base64,{}",
                    super::fetch_helpers_d1j::encode_base64(&b)
                )
            }
        };
        rv.set(v8_str(scope, &s).into());
        return;
    }
    let fp_k = v8_str(scope, "canvasFingerprint");
    if let Some(fp) = call_global(scope, global, "_fp", &[fp_k.into()]) {
        rv.set(fp);
    }
});

webidl_cb!(fn cb_canvas_to_blob_raw(scope, args) {
    let Some(cb) = as_fn(args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(blob_ctor) = prop_fn(scope, global, "Blob") else {
        return;
    };
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    if let Some(enc) = encode_canvas_bytes(scope, global, args.this(), args.get(1), args.get(2)) {
        let (bytes, mime) = match enc {
            EncodedCanvas::Jpeg(b) => (b, "image/jpeg"),
            EncodedCanvas::Png(b) => (b, "image/png"),
        };
        let u8a = super::fetch_helpers_d1j::vec_to_u8_array(scope, &bytes);
        let bparts = v8::Array::new_with_elements(scope, &[u8a.into()]);
        let opts = v8::Object::new(scope);
        set_prop_str(scope, opts, "type", mime);
        if let Some(blob) = blob_ctor.new_instance(scope, &[bparts.into(), opts.into()]) {
            let _ = cb.call(scope, undef, &[blob.into()]);
        }
        return;
    }
    let empty = v8_str(scope, "");
    let bparts = v8::Array::new_with_elements(scope, &[empty.into()]);
    if let Some(blob) = blob_ctor.new_instance(scope, &[bparts.into()]) {
        let _ = cb.call(scope, undef, &[blob.into()]);
    }
});

webidl_cb!(fn cb_flush_canvas_bitmaps(scope, global, _, mut rv) {
    let Some(ops) = get_ops_obj(scope, global) else {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    };
    if !get_prop(scope, ops, "op_canvas_store").is_some_and(|v| v.is_function()) {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    }
    let Some(doc) = prop_obj(scope, global, "document") else {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    };
    let sel = v8_str(scope, "canvas");
    let Some(els) = call_method(scope, doc, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    };
    let len = prop_u32(scope, els, "length").unwrap_or(0);
    let mut count = 0i32;
    for i in 0..len {
        let Some(el) = idx_obj(scope, els, i) else {
            continue;
        };
        let Some(nid) = get_prop(scope, el, "_nid").filter(|v| !v.is_undefined()) else {
            continue;
        };
        let Some(ctx) = prop_obj(scope, el, "_ctx") else {
            continue;
        };
        let Some(st) = c2d_state(scope, global, ctx) else {
            continue;
        };
        let w = prop_i32(scope, st, "w").unwrap_or(0);
        let h = prop_i32(scope, st, "h").unwrap_or(0);
        let Some(ab) =
            get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
        else {
            continue;
        };
        let Some(px) = v8::Uint8Array::new(scope, ab, 0, ab.byte_length()) else {
            continue;
        };
        let wv = v8::Integer::new(scope, w);
        let hv = v8::Integer::new(scope, h);
        v8::tc_scope!(let tc, scope);
        if call_method(
            tc,
            ops,
            "op_canvas_store",
            &[nid, wv.into(), hv.into(), px.into()],
        )
        .filter(|_| !tc.has_caught())
        .is_some_and(|v| v.boolean_value(tc))
        {
            count += 1;
        }
    }
    rv.set(v8::Integer::new(scope, count).into());
});

webidl_cb!(fn cb_c2d_canvas_get(scope, global, args, mut rv) {
    let this = args.this();
    if !super::value_families::is_instance_of_global(
        scope,
        global,
        this.into(),
        "OffscreenCanvasRenderingContext2D",
    ) && !super::value_families::is_instance_of_global(
        scope,
        global,
        this.into(),
        "CanvasRenderingContext2D",
    ) {
        super::convert::illegal_invocation(scope);
        return;
    }
    if let Some(ls) = lift_slot(scope, global, this) {
        if let Some(c) = get_prop(scope, ls, "canvas") {
            rv.set(c);
            return;
        }
    }
    rv.set_null();
});

pub fn install_offscreen_canvas2d(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(p) = prop_obj(scope, global, "OffscreenCanvasRenderingContext2D")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    else {
        return;
    };
    install_c2d_draw_methods(scope, global, p, false);
    let off_flag = v8::Integer::new(scope, 1);
    for (name, len, cb) in [
        ("fillText", 3, cb_c2d_fill_text as RawCb),
        ("strokeText", 3, cb_c2d_stroke_text as RawCb),
        ("measureText", 1, cb_c2d_measure_text as RawCb),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, Some(off_flag.into())) {
            let k = v8_str(scope, name);
            let _ = p.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }
    if let Some(gf) = make_native_fn(scope, cb_c2d_canvas_get, "get canvas", 0, None) {
        def_acc_on(scope, global, p, "canvas", gf, None);
    }
    let z = v8::Integer::new(scope, 0);
    let one = v8::Integer::new(scope, 1);
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_c2d_font_acc, "get font", 0, Some(z.into())),
        make_native_fn(scope, cb_c2d_font_acc, "set font", 1, Some(one.into())),
    ) {
        def_acc_on(scope, global, p, "font", gf, Some(sf));
    }
    if let (Some(c2d_p), Some(oc)) = (
        prop_obj(scope, global, "CanvasRenderingContext2D")
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj),
        prop_obj(scope, global, "Object"),
    ) {
        let copy_keys = [
            "textAlign",
            "textBaseline",
            "globalCompositeOperation",
            "strokeStyle",
            "fillStyle",
            "globalAlpha",
            "lineWidth",
            "lang",
            "direction",
            "fontKerning",
            "fontStretch",
            "fontVariantCaps",
            "letterSpacing",
            "textRendering",
            "wordSpacing",
            "filter",
            "imageSmoothingQuality",
            "shadowColor",
            "lineCap",
            "lineJoin",
            "imageSmoothingEnabled",
            "shadowOffsetX",
            "shadowOffsetY",
            "shadowBlur",
            "miterLimit",
            "lineDashOffset",
            "createLinearGradient",
            "createRadialGradient",
            "createConicGradient",
            "createPattern",
            "getLineDash",
            "setLineDash",
            "isContextLost",
            "getContextAttributes",
            "reset",
            "roundRect",
        ];
        for name in copy_keys {
            let k = v8_str(scope, name);
            if let Some(desc) = call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[c2d_p.into(), k.into()],
            )
            .filter(|v| v.is_object())
            {
                let _ = call_method(scope, oc, "defineProperty", &[p.into(), k.into(), desc]);
            }
        }
    }
}

pub fn install_canvas2d(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    install_text_metrics(scope, global);

    if let Some(c2d_wm) = new_weak_map(scope, global) {
        super::dom_shims_d1c::install_hidden_val(scope, global, "__diting_c2d_wm", c2d_wm.into());
    }

    if let Some((ctor, p)) = build_iface(
        scope,
        global,
        "CanvasRenderingContext2D",
        1,
        cb_c2d_ctor,
        None,
    ) {
        install_c2d_draw_methods(scope, global, p, true);

        for (name, len, cb) in [
            ("fillText", 3, cb_c2d_fill_text as RawCb),
            ("strokeText", 3, cb_c2d_stroke_text as RawCb),
            ("measureText", 1, cb_c2d_measure_text as RawCb),
            ("_parseColor", 1, cb_c2d_parse_color as RawCb),
        ] {
            if let Some(f) = make_native_fn(scope, cb, name, len, None) {
                let k = v8_str(scope, name);
                let _ =
                    p.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
            }
        }

        // `font` prototype accessor (`rw:ec`, backed by `_dFontSlots`)
        let z = v8::Integer::new(scope, 0);
        let one = v8::Integer::new(scope, 1);
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_c2d_font_acc, "get font", 0, Some(z.into())),
            make_native_fn(scope, cb_c2d_font_acc, "set font", 1, Some(one.into())),
        ) {
            def_acc_on(scope, global, p, "font", gf, Some(sf));
        }

        seal_iface(scope, ctor, p);
    }

    for (name, len, cb) in [
        (
            "__diting_canvasGetContext",
            1,
            cb_canvas_get_context as RawCb,
        ),
        (
            "__diting_canvasToDataURL",
            2,
            cb_canvas_to_data_url_raw as RawCb,
        ),
        ("__diting_canvasToBlob", 3, cb_canvas_to_blob_raw as RawCb),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, None) {
            super::dom_shims_d1c::install_hidden_val(scope, global, name, f.into());
        }
    }

    if let Some(flush_fn) = make_native_fn(
        scope,
        cb_flush_canvas_bitmaps,
        "__diting_flush_canvas_bitmaps",
        0,
        None,
    ) {
        super::dom_shims_d1c::install_hidden_val(
            scope,
            global,
            "__diting_flush_canvas_bitmaps",
            flush_fn.into(),
        );
    }
}
