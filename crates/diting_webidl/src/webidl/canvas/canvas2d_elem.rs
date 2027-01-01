//! Native `CanvasRenderingContext2D` interface installation, `font`
//! prototype accessor, `__diting_canvasGetContext`, `__diting_canvasToDataURL`,
//! `__diting_canvasToBlob`, and `__diting_flush_canvas_bitmaps`.

use crate::webidl::core::v8_helpers::rv_opt;
use v8::{Local, PropertyAttribute};

use super::canvas_font::PRIV_C2D_FONT;
use super::canvas2d_draw::{c2d_state, init_c2d_state, install_c2d_draw_methods};
use super::canvas2d_raster::{
    C2D_PACKED_FIELD_COUNT, c2d_id_of, with_c2d_native, with_c2d_native_mut,
};
use super::canvas2d_text::{
    cb_c2d_fill_text, cb_c2d_measure_text, cb_c2d_stroke_text, install_text_metrics,
};
use super::webgl_ext::{PRIV_GL_ATTRS, PRIV_GL_CANVAS};
use crate::webidl::core::value_families::{build_iface, seal_iface};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{RawCb, make_native_fn, make_native_fn_fast};
use crate::webidl::media::audio_nodes::def_acc_on;
use crate::webidl::media::webrtc_media::lift_slot;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_c2d_ctor, cb_c2d_canvas_get, cb_c2d_font_acc, cb_c2d_parse_color, cb_gl_proxy_get,
    cb_canvas_get_context, cb_canvas_to_data_url_raw, cb_canvas_to_blob_raw,
    cb_flush_canvas_bitmaps,
);

use crate::webidl::core::convert::throw_type_error as throw_type_err;

use crate::webidl::core::v8_util::{
    as_fn, as_obj, idx_obj, priv_get_obj, priv_set, prop_bool, prop_f64, prop_fn, prop_i32,
    prop_obj, prop_u32, set_prop_bool, set_prop_str, webidl_cb,
};

pub(crate) use crate::webidl::cssom::css_color::parse_canvas_color as parse_css_color;

pub(crate) fn get_ops_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, global, "_OPS")
        .and_then(as_obj)
        .or_else(|| {
            crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                .and_then(|tg| get_prop(scope, tg, "_OPS").and_then(as_obj))
        })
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

const PRIV_C2D_ALLOC: &[u8] = b"diting#c2d_alloc";

fn alloc_monomorphic_c2d<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(af) = crate::webidl::core::v8_util::priv_get_fn(scope, proto, PRIV_C2D_ALLOC) {
        return af.new_instance(scope, &[]);
    }
    let tmpl =
        v8::FunctionTemplate::builder_raw(crate::webidl::core::v8_util::cb_noop).build(scope);
    tmpl.instance_template(scope)
        .set_internal_field_count(C2D_PACKED_FIELD_COUNT);
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = crate::webidl::core::v8_util::istr(scope, b"prototype");
    let _ = alloc_fn.set(scope, pk.into(), proto.into());
    priv_set(scope, proto, PRIV_C2D_ALLOC, alloc_fn.into());
    alloc_fn.new_instance(scope, &[])
}

fn mint_c2d<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    canvas: Local<'_, v8::Object>,
    existing_this: Option<Local<'s, v8::Object>>,
) -> Option<Local<'s, v8::Object>> {
    let top_global = if crate::dom_wrapper::has_child_iframes(scope) {
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .unwrap_or_else(|| Local::new(scope, global))
    } else {
        Local::new(scope, global)
    };
    let ctx = if let Some(t) = existing_this {
        t
    } else {
        let host_p = prop_obj(scope, top_global, "CanvasRenderingContext2D")
            .and_then(|c| get_prop(scope, c, "prototype"))
            .or_else(|| {
                prop_obj(scope, top_global, "OffscreenCanvasRenderingContext2D")
                    .and_then(|c| get_prop(scope, c, "prototype"))
            })
            .and_then(as_obj)?;
        let target_p = if crate::dom_wrapper::has_child_iframes(scope) {
            let rid = crate::webidl::iframe::iframe_proto::receiver_realm_id(scope, canvas);
            let child_win = if rid != 0 {
                crate::dom_wrapper::lookup_creation_realm(scope, rid).and_then(|(_, w)| w)
            } else if !global.strict_equals(top_global.into()) {
                Some(Local::new(scope, global))
            } else {
                None
            };
            if let Some(win) = child_win {
                let cp = crate::webidl::iframe::iframe_proto::win_child_proto(
                    scope, top_global, win, host_p,
                );
                super::canvas2d_path_fast::ensure_child_c2d_fast_apis(
                    scope, top_global, win, host_p, cp,
                );
                cp
            } else {
                host_p
            }
        } else {
            host_p
        };
        alloc_monomorphic_c2d(scope, target_p)?
    };
    if let Some(ls) = lift_slot(scope, top_global, ctx) {
        set_prop(scope, ls, "canvas", canvas.into());
    }
    let w = canvas_dim_or_default(scope, canvas, "width", 300);
    let h = canvas_dim_or_default(scope, canvas, "height", 150);
    init_c2d_state(scope, top_global, ctx, w, h, true);
    Some(ctx)
}

webidl_cb!(fn cb_c2d_ctor(scope, args) -> Option<()> {
    if args.new_target().is_undefined() {
        throw_type_err(
            scope,
            "Class constructor CanvasRenderingContext2D cannot be invoked without 'new'",
        );
        return None;
    }
    let c_arg = args.get(0);
    if c_arg.is_null_or_undefined() || !c_arg.is_object() {
        throw_type_err(
            scope,
            "Failed to construct 'CanvasRenderingContext2D': Illegal constructor",
        );
        return None;
    }
    let canvas = as_obj(c_arg)?;
    let global = scope.get_current_context().global(scope);
    let _ = mint_c2d(scope, global, canvas, Some(args.this()));
});

webidl_cb!(fn cb_c2d_parse_color(scope, args, mut rv) {
    let raw = if args.get(0).is_null_or_undefined() {
        String::new()
    } else {
        args.get(0).to_rust_string_lossy(scope)
    };
    let [r, g, b, a] = super::canvas2d_circle::blend::try_parse_fast_canvas_color(&raw)
        .unwrap_or_else(|| parse_css_color(&raw));
    let arr = v8::Array::new(scope, 4);
    arr.set_index(scope, 0, v8::Integer::new(scope, i32::from(r)).into());
    arr.set_index(scope, 1, v8::Integer::new(scope, i32::from(g)).into());
    arr.set_index(scope, 2, v8::Integer::new(scope, i32::from(b)).into());
    arr.set_index(scope, 3, v8::Integer::new(scope, i32::from(a)).into());
    rv.set(arr.into());
});

pub(super) fn set_c2d_font_val(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    v: Local<'_, v8::Value>,
) {
    let c2d_id = super::canvas2d_raster::c2d_id_of(scope, this);
    if c2d_id.is_none() && !super::canvas_api::check_ctx_receiver(scope, this) {
        return;
    }
    let raw_opt = if let Ok(vs) = Local::<v8::String>::try_from(v) {
        let mut buf = [0u8; 160];
        if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, vs, &mut buf) {
            if let Some(id) = c2d_id
                && super::canvas2d_raster::try_fast_set_font_from_lru(id, ascii)
            {
                return;
            }
            Some(ascii.to_string())
        } else {
            let s = vs.to_rust_string_lossy(scope);
            if let Some(id) = c2d_id
                && super::canvas2d_raster::try_fast_set_font_from_lru(id, &s)
            {
                return;
            }
            Some(s)
        }
    } else {
        None
    };
    let parse_global = if crate::dom_wrapper::has_child_iframes(scope) {
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .unwrap_or_else(|| Local::new(scope, global))
    } else {
        Local::new(scope, global)
    };
    if let Some(sp) = call_global(scope, parse_global, "_ditingParseFont", &[v])
        .filter(|x| !x.is_null_or_undefined())
    {
        if let (Some(id), Some(sp_obj)) = (c2d_id, as_obj(sp)) {
            if this.internal_field_count() != C2D_PACKED_FIELD_COUNT {
                priv_set(scope, this, PRIV_C2D_FONT, sp);
            }
            super::canvas2d_text::cache_parsed_font_slot(
                scope,
                id,
                raw_opt.unwrap_or_default(),
                sp_obj,
            );
        } else {
            priv_set(scope, this, PRIV_C2D_FONT, sp);
            super::canvas2d_raster::c2d_invalidate_font(scope, this);
        }
    }
}

#[inline(never)]
fn cb_c2d_font_acc_slow(info: &v8::FunctionCallbackInfo) {
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = v8::ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe cb_scope, info);
    let scope: &mut v8::PinScope<'_, '_> = &mut *cb_scope;
    let this = args.this();
    if args.data().int32_value(scope).unwrap_or(0) == 0 {
        // get font
        if let Some(id) = super::canvas2d_raster::c2d_id_fast(this)
            .or_else(|| super::canvas2d_raster::c2d_id_of(scope, this))
            && let Some(serial_opt) =
                with_c2d_native(id, |ns| ns.font.as_ref().map(|f| f.serial.clone()))
        {
            let s: Local<v8::Value> = match serial_opt {
                Some(ser) => v8_str(scope, &ser).into(),
                None => crate::webidl::core::v8_util::istr(scope, b"10px sans-serif").into(),
            };
            rv.set(s);
            return;
        }
        if !super::canvas_api::check_ctx_receiver(scope, this) {
            return;
        }
        let s = priv_get_obj(scope, this, PRIV_C2D_FONT)
            .and_then(|sp| get_prop(scope, sp, "serial"))
            .unwrap_or_else(|| v8_str(scope, "10px sans-serif").into());
        rv.set(s);
    } else {
        let global = scope.get_current_context().global(scope);
        set_c2d_font_val(scope, global, this, args.get(0));
    }
}

webidl_cb!(@entry pub(super) fn cb_c2d_font_acc(info) {
    let parts = info.get_parts();
    if let Ok(op_i) = Local::<v8::Int32>::try_from(parts.data)
        && op_i.value() == 1
    {
        let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
        if let Some(id) = super::canvas2d_raster::c2d_id_fast(args.this())
            && let Ok(s) = Local::<v8::String>::try_from(args.get(0))
        {
            // SAFETY: `parts.isolate` is the active V8 isolate for this callback.
            let isolate = unsafe { v8::Isolate::ref_from_raw_isolate_ptr_unchecked(&parts.isolate) };
            let mut buf = [0u8; 160];
            if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf)
                && super::canvas2d_raster::try_fast_set_font_from_lru(id, ascii)
            {
                return;
            }
        }
    }
    cb_c2d_font_acc_slow(info);
});

webidl_cb!(fn cb_gl_proxy_get(scope, args, mut rv) {
    let target = args.get(0);
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if let Some(refl) = prop_obj(scope, global, "Reflect") {
        rv_opt(&mut rv, call_method(scope, refl, "get", &[target, prop, target]));
    }
});

webidl_cb!(fn cb_canvas_get_context(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let type_arg = args.get(0);
    // Repeat `canvas.getContext('2d')` fast path (e.g. Perf-Dashboard 42×/iter):
    // when `_ctx` is already cached and no own data `width`/`height` properties
    // exist on the canvas wrapper, skip `Object.getOwnPropertyDescriptor` FFI.
    if let Ok(ts) = Local::<v8::String>::try_from(type_arg) {
        let mut tbuf = [0u8; 8];
        if crate::dom_wrapper::v8_str_ascii_fast(scope, ts, &mut tbuf) == Some("2d") {
            let ctx_k = crate::webidl::core::v8_util::istr(scope, b"_ctx");
            if let Some(existing) = this
                .get(scope, ctx_k.into())
                .filter(|v| !v.is_null_or_undefined())
            {
                let wk = crate::webidl::core::v8_util::istr(scope, b"width");
                let hk = crate::webidl::core::v8_util::istr(scope, b"height");
                if this.has_own_property(scope, wk.into()) != Some(true)
                    && this.has_own_property(scope, hk.into()) != Some(true)
                {
                    rv.set(existing);
                    return None;
                }
            }
        }
    }

    // Fold pre-ctx own data `width`/`height` into HTML attribute if `setAttribute` exists
    if get_prop(scope, this, "setAttribute").is_some_and(|v| v.is_function())
        && let Some(oc) = prop_obj(scope, global, "Object") {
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

    let type_arg = args.get(0);
    if !type_arg.is_string() {
        rv.set_null();
        return None;
    }
    let type_s = type_arg.to_rust_string_lossy(scope);
    let ctx_norm = if type_s == "experimental-webgl" {
        "webgl"
    } else {
        type_s.as_str()
    };
    if let Some(existing_t) =
        get_prop(scope, this, "_ctxType").filter(|v| !v.is_null_or_undefined() && v.is_string())
        && existing_t.to_rust_string_lossy(scope) != ctx_norm {
            rv.set_null();
            return None;
        }

    if type_s == "2d" {
        if let Some(existing) = get_prop(scope, this, "_ctx").filter(|v| !v.is_null_or_undefined())
        {
            rv.set(existing);
            return None;
        }
        if let Some(ctx) = mint_c2d(scope, global, this, None) {
            let nv = v8_str(scope, ctx_norm);
            def_hidden_own(scope, this, "_ctxType", nv.into());
            def_hidden_own(scope, this, "_ctx", ctx.into());
            rv.set(ctx.into());
            return None;
        }
        rv.set_null();
        return None;
    }

    if matches!(type_s.as_str(), "webgl" | "experimental-webgl" | "webgl2") {
        if let Some(existing_gl) =
            get_prop(scope, this, "_glCtx").filter(|v| !v.is_null_or_undefined())
        {
            rv.set(existing_gl);
            return None;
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
            return None;
        };
        let base = v8::Object::new(scope);
        let _ = call_method(scope, oc, "setPrototypeOf", &[base.into(), gl_proto]);

        // Parse WebGLContextAttributes BEFORE installing on `this` so TypeError leaves `this` clean
        let attrs_out = v8::Object::new(scope);
        let opt_arg = args.get(1);
        if !opt_arg.is_null_or_undefined() && opt_arg.is_object()
            && let Some(o) = as_obj(opt_arg) {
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
                    let pp_v8 = pp_v.to_string(scope)?;
                    let pp = pp_v8.to_rust_string_lossy(scope);
                    if !matches!(pp.as_str(), "default" | "high-performance" | "low-power") {
                        throw_type_err(
                            scope,
                            &format!(
                                "Failed to execute 'getContext' on 'HTMLCanvasElement': Failed to read the 'powerPreference' property from 'WebGLContextAttributes': The provided value '{pp}' is not a valid enum value of type WebGLPowerPreference."
                            ),
                        );
                        return None;
                    }
                    set_prop(scope, attrs_out, "powerPreference", pp_v8.into());
                }
            }

        let handler = v8::Object::new(scope);
        if let Some(gf) = make_native_fn(scope, cb_gl_proxy_get, "get", 2, None) {
            set_prop(scope, handler, "get", gf.into());
        }
        let Some(gl_proxy) = crate::webidl::core::dispatch::new_platform_proxy(scope, base, handler) else {
            rv.set_null();
            return None;
        };
        priv_set(scope, base, PRIV_GL_CANVAS, this.into());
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
        priv_set(scope, base, PRIV_GL_ATTRS, attrs_out.into());
        let nv = v8_str(scope, ctx_norm);
        def_hidden_own(scope, this, "_ctxType", nv.into());
        def_hidden_own(scope, this, "_glCtx", gl_proxy.into());
        rv.set(gl_proxy.into());
        return None;
    }

    rv.set_null();
});

pub(crate) enum EncodedCanvas {
    Jpeg(Vec<u8>),
    Png(Vec<u8>),
}

pub(crate) fn encode_canvas_bytes(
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

    let canvas_buf: Option<(i32, i32, Local<v8::ArrayBuffer>)> =
        if let Some(ctx) = prop_obj(scope, canvas, "_ctx") {
            c2d_state(scope, global, ctx).and_then(|st| {
                super::canvas2d_gpu::ensure_cpu_synced(scope, st);
                let w = prop_i32(scope, st, "w").unwrap_or(300);
                let h = prop_i32(scope, st, "h").unwrap_or(150);
                let ab = get_prop(scope, st, "ab")
                    .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
                Some((w, h, ab))
            })
        } else if let Some(gl_ctx) = prop_obj(scope, canvas, "_glCtx") {
            super::webgl_fb::webgl_framebuffer_bytes(scope, global, gl_ctx)
        } else {
            None
        };

    if let Some((w, h, ab)) = canvas_buf {
        let has_op = if is_jpeg {
            get_prop(scope, ops, "op_canvas_jpeg").is_some_and(|v| v.is_function())
        } else {
            get_prop(scope, ops, "op_canvas_png").is_some_and(|v| v.is_function())
        };
        if has_op {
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
                    let bytes = crate::webidl::fetch::fetch_helpers::read_bytes_from_val(scope, jv);
                    return Some(EncodedCanvas::Jpeg(bytes));
                }
            }
            let png_opt = {
                v8::tc_scope!(let tc, scope);
                call_method(tc, ops, "op_canvas_png", &[wv.into(), hv.into(), px.into()])
                    .filter(|_| !tc.has_caught())
            };
            if let Some(pv) = png_opt {
                let bytes = crate::webidl::fetch::fetch_helpers::read_bytes_from_val(scope, pv);
                return Some(EncodedCanvas::Png(bytes));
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
            let bytes = crate::webidl::fetch::fetch_helpers::read_bytes_from_val(scope, pv);
            return Some(EncodedCanvas::Png(bytes));
        }
    }
    None
}

webidl_cb!(fn cb_canvas_to_data_url_raw(scope, global, args, mut rv) {
    let canvas = args.this();
    if let Some(ctx) = prop_obj(scope, canvas, "_ctx")
        && c2d_state(scope, global, ctx).is_some_and(|st| prop_bool(scope, st, "tainted")) {
            crate::webidl::core::convert::throw_dom_exception(
                scope,
                "Failed to execute 'toDataURL' on 'HTMLCanvasElement': Tainted canvases may not be exported.",
                "SecurityError",
            );
            return;
        }
    if let Some(enc) = encode_canvas_bytes(scope, global, canvas, args.get(0), args.get(1)) {
        let s = match enc {
            EncodedCanvas::Jpeg(b) => {
                format!(
                    "data:image/jpeg;base64,{}",
                    crate::webidl::fetch::fetch_helpers::encode_base64(&b)
                )
            }
            EncodedCanvas::Png(b) => {
                format!(
                    "data:image/png;base64,{}",
                    crate::webidl::fetch::fetch_helpers::encode_base64(&b)
                )
            }
        };
        rv.set(v8_str(scope, &s).into());
        return;
    }
    let fp_k = v8_str(scope, "canvasFingerprint");
    rv_opt(&mut rv, call_global(scope, global, "_fp", &[fp_k.into()]));
});

webidl_cb!(fn cb_canvas_to_blob_raw(scope, args) -> Option<()> {
    let canvas = args.this();
    let global = scope.get_current_context().global(scope);
    if let Some(ctx) = prop_obj(scope, canvas, "_ctx")
        && c2d_state(scope, global, ctx).is_some_and(|st| prop_bool(scope, st, "tainted")) {
            crate::webidl::core::convert::throw_dom_exception(
                scope,
                "Failed to execute 'toBlob' on 'HTMLCanvasElement': Tainted canvases may not be exported.",
                "SecurityError",
            );
            return None;
        }
    let cb = as_fn(args.get(0))?;
    let blob_ctor = prop_fn(scope, global, "Blob")?;
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    if let Some(enc) = encode_canvas_bytes(scope, global, canvas, args.get(1), args.get(2)) {
        let (bytes, mime) = match enc {
            EncodedCanvas::Jpeg(b) => (b, "image/jpeg"),
            EncodedCanvas::Png(b) => (b, "image/png"),
        };
        let u8a = crate::webidl::fetch::fetch_helpers::vec_to_u8_array(scope, &bytes);
        let bparts = v8::Array::new_with_elements(scope, &[u8a.into()]);
        let opts = v8::Object::new(scope);
        set_prop_str(scope, opts, "type", mime);
        if let Some(blob) = blob_ctor.new_instance(scope, &[bparts.into(), opts.into()]) {
            let _ = cb.call(scope, undef, &[blob.into()]);
        }
        return None;
    }
    let empty = v8_str(scope, "");
    let bparts = v8::Array::new_with_elements(scope, &[empty.into()]);
    if let Some(blob) = blob_ctor.new_instance(scope, &[bparts.into()]) {
        let _ = cb.call(scope, undef, &[blob.into()]);
    }
});

webidl_cb!(fn cb_flush_canvas_bitmaps(scope, global, _, mut rv) {
    let Some(ops) = get_ops_obj(scope, global) else {
        rv.set_int32(0);
        return;
    };
    if !get_prop(scope, ops, "op_canvas_store").is_some_and(|v| v.is_function()) {
        rv.set_int32(0);
        return;
    }
    let Some(doc) = prop_obj(scope, global, "document") else {
        rv.set_int32(0);
        return;
    };
    let sel = v8_str(scope, "canvas");
    let Some(els) = call_method(scope, doc, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        rv.set_int32(0);
        return;
    };
    let has_gpu_store =
        get_prop(scope, ops, "op_canvas_gpu_store").is_some_and(|v| v.is_function());
    let len = prop_u32(scope, els, "length").unwrap_or(0);
    let mut count = 0i32;
    for i in 0..len {
        let Some(el) = idx_obj(scope, els, i) else {
            continue;
        };
        let Some(nid) = crate::dom_wrapper::dom_node_nid_opt(scope, el) else {
            continue;
        };
        let mut c2d_dirty: Option<(u64, u64)> = None;
        let mut gpu_ready: Option<(i32, i32, u64)> = None;
        let fb = if let Some(ctx) = prop_obj(scope, el, "_ctx") {
            let c2d_id = c2d_id_of(scope, ctx).unwrap_or(0);
            c2d_state(scope, global, ctx).and_then(|st| {
                let (dirty_gen, flushed_gen) = with_c2d_native(c2d_id, |ns| (ns.dirty_gen, ns.flushed_gen))
                    .unwrap_or((1, 0));
                if flushed_gen > 0 && dirty_gen == flushed_gen {
                    return None;
                }
                if has_gpu_store
                    && let Some(gpu_info) = super::canvas2d_gpu::flush_gpu_canvas(scope, st)
                {
                    c2d_dirty = Some((c2d_id, dirty_gen));
                    gpu_ready = Some(gpu_info);
                    return None;
                }
                super::canvas2d_gpu::ensure_cpu_synced(scope, st);
                let w = prop_i32(scope, st, "w").unwrap_or(0);
                let h = prop_i32(scope, st, "h").unwrap_or(0);
                let ab = get_prop(scope, st, "ab")
                    .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
                c2d_dirty = Some((c2d_id, dirty_gen));
                Some((w, h, ab))
            })
        } else if let Some(gl_ctx) = prop_obj(scope, el, "_glCtx") {
            super::webgl_fb::webgl_framebuffer_bytes(scope, global, gl_ctx)
        } else {
            None
        };
        if let Some((w, h, gpu_id)) = gpu_ready {
            let wv = v8::Integer::new(scope, w);
            let hv = v8::Integer::new(scope, h);
            let gid = v8::Number::new(scope, gpu_id as f64);
            let (ok, changed) = {
                v8::tc_scope!(let tc, scope);
                match call_method(
                    tc,
                    ops,
                    "op_canvas_gpu_store",
                    &[nid, wv.into(), hv.into(), gid.into()],
                ) {
                    Some(v) if !tc.has_caught() => (true, v.boolean_value(tc)),
                    _ => {
                        if tc.has_caught() {
                            diting_runtime::tc_reset_safe!(tc);
                        }
                        (false, false)
                    }
                }
            };
            if ok {
                if let Some((cid, dirty_gen)) = c2d_dirty {
                    let _ = with_c2d_native_mut(cid, |ns| ns.flushed_gen = dirty_gen);
                }
                if changed {
                    count += 1;
                }
            }
            continue;
        }
        let Some((w, h, ab)) = fb else {
            continue;
        };
        let Some(px) = v8::Uint8Array::new(scope, ab, 0, ab.byte_length()) else {
            continue;
        };
        let wv = v8::Integer::new(scope, w);
        let hv = v8::Integer::new(scope, h);
        let (ok, changed) = {
            v8::tc_scope!(let tc, scope);
            match call_method(
                tc,
                ops,
                "op_canvas_store",
                &[nid, wv.into(), hv.into(), px.into()],
            ) {
                Some(v) if !tc.has_caught() => (true, v.boolean_value(tc)),
                _ => {
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                    }
                    (false, false)
                }
            }
        };
        if ok {
            if let Some((cid, dirty_gen)) = c2d_dirty {
                let _ = with_c2d_native_mut(cid, |ns| ns.flushed_gen = dirty_gen);
            }
            if changed {
                count += 1;
            }
        }
    }
    rv.set_int32(count);
});

webidl_cb!(fn cb_c2d_canvas_get(scope, global, args, mut rv) {
    let this = args.this();
    if super::canvas2d_raster::c2d_id_fast(this).is_none()
        && !crate::webidl::core::value_families::is_instance_of_global(
            scope,
            global,
            this.into(),
            "OffscreenCanvasRenderingContext2D",
        )
        && !crate::webidl::core::value_families::is_instance_of_global(
            scope,
            global,
            this.into(),
            "CanvasRenderingContext2D",
        )
    {
        let top_ok = crate::dom_wrapper::has_child_iframes(scope)
            && crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                .is_some_and(|tg| {
                    crate::webidl::core::value_families::is_instance_of_global(
                        scope,
                        tg,
                        this.into(),
                        "CanvasRenderingContext2D",
                    ) || crate::webidl::core::value_families::is_instance_of_global(
                        scope,
                        tg,
                        this.into(),
                        "OffscreenCanvasRenderingContext2D",
                    )
                });
        if !top_ok {
            crate::webidl::core::convert::illegal_invocation(scope);
            return;
        }
    }
    if let Some(ls) = lift_slot(scope, global, this)
        && let Some(c) = get_prop(scope, ls, "canvas") {
            rv.set(c);
            return;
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

    if let Some((ctor, p)) = build_iface(
        scope,
        global,
        "CanvasRenderingContext2D",
        1,
        cb_c2d_ctor,
        None,
    ) {
        install_c2d_draw_methods(scope, global, p, true);

        if let Some(f) = make_native_fn_fast(
            scope,
            cb_c2d_fill_text,
            &super::canvas2d_path_fast::FAST_C2D_FILL_TEXT_OVERLOADS.0,
            "fillText",
            3,
            None,
        ) {
            let k = v8_str(scope, "fillText");
            let _ = p.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
        for (name, len, cb) in [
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

        // `font` prototype accessor (`rw:ec`, backed by `NativeC2dState` + `PRIV_C2D_FONT`)
        let z = v8::Integer::new(scope, 0);
        let one = v8::Integer::new(scope, 1);
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_c2d_font_acc, "get font", 0, Some(z.into())),
            make_native_fn_fast(
                scope,
                cb_c2d_font_acc,
                super::canvas2d_fast_api::FAST_C2D_FONT_SET.as_slice(),
                "set font",
                1,
                Some(one.into()),
            ),
        ) {
            def_acc_on(scope, global, p, "font", gf, Some(sf));
        }

        seal_iface(scope, ctor, p);
    }

    for (priv_k, name, len, cb) in [
        (
            &b"diting#g:canvasGetContext"[..],
            "canvasGetContext",
            1,
            cb_canvas_get_context as RawCb,
        ),
        (
            &b"diting#g:canvasToDataURL"[..],
            "canvasToDataURL",
            2,
            cb_canvas_to_data_url_raw as RawCb,
        ),
        (
            &b"diting#g:canvasToBlob"[..],
            "canvasToBlob",
            3,
            cb_canvas_to_blob_raw as RawCb,
        ),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, None) {
            priv_set(scope, global, priv_k, f.into());
        }
    }

    if let Some(flush_fn) = make_native_fn(
        scope,
        cb_flush_canvas_bitmaps,
        "flush_canvas_bitmaps",
        0,
        None,
    ) {
        priv_set(
            scope,
            global,
            b"diting#g:flush_canvas_bitmaps",
            flush_fn.into(),
        );
    }
}
