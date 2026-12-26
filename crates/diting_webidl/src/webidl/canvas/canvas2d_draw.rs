//! Native `CanvasRenderingContext2D` drawing, CSS color parser,
//! 2D affine transforms, Path2D forwarding, scanline rasterizer, clip masks,
//! ImageData transfer, and `save`/`restore`.

use crate::webidl::core::v8_helpers::rv_opt;
use std::cell::Cell;
use v8::{Local, PropertyAttribute};

use super::canvas_api::PRIV_C2D_ATTR;
use super::canvas_font::PRIV_C2D_FONT;
use super::canvas2d_elem::parse_css_color;
use super::canvas2d_gpu::{
    ensure_cpu_synced, try_defer_path_op, try_gpu_clear_rect, try_gpu_fill_fast_path,
    try_gpu_fill_rect, try_gpu_stroke_rect,
};
use super::canvas2d_raster::{
    BlendStyle, MAX_C2D_BYTES, c2d_clear_rect_unclipped, c2d_draw_image_blit,
    c2d_fill_rect_unclipped, c2d_put_image_data, each_span, ensure_p2d, extract_subs, inv_pt,
    mark_c2d_dirty, mk_mat_arr, mul_mat, read_mat, stamp_seg, tp_pt, write_mat,
};
pub(crate) use super::canvas2d_raster::{c2d_state, init_c2d_state, js_round};
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::core::v8_util::{
    as_obj, priv_get, priv_get_obj, priv_set, prop_arr, prop_bool, prop_f64, prop_fn, prop_i32,
    prop_obj, prop_str_lossy, set_prop_bool, set_prop_f64, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::media::audio_nodes::def_acc_on;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_c2d_buf_get, cb_c2d_resize, cb_c2d_draw_op, cb_c2d_path_fwd,
);

const PRIV_IMG_RGBA_CACHE: &[u8] = b"diting#img_rgba_cache";

enum DrawImageSrc {
    BackingStore {
        store: v8::SharedRef<v8::BackingStore>,
        offset: usize,
        len: usize,
    },
    Owned(Vec<u8>),
}

fn view_to_draw_src(
    scope: &mut v8::PinScope<'_, '_>,
    view: Local<'_, v8::ArrayBufferView>,
    dst_ab: Local<'_, v8::ArrayBuffer>,
) -> Option<DrawImageSrc> {
    let offset = view.byte_offset();
    let len = view.byte_length();
    let ab = view.buffer(scope)?;
    let store = ab.get_backing_store();
    if offset.checked_add(len).is_none_or(|end| end > store.len()) {
        return None;
    }
    if ab.strict_equals(dst_ab.into()) {
        let copy: Vec<u8> = store[offset..offset + len].iter().map(Cell::get).collect();
        Some(DrawImageSrc::Owned(copy))
    } else {
        Some(DrawImageSrc::BackingStore { store, offset, len })
    }
}

fn decode_html_image_rgba(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    dst_ab: Local<'_, v8::ArrayBuffer>,
) -> Option<(i32, i32, DrawImageSrc)> {
    let img_st = priv_get(
        scope,
        img,
        crate::webidl::html::htmlelem_img_win::PRIV_IMG_STATE,
    )
    .and_then(as_obj);
    let is_img_tag = img_st.is_some()
        || prop_str_lossy(scope, img, "tagName").is_some_and(|t| t.eq_ignore_ascii_case("IMG"));
    if !is_img_tag {
        return None;
    }
    let cur_src = img_st
        .and_then(|st| get_prop(scope, st, "currentSrc"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            get_prop(scope, img, "src")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            crate::webidl::svg::svg_values::el_get_attr(scope, img, "src").filter(|s| !s.is_empty())
        })?;

    if let Some(cache) =
        priv_get(scope, img, PRIV_IMG_RGBA_CACHE).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        && cache
            .get_index(scope, 0)
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == cur_src)
    {
        let cw = cache
            .get_index(scope, 1)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let ch = cache
            .get_index(scope, 2)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if let Some(view) = cache
            .get_index(scope, 3)
            .filter(|v| v.is_uint8_array())
            .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
            && cw > 0
            && ch > 0
        {
            let expected = (cw as usize)
                .checked_mul(ch as usize)
                .and_then(|px| px.checked_mul(4))
                .unwrap_or(0);
            if view.byte_length() == expected
                && let Some(src) = view_to_draw_src(scope, view, dst_ab)
            {
                return Some((cw, ch, src));
            }
        }
    }

    let ops = crate::webidl::core::v8_util::ops_obj(scope, global)?;
    if !get_prop(scope, ops, "op_decode_image_rgba").is_some_and(|v| v.is_function()) {
        return None;
    }
    let (url_arg, b64_arg) = if cur_src.starts_with("blob:") {
        let blob_u8 = prop_obj(scope, global, "__blobObjs")
            .and_then(|bo| get_prop(scope, bo, &cur_src))
            .and_then(as_obj)
            .and_then(|b| get_prop(scope, b, "_bytes"))
            .and_then(|v| Local::<v8::Uint8Array>::try_from(v).ok())?;
        let mut raw = vec![0u8; blob_u8.byte_length()];
        blob_u8.copy_contents(&mut raw);
        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &raw);
        (String::new(), b64)
    } else {
        (cur_src.clone(), String::new())
    };
    let (w, h, rgba_v) = {
        v8::tc_scope!(let tc, scope);
        let uv = v8_str(tc, &url_arg);
        let bv = v8_str(tc, &b64_arg);
        let res =
            call_method(tc, ops, "op_decode_image_rgba", &[uv.into(), bv.into()]).and_then(as_obj);
        if tc.has_caught() {
            tc.reset();
            return None;
        }
        let obj = res?;
        let w = prop_i32(tc, obj, "width").unwrap_or(0);
        let h = prop_i32(tc, obj, "height").unwrap_or(0);
        let rv = get_prop(tc, obj, "rgba").filter(|v| v.is_uint8_array())?;
        (w, h, rv)
    };
    let expected = (w.max(0) as usize)
        .checked_mul(h.max(0) as usize)
        .and_then(|px| px.checked_mul(4))
        .unwrap_or(0);
    if w <= 0 || h <= 0 || expected == 0 {
        return None;
    }
    let view = Local::<v8::ArrayBufferView>::try_from(rgba_v).ok()?;
    if view.byte_length() != expected {
        return None;
    }
    let src = view_to_draw_src(scope, view, dst_ab)?;
    let cache = v8::Array::new(scope, 4);
    let sv = v8_str(scope, &cur_src);
    cache.set_index(scope, 0, sv.into());
    cache.set_index(scope, 1, v8::Integer::new(scope, w).into());
    cache.set_index(scope, 2, v8::Integer::new(scope, h).into());
    cache.set_index(scope, 3, rgba_v);
    priv_set(scope, img, PRIV_IMG_RGBA_CACHE, cache.into());
    Some((w, h, src))
}

webidl_cb!(fn cb_c2d_buf_get(scope, global, args, mut rv) {
    if let Some(st) = c2d_state(scope, global, args.this()) {
        ensure_cpu_synced(scope, st);
        rv_opt(&mut rv, get_prop(scope, st, "buf"));
    }
});

webidl_cb!(fn cb_c2d_resize(scope, global, args) {
    let w = args.get(0).int32_value(scope).unwrap_or(300);
    let h = args.get(1).int32_value(scope).unwrap_or(150);
    init_c2d_state(scope, global, args.this(), w, h, false);
});

webidl_cb!(fn cb_c2d_path_fwd(scope, args) -> Option<()> {
    let raw_op = args.data().int32_value(scope).unwrap_or(-1);
    let iface = if raw_op >= 0 && (raw_op & 32) != 0 {
        "OffscreenCanvasRenderingContext2D"
    } else {
        "CanvasRenderingContext2D"
    };
    let op = if raw_op >= 0 { raw_op & 31 } else { -1 };
    #[rustfmt::skip]
    const PATH_ARITY: [(&str, u8); 10] = [
        ("beginPath", 0), ("moveTo", 2), ("lineTo", 2), ("closePath", 0), ("bezierCurveTo", 6),
        ("quadraticCurveTo", 4), ("arc", 5), ("arcTo", 5), ("ellipse", 7), ("rect", 4),
    ];
    let &(mname, min_args) = PATH_ARITY.get(op as usize)?;
    if min_args > 0
        && !crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            args.length(),
            i32::from(min_args),
            iface,
            mname,
        )
    {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let st = c2d_state(scope, global, args.this())?;
    if try_defer_path_op(scope, global, st, op, &args) {
        return None;
    }
    if op == 0 {
        // beginPath()
        if let Some(ctor) = prop_fn(scope, global, "Path2D")
            && let Some(p) = ctor.new_instance(scope, &[]) {
                set_prop(scope, st, "p2d", p.into());
            }
        return None;
    }
    let p2d = ensure_p2d(scope, global, st)?;
    if let Some(f) = prop_fn(scope, p2d, mname) {
        let _ = crate::webidl::finalize::finalize_ladders::call_forwarded(scope, f, p2d.into(), &args);
    }
});

webidl_cb!(fn cb_c2d_draw_op(scope, args, mut rv) -> Option<()> {
    let raw_op = args.data().int32_value(scope).unwrap_or(-1);
    let iface = if raw_op >= 0 && (raw_op & 32) != 0 {
        "OffscreenCanvasRenderingContext2D"
    } else {
        "CanvasRenderingContext2D"
    };
    let op = if raw_op >= 0 { raw_op & 31 } else { -1 };
    #[rustfmt::skip]
    const DRAW_ARITY: [(&str, u8); 21] = [
        ("fillRect", 4), ("clearRect", 4), ("strokeRect", 4), ("getImageData", 4),
        ("putImageData", 3), ("createImageData", 1), ("drawImage", 3), ("translate", 2),
        ("scale", 2), ("rotate", 1), ("transform", 6), ("setTransform", 0),
        ("resetTransform", 0), ("getTransform", 0), ("fill", 0), ("stroke", 0), ("clip", 0),
        ("isPointInPath", 2), ("isPointInStroke", 2), ("save", 0), ("restore", 0),
    ];
    if let Some(&(mname, min_args)) = DRAW_ARITY.get(op as usize)
        && min_args > 0
            && !crate::webidl::finalize::finalize_ladders::check_min_args(
                scope,
                args.length(),
                i32::from(min_args),
                iface,
                mname,
            )
        {
            return None;
        }
    let global = scope.get_current_context().global(scope);
    let this = args.this();

    // createImageData(w, h) or createImageData(imagedata)
    if op == 5 {
        let (wf, hf) = if args.length() == 1 {
            let Some(im) = as_obj(args.get(0)) else {
                throw_type_error(
                    scope,
                    "Failed to execute 'createImageData' on 'CanvasRenderingContext2D': parameter 1 is not of type 'ImageData'.",
                );
                return None;
            };
            let (Some(iw), Some(ih)) =
                (prop_f64(scope, im, "width"), prop_f64(scope, im, "height"))
            else {
                return None;
            };
            (iw, ih)
        } else {
            let wf = args.get(0).number_value(scope)?;
            let hf = args.get(1).number_value(scope)?;
            (wf, hf)
        };
        if !wf.is_finite() || !hf.is_finite() {
            throw_dom_exception(
                scope,
                "Failed to execute 'createImageData' on 'CanvasRenderingContext2D': The source width or height is non-finite.",
                "NotSupportedError",
            );
            return None;
        }
        let w = wf.abs().trunc();
        let h = hf.abs().trunc();
        if w < 1.0 || h < 1.0 {
            throw_dom_exception(
                scope,
                "Failed to execute 'createImageData' on 'CanvasRenderingContext2D': The source width or height is zero.",
                "IndexSizeError",
            );
            return None;
        }
        let wu = w as usize;
        let hu = h as usize;
        let Some(blen) = wu
            .checked_mul(hu)
            .and_then(|n| n.checked_mul(4))
            .filter(|&n| n <= MAX_C2D_BYTES)
        else {
            throw_dom_exception(
                scope,
                "Failed to execute 'createImageData' on 'CanvasRenderingContext2D': Requested ImageData size exceeds maximum.",
                "IndexSizeError",
            );
            return None;
        };
        let wv = v8::Number::new(scope, wu as f64);
        let hv = v8::Number::new(scope, hu as f64);
        if let Some(id_ctor) = prop_fn(scope, global, "ImageData")
            && let Some(inst) = id_ctor.new_instance(scope, &[wv.into(), hv.into()]) {
                rv.set(inst.into());
                return None;
            }
        let ab = v8::ArrayBuffer::new(scope, blen);
        if let Some(data) = v8::Uint8ClampedArray::new(scope, ab, 0, blen) {
            let out = v8::Object::new(scope);
            set_prop(scope, out, "data", data.into());
            set_prop(scope, out, "width", wv.into());
            set_prop(scope, out, "height", hv.into());
            rv.set(out.into());
        }
        return None;
    }

    let st = c2d_state(scope, global, this)?;
    let w = prop_i32(scope, st, "w").unwrap_or(300);
    let h = prop_i32(scope, st, "h").unwrap_or(150);
    let m = read_mat(scope, st);

    match op {
        0 => {
            // fillRect(x, y, rw, rh)
            if args.length() < 4 {
                throw_type_error(
                    scope,
                    "Failed to execute 'fillRect' on 'CanvasRenderingContext2D': 4 arguments required.",
                );
                return None;
            }
            let (Some(x), Some(y), Some(rw), Some(rh)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
                args.get(3).number_value(scope),
            ) else {
                return None;
            };
            if ![x, y, rw, rh].iter().all(|v| v.is_finite()) {
                return None;
            }
            let fs = prop_str_lossy(scope, this, "fillStyle").unwrap_or_default();
            let rgba = parse_css_color(&fs);
            let ga = prop_f64(scope, this, "globalAlpha").unwrap_or(1.0);
            if rgba[3] == 0 || ga <= 0.0 {
                return None;
            }
            if try_gpu_fill_rect(scope, this, st, x, y, rw, rh, m, rgba, ga) {
                return None;
            }
            ensure_cpu_synced(scope, st);
            let ab = get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
            let clip_ab = get_prop(scope, st, "clip")
                .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                .and_then(|vw| vw.buffer(scope));
            let store = ab.get_backing_store();
            let cstore = clip_ab.as_ref().map(|c| c.get_backing_store());
            let mut touched = false;
            if m[1] == 0.0 && m[2] == 0.0 {
                let x0 = m[0] * x + m[4];
                let x1 = m[0] * (x + rw) + m[4];
                let y0 = m[3] * y + m[5];
                let y1 = m[3] * (y + rh) + m[5];
                let rx = js_round(x0.min(x1)) as i32;
                let ry = js_round(y0.min(y1)) as i32;
                let rwi = js_round((x1 - x0).abs()) as i32;
                let rhi = js_round((y1 - y0).abs()) as i32;
                let px0 = rx.max(0);
                let px1 = w.min(rx.saturating_add(rwi));
                let py0 = ry.max(0);
                let py1 = h.min(ry.saturating_add(rhi));
                if px0 < px1 && py0 < py1 {
                    if cstore.is_none() {
                        touched =
                            c2d_fill_rect_unclipped(&store, w, h, px0, py0, px1, py1, ga, rgba);
                    } else {
                        let cm = cstore.as_deref().map(|v| &**v);
                        let style = BlendStyle::new(rgba, ga);
                        for py in py0..py1 {
                            for px in px0..px1 {
                                style.set_pixel(&store, cm, w, h, px, py);
                            }
                        }
                        touched = true;
                    }
                }
            } else {
                let poly = vec![
                    tp_pt(m, x, y),
                    tp_pt(m, x + rw, y),
                    tp_pt(m, x + rw, y + rh),
                    tp_pt(m, x, y + rh),
                ];
                let style = BlendStyle::new(rgba, ga);
                if let Some(cm) = cstore.as_deref().map(|v| &**v) {
                    each_span(&[poly], false, w, h, |py, px0, px1| {
                        if px0 < px1 {
                            touched = true;
                            for px in px0..px1 {
                                style.set_pixel(&store, Some(cm), w, h, px, py);
                            }
                        }
                    });
                } else {
                    each_span(&[poly], false, w, h, |py, px0, px1| {
                        if style.fill_span_unclipped(&store, w, h, py, px0, px1) {
                            touched = true;
                        }
                    });
                }
            }
            if touched {
                mark_c2d_dirty(scope, st);
            }
        }
        1 => {
            // clearRect(x, y, rw, rh)
            if args.length() < 4 {
                throw_type_error(
                    scope,
                    "Failed to execute 'clearRect' on 'CanvasRenderingContext2D': 4 arguments required.",
                );
                return None;
            }
            let (Some(x), Some(y), Some(rw), Some(rh)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
                args.get(3).number_value(scope),
            ) else {
                return None;
            };
            if ![x, y, rw, rh].iter().all(|v| v.is_finite()) {
                return None;
            }
            if try_gpu_clear_rect(scope, st, x, y, rw, rh, m) {
                return None;
            }
            ensure_cpu_synced(scope, st);
            let ab = get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
            let clip_ab = get_prop(scope, st, "clip")
                .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                .and_then(|vw| vw.buffer(scope));
            let store = ab.get_backing_store();
            let cstore = clip_ab.as_ref().map(|c| c.get_backing_store());
            let mut touched = false;
            if m[1] == 0.0 && m[2] == 0.0 {
                let x0 = m[0] * x + m[4];
                let x1 = m[0] * (x + rw) + m[4];
                let y0 = m[3] * y + m[5];
                let y1 = m[3] * (y + rh) + m[5];
                let rx = js_round(x0.min(x1)) as i32;
                let ry = js_round(y0.min(y1)) as i32;
                let rwi = js_round((x1 - x0).abs()) as i32;
                let rhi = js_round((y1 - y0).abs()) as i32;
                let px0 = rx.max(0);
                let px1 = w.min(rx.saturating_add(rwi));
                let py0 = ry.max(0);
                let py1 = h.min(ry.saturating_add(rhi));
                if px0 < px1 && py0 < py1 {
                    if cstore.is_none() {
                        touched = c2d_clear_rect_unclipped(&store, w, h, px0, py0, px1, py1);
                    } else {
                        let cm = cstore.as_deref().map(|v| &**v);
                        for py in py0..py1 {
                            for px in px0..px1 {
                                let pix = (py as usize) * (w as usize) + (px as usize);
                                if let Some(cm) = cm
                                    && (pix >= cm.len() || cm[pix].get() == 0)
                                {
                                    continue;
                                }
                                let idx = pix * 4;
                                if idx + 3 < store.len() {
                                    store[idx].set(0);
                                    store[idx + 1].set(0);
                                    store[idx + 2].set(0);
                                    store[idx + 3].set(0);
                                    touched = true;
                                }
                            }
                        }
                    }
                }
            } else {
                let poly = vec![
                    tp_pt(m, x, y),
                    tp_pt(m, x + rw, y),
                    tp_pt(m, x + rw, y + rh),
                    tp_pt(m, x, y + rh),
                ];
                if let Some(cm) = cstore.as_deref().map(|v| &**v) {
                    each_span(&[poly], false, w, h, |py, px0, px1| {
                        for px in px0..px1 {
                            let pix = (py as usize) * (w as usize) + (px as usize);
                            if pix >= cm.len() || cm[pix].get() == 0 {
                                continue;
                            }
                            let idx = pix * 4;
                            if idx + 3 < store.len() {
                                store[idx].set(0);
                                store[idx + 1].set(0);
                                store[idx + 2].set(0);
                                store[idx + 3].set(0);
                                touched = true;
                            }
                        }
                    });
                } else {
                    each_span(&[poly], false, w, h, |py, px0, px1| {
                        if c2d_clear_rect_unclipped(&store, w, h, px0, py, px1, py + 1) {
                            touched = true;
                        }
                    });
                }
            }
            if touched {
                mark_c2d_dirty(scope, st);
            }
        }
        2 => {
            // strokeRect(x, y, rw, rh)
            if args.length() < 4 {
                throw_type_error(
                    scope,
                    "Failed to execute 'strokeRect' on 'CanvasRenderingContext2D': 4 arguments required.",
                );
                return None;
            }
            let (Some(x), Some(y), Some(rw), Some(rh)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
                args.get(3).number_value(scope),
            ) else {
                return None;
            };
            if ![x, y, rw, rh].iter().all(|v| v.is_finite()) {
                return None;
            }
            let ss = prop_str_lossy(scope, this, "strokeStyle").unwrap_or_default();
            let rgba = parse_css_color(&ss);
            let lw = prop_f64(scope, this, "lineWidth").unwrap_or(1.0);
            let ga = prop_f64(scope, this, "globalAlpha").unwrap_or(1.0);
            let style = BlendStyle::new(rgba, ga);
            if style.is_transparent() {
                return None;
            }
            if try_gpu_stroke_rect(scope, this, st, x, y, rw, rh, lw, m, rgba, ga) {
                return None;
            }
            ensure_cpu_synced(scope, st);
            let rad = (js_round(lw.max(1.0) / 2.0) as i32).max(1);
            let ab = get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
            let clip_ab = get_prop(scope, st, "clip")
                .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                .and_then(|vw| vw.buffer(scope));
            let store = ab.get_backing_store();
            let cstore = clip_ab.as_ref().map(|c| c.get_backing_store());
            let cm = cstore.as_deref().map(|v| &**v);
            let pts = [
                tp_pt(m, x, y),
                tp_pt(m, x + rw, y),
                tp_pt(m, x + rw, y + rh),
                tp_pt(m, x, y + rh),
            ];
            for i in 0..4 {
                stamp_seg(&store, cm, w, h, pts[i], pts[(i + 1) % 4], rad, &style);
            }
            mark_c2d_dirty(scope, st);
        }
        3 => {
            // getImageData(x, y, rw, rh)
            if prop_bool(scope, st, "tainted") {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'getImageData' on 'CanvasRenderingContext2D': The canvas has been tainted by cross-origin data.",
                    "SecurityError",
                );
                return None;
            }
            let (Some(xf), Some(yf), Some(wf), Some(hf)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
                args.get(3).number_value(scope),
            ) else {
                return None;
            };
            if ![xf, yf, wf, hf].iter().all(|v| v.is_finite()) {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'getImageData' on 'CanvasRenderingContext2D': The source rectangle contains non-finite values.",
                    "NotSupportedError",
                );
                return None;
            }
            let sw_i = wf.trunc();
            let sh_i = hf.trunc();
            if sw_i == 0.0 || sh_i == 0.0 {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'getImageData' on 'CanvasRenderingContext2D': The source width or height is zero.",
                    "IndexSizeError",
                );
                return None;
            }
            let x = js_round(if sw_i < 0.0 { xf + sw_i } else { xf }) as i64;
            let y = js_round(if sh_i < 0.0 { yf + sh_i } else { yf }) as i64;
            let rw = sw_i.abs() as usize;
            let rh = sh_i.abs() as usize;
            let Some(dst_len) = rw
                .checked_mul(rh)
                .and_then(|n| n.checked_mul(4))
                .filter(|&n| n <= MAX_C2D_BYTES)
            else {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'getImageData' on 'CanvasRenderingContext2D': Requested ImageData size exceeds maximum.",
                    "IndexSizeError",
                );
                return None;
            };
            ensure_cpu_synced(scope, st);
            let src_ab = get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
            let dst_ab = v8::ArrayBuffer::new(scope, dst_len);
            {
                let src = src_ab.get_backing_store();
                let dst = dst_ab.get_backing_store();
                let py_lo = y.saturating_neg().clamp(0, rh as i64) as usize;
                let py_hi = (h as i64).saturating_sub(y).clamp(0, rh as i64) as usize;
                let px_lo = x.saturating_neg().clamp(0, rw as i64) as usize;
                let px_hi = (w as i64).saturating_sub(x).clamp(0, rw as i64) as usize;
                for py in py_lo..py_hi {
                    for px in px_lo..px_hi {
                        let sx = x.saturating_add(px as i64) as usize;
                        let sy = y.saturating_add(py as i64) as usize;
                        let si = (sy * (w as usize) + sx) * 4;
                        let di = (py * rw + px) * 4;
                        if si + 3 < src.len() && di + 3 < dst.len() {
                            dst[di].set(src[si].get());
                            dst[di + 1].set(src[si + 1].get());
                            dst[di + 2].set(src[si + 2].get());
                            dst[di + 3].set(src[si + 3].get());
                        }
                    }
                }
            }
            if let Some(data) = v8::Uint8ClampedArray::new(scope, dst_ab, 0, dst_len) {
                let wv = v8::Number::new(scope, rw as f64);
                let hv = v8::Number::new(scope, rh as f64);
                let global = scope.get_current_context().global(scope);
                if let Some(id_ctor) = prop_fn(scope, global, "ImageData")
                    && let Some(inst) =
                        id_ctor.new_instance(scope, &[data.into(), wv.into(), hv.into()])
                    {
                        rv.set(inst.into());
                        return None;
                    }
                let out = v8::Object::new(scope);
                set_prop(scope, out, "data", data.into());
                set_prop(scope, out, "width", wv.into());
                set_prop(scope, out, "height", hv.into());
                rv.set(out.into());
            }
        }
        4 => {
            // putImageData(imageData, dx, dy)
            let im = as_obj(args.get(0))?;
            let (Some(dxf), Some(dyf)) = (
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
            ) else {
                return None;
            };
            let dx = js_round(dxf) as i64;
            let dy = js_round(dyf) as i64;
            let iw = prop_i32(scope, im, "width").unwrap_or(0);
            let ih = prop_i32(scope, im, "height").unwrap_or(0);
            let d_val = get_prop(scope, im, "data")?;
            ensure_cpu_synced(scope, st);
            let dst_ab = get_prop(scope, st, "ab")
                .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
            let mut src = if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(d_val)
                && let Some(s) = view_to_draw_src(scope, view, dst_ab)
            {
                s
            } else {
                DrawImageSrc::Owned(
                    crate::webidl::fetch::fetch_helpers::read_bytes_from_val(scope, d_val),
                )
            };
            let dst = dst_ab.get_backing_store();
            let src_cells: &[Cell<u8>] = match &mut src {
                DrawImageSrc::BackingStore { store, offset, len } => {
                    &store[*offset..*offset + *len]
                }
                DrawImageSrc::Owned(v) => Cell::from_mut(v.as_mut_slice()).as_slice_of_cells(),
            };
            if c2d_put_image_data(&dst, w, h, src_cells, iw, ih, dx, dy) {
                mark_c2d_dirty(scope, st);
            }
        }
        6 => {
            // drawImage(img, sx, sy, sw, sh, dx, dy, dw, dh)
            let img = as_obj(args.get(0))?;
            let src_img_tainted = crate::webidl::core::v8_util::priv_get(
                scope,
                img,
                crate::webidl::html::htmlelem_img_win::PRIV_IMG_STATE,
            )
            .and_then(as_obj)
            .is_some_and(|ist| prop_bool(scope, ist, "tainted"));
            let src_canvas_tainted = prop_obj(scope, img, "_ctx")
                .and_then(|ctx| c2d_state(scope, global, ctx))
                .is_some_and(|sst| prop_bool(scope, sst, "tainted"));
            let src_ib_tainted = prop_bool(scope, img, "_tainted");
            if src_img_tainted || src_canvas_tainted || src_ib_tainted {
                set_prop_bool(scope, st, "tainted", true);
            }
            ensure_cpu_synced(scope, st);
            let dst_ab = get_prop(scope, st, "ab")
                .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
            let ib_rgba_opt = crate::webidl::core::v8_util::priv_get(scope, img, b"diting#ib_rgba")
                .filter(|v| v.is_uint8_array());
            let (src_w, src_h, mut src_pixels): (i32, i32, DrawImageSrc) =
                if let Some(rgba_v) = ib_rgba_opt {
                    let sw = prop_i32(scope, img, "width").unwrap_or(0);
                    let sh = prop_i32(scope, img, "height").unwrap_or(0);
                    let view = Local::<v8::ArrayBufferView>::try_from(rgba_v).ok()?;
                    let src = view_to_draw_src(scope, view, dst_ab)?;
                    (sw, sh, src)
                } else if let Some(src_ctx) = prop_obj(scope, img, "_ctx") {
                    let src_st = c2d_state(scope, global, src_ctx)?;
                    ensure_cpu_synced(scope, src_st);
                    let sw = prop_i32(scope, src_st, "w").unwrap_or(0);
                    let sh = prop_i32(scope, src_st, "h").unwrap_or(0);
                    let src_ab = get_prop(scope, src_st, "ab")
                        .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
                    let store = src_ab.get_backing_store();
                    let src = if src_ab.strict_equals(dst_ab.into()) {
                        DrawImageSrc::Owned(store.iter().map(Cell::get).collect())
                    } else {
                        let len = store.len();
                        DrawImageSrc::BackingStore {
                            store,
                            offset: 0,
                            len,
                        }
                    };
                    (sw, sh, src)
                } else if let Some(gl_ctx) = prop_obj(scope, img, "_glCtx") {
                    let (sw, sh, src_ab) =
                        super::webgl_fb::webgl_framebuffer_bytes(scope, global, gl_ctx)?;
                    let store = src_ab.get_backing_store();
                    let src = if src_ab.strict_equals(dst_ab.into()) {
                        DrawImageSrc::Owned(store.iter().map(Cell::get).collect())
                    } else {
                        let len = store.len();
                        DrawImageSrc::BackingStore {
                            store,
                            offset: 0,
                            len,
                        }
                    };
                    (sw, sh, src)
                } else {
                    decode_html_image_rgba(scope, global, img, dst_ab)?
                };
            let (sx, sy, sw, sh, dx, dy, dw, dh) = if args.length() < 9 {
                let dx = args.get(1).number_value(scope)?;
                let dy = args.get(2).number_value(scope)?;
                let dw = if args.get(3).is_null_or_undefined() {
                    src_w as f64
                } else {
                    args.get(3).number_value(scope).unwrap_or(0.0)
                };
                let dh = if args.get(4).is_null_or_undefined() {
                    src_h as f64
                } else {
                    args.get(4).number_value(scope).unwrap_or(0.0)
                };
                (0.0, 0.0, src_w as f64, src_h as f64, dx, dy, dw, dh)
            } else {
                let (Some(sx), Some(sy), Some(sw), Some(sh), Some(dx), Some(dy)) = (
                    args.get(1).number_value(scope),
                    args.get(2).number_value(scope),
                    args.get(3).number_value(scope),
                    args.get(4).number_value(scope),
                    args.get(5).number_value(scope),
                    args.get(6).number_value(scope),
                ) else {
                    return None;
                };
                let dw = if args.get(7).is_null_or_undefined() {
                    sw
                } else {
                    args.get(7).number_value(scope).unwrap_or(0.0)
                };
                let dh = if args.get(8).is_null_or_undefined() {
                    sh
                } else {
                    args.get(8).number_value(scope).unwrap_or(0.0)
                };
                (sx, sy, sw, sh, dx, dy, dw, dh)
            };
            if m[1] != 0.0 || m[2] != 0.0 {
                return None;
            }
            let cap_dx = m[0] * dx + m[4];
            let cap_dy = m[3] * dy + m[5];
            let cap_dw = (m[0] * dw).abs();
            let cap_dh = (m[3] * dh).abs();
            let ga = prop_f64(scope, this, "globalAlpha").unwrap_or(1.0);
            let clip_ab = get_prop(scope, st, "clip")
                .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                .and_then(|vw| vw.buffer(scope));
            let dst = dst_ab.get_backing_store();
            let cstore = clip_ab.as_ref().map(|c| c.get_backing_store());
            let src_cells: &[Cell<u8>] = match &mut src_pixels {
                DrawImageSrc::BackingStore { store, offset, len } => {
                    &store[*offset..*offset + *len]
                }
                DrawImageSrc::Owned(v) => Cell::from_mut(v.as_mut_slice()).as_slice_of_cells(),
            };
            if c2d_draw_image_blit(
                &dst,
                cstore.as_deref().map(|v| &**v),
                w,
                h,
                src_cells,
                src_w,
                src_h,
                sx,
                sy,
                sw,
                sh,
                cap_dx,
                cap_dy,
                cap_dw,
                cap_dh,
                ga,
            ) {
                mark_c2d_dirty(scope, st);
            }
        }
        7 => {
            // translate(x, y)
            if args.length() < 2 {
                throw_type_error(
                    scope,
                    "Failed to execute 'translate' on 'CanvasRenderingContext2D': 2 arguments required.",
                );
                return None;
            }
            let (Some(x), Some(y)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
            ) else {
                return None;
            };
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            write_mat(scope, st, mul_mat(m, [1.0, 0.0, 0.0, 1.0, x, y]));
        }
        8 => {
            // scale(x, y)
            if args.length() < 2 {
                throw_type_error(
                    scope,
                    "Failed to execute 'scale' on 'CanvasRenderingContext2D': 2 arguments required.",
                );
                return None;
            }
            let (Some(x), Some(y)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
            ) else {
                return None;
            };
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            write_mat(scope, st, mul_mat(m, [x, 0.0, 0.0, y, 0.0, 0.0]));
        }
        9 => {
            // rotate(a)
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'rotate' on 'CanvasRenderingContext2D': 1 argument required.",
                );
                return None;
            }
            let a = args.get(0).number_value(scope)?;
            if !a.is_finite() {
                return None;
            }
            let (s, c) = a.sin_cos();
            write_mat(scope, st, mul_mat(m, [c, s, -s, c, 0.0, 0.0]));
        }
        10 => {
            // transform(a, b, c, d, e, f)
            if args.length() < 6 {
                throw_type_error(
                    scope,
                    "Failed to execute 'transform' on 'CanvasRenderingContext2D': 6 arguments required.",
                );
                return None;
            }
            let mut o = [0.0; 6];
            for (i, slot) in o.iter_mut().enumerate() {
                let n = (args.get(i as i32).number_value(scope))?;
                *slot = n;
            }
            if !o.iter().all(|v| v.is_finite()) {
                return None;
            }
            write_mat(scope, st, mul_mat(m, o));
        }
        11 => {
            // setTransform(a, b, c, d, e, f) or setTransform(matrixInit?)
            if args.length() >= 6 {
                let mut o = [0.0; 6];
                for (i, slot) in o.iter_mut().enumerate() {
                    let n = (args.get(i as i32).number_value(scope))?;
                    *slot = n;
                }
                if !o.iter().all(|v| v.is_finite()) {
                    return None;
                }
                write_mat(scope, st, o);
            } else if args.length() == 0 || (args.length() == 1 && args.get(0).is_undefined()) {
                write_mat(scope, st, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
            } else if args.length() == 1 {
                let Some(mo) = as_obj(args.get(0)) else {
                    throw_type_error(
                        scope,
                        "Failed to execute 'setTransform' on 'CanvasRenderingContext2D': parameter 1 ('transform') is not an object.",
                    );
                    return None;
                };
                let mut o = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                for (idx, (k1, k2, def)) in [
                    ("a", "m11", 1.0),
                    ("b", "m12", 0.0),
                    ("c", "m21", 0.0),
                    ("d", "m22", 1.0),
                    ("e", "m41", 0.0),
                    ("f", "m42", 0.0),
                ]
                .into_iter()
                .enumerate()
                {
                    let v1 = get_prop(scope, mo, k1).filter(|v| !v.is_undefined());
                    let v2 = get_prop(scope, mo, k2).filter(|v| !v.is_undefined());
                    let chosen = v1.or(v2);
                    o[idx] = match chosen {
                        Some(v) => {

                            v.number_value(scope)?
                        }
                        None => def,
                    };
                }
                if !o.iter().all(|v| v.is_finite()) {
                    return None;
                }
                write_mat(scope, st, o);
            } else {
                throw_type_error(
                    scope,
                    "Failed to execute 'setTransform' on 'CanvasRenderingContext2D': Valid arities are: [0], [1], [6].",
                );
            }
        }
        12 => {
            // resetTransform()
            write_mat(scope, st, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        }
        13 => {
            // getTransform()
            let out = v8::Object::new(scope);
            for (k, v) in [
                ("a", m[0]),
                ("b", m[1]),
                ("c", m[2]),
                ("d", m[3]),
                ("e", m[4]),
                ("f", m[5]),
            ] {
                set_prop_f64(scope, out, k, v);
            }
            rv.set(out.into());
        }
        14 => {
            // fill(path?, rule?)
            let a0 = args.get(0);
            let (path_opt, rule_val) = if a0.is_string() {
                (None, a0)
            } else {
                let po = as_obj(a0).filter(|o| get_prop(scope, *o, "_subs").is_some());
                (po, args.get(1))
            };
            let evenodd = rule_val.is_string() && rule_val.to_rust_string_lossy(scope) == "evenodd";
            let fs = prop_str_lossy(scope, this, "fillStyle").unwrap_or_default();
            let rgba = parse_css_color(&fs);
            let ga = prop_f64(scope, this, "globalAlpha").unwrap_or(1.0);
            let style = BlendStyle::new(rgba, ga);
            if style.is_transparent() {
                return None;
            }
            if path_opt.is_none() && try_gpu_fill_fast_path(scope, this, st, m, rgba, ga) {
                return None;
            }
            let owner = path_opt.or_else(|| ensure_p2d(scope, global, st))?;
            ensure_cpu_synced(scope, st);
            let subs = extract_subs(scope, owner);
            let polys: Vec<Vec<[f64; 2]>> = subs
                .into_iter()
                .filter(|s| s.pts.len() >= 2)
                .map(|s| s.pts.into_iter().map(|p| tp_pt(m, p[0], p[1])).collect())
                .collect();
            let ab = get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
            let clip_ab = get_prop(scope, st, "clip")
                .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                .and_then(|vw| vw.buffer(scope));
            let store = ab.get_backing_store();
            let cstore = clip_ab.as_ref().map(|c| c.get_backing_store());
            let mut touched = false;
            if let Some(cm) = cstore.as_deref().map(|v| &**v) {
                each_span(&polys, evenodd, w, h, |py, px0, px1| {
                    if px0 < px1 {
                        touched = true;
                        for px in px0..px1 {
                            style.set_pixel(&store, Some(cm), w, h, px, py);
                        }
                    }
                });
            } else {
                each_span(&polys, evenodd, w, h, |py, px0, px1| {
                    if style.fill_span_unclipped(&store, w, h, py, px0, px1) {
                        touched = true;
                    }
                });
            }
            if touched {
                mark_c2d_dirty(scope, st);
            }
        }
        15 => {
            // stroke(path?)
            let path_opt = as_obj(args.get(0)).filter(|o| get_prop(scope, *o, "_subs").is_some());
            let owner = path_opt.or_else(|| ensure_p2d(scope, global, st))?;
            let ss = prop_str_lossy(scope, this, "strokeStyle").unwrap_or_default();
            let rgba = parse_css_color(&ss);
            let ga = prop_f64(scope, this, "globalAlpha").unwrap_or(1.0);
            let style = BlendStyle::new(rgba, ga);
            if style.is_transparent() {
                return None;
            }
            let subs = extract_subs(scope, owner);
            let lw = prop_f64(scope, this, "lineWidth").unwrap_or(1.0);
            let rad = (js_round(lw.max(1.0) / 2.0) as i32).max(1);
            ensure_cpu_synced(scope, st);
            let ab = get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
            let clip_ab = get_prop(scope, st, "clip")
                .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                .and_then(|vw| vw.buffer(scope));
            let store = ab.get_backing_store();
            let cstore = clip_ab.as_ref().map(|c| c.get_backing_store());
            let cm = cstore.as_deref().map(|v| &**v);
            let mut touched = false;
            for s in subs {
                if s.pts.len() < 2 {
                    continue;
                }
                touched = true;
                let tpts: Vec<[f64; 2]> = s.pts.iter().map(|p| tp_pt(m, p[0], p[1])).collect();
                for i in 0..tpts.len() - 1 {
                    stamp_seg(&store, cm, w, h, tpts[i], tpts[i + 1], rad, &style);
                }
                if s.closed {
                    stamp_seg(&store, cm, w, h, *tpts.last().unwrap(), tpts[0], rad, &style);
                }
            }
            if touched {
                mark_c2d_dirty(scope, st);
            }
        }
        16 => {
            // clip(path?, rule?)
            let a0 = args.get(0);
            let (path_opt, rule_val) = if a0.is_string() {
                (None, a0)
            } else {
                let po = as_obj(a0).filter(|o| get_prop(scope, *o, "_subs").is_some());
                (po, args.get(1))
            };
            let evenodd = rule_val.is_string() && rule_val.to_rust_string_lossy(scope) == "evenodd";
            let owner = path_opt.or_else(|| ensure_p2d(scope, global, st))?;
            let subs = extract_subs(scope, owner);
            let polys: Vec<Vec<[f64; 2]>> = subs
                .into_iter()
                .filter(|s| s.pts.len() >= 2)
                .map(|s| s.pts.into_iter().map(|p| tp_pt(m, p[0], p[1])).collect())
                .collect();
            let mask_len = (w as usize).saturating_mul(h as usize);
            let nm_ab = v8::ArrayBuffer::new(scope, mask_len);
            {
                let nm = nm_ab.get_backing_store();
                each_span(&polys, evenodd, w, h, |py, px0, px1| {
                    let row = (py as usize) * (w as usize);
                    for px in px0..px1 {
                        let idx = row + (px as usize);
                        if idx < nm.len() {
                            nm[idx].set(1);
                        }
                    }
                });
                if let Some(cur_ab) = get_prop(scope, st, "clip")
                    .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                    .and_then(|vw| vw.buffer(scope))
                {
                    let cur = cur_ab.get_backing_store();
                    for i in 0..nm.len().min(cur.len()) {
                        nm[i].set(cur[i].get() & nm[i].get());
                    }
                }
            }
            if let Some(u8a) = v8::Uint8Array::new(scope, nm_ab, 0, mask_len) {
                set_prop(scope, st, "clip", u8a.into());
            }
        }
        17 => {
            // isPointInPath(a, b, c)
            let a0 = args.get(0);
            let path_opt = as_obj(a0).filter(|o| get_prop(scope, *o, "_subs").is_some());
            let (xv, yv, rule_v) = if path_opt.is_some() {
                (
                    args.get(1),
                    args.get(2),
                    if args.length() > 3 {
                        args.get(3)
                    } else {
                        v8::undefined(scope).into()
                    },
                )
            } else {
                (args.get(0), args.get(1), args.get(2))
            };
            let (Some(x), Some(y)) = (xv.number_value(scope), yv.number_value(scope)) else {
                rv.set_bool(false);
                return None;
            };
            let [ux, uy] = inv_pt(m, x, y);
            let Some(owner) = path_opt.or_else(|| ensure_p2d(scope, global, st)) else {
                rv.set_bool(false);
                return None;
            };
            let subs = extract_subs(scope, owner);
            let evenodd = rule_v.is_string() && rule_v.to_rust_string_lossy(scope) == "evenodd";
            let mut wind = 0i32;
            for s in subs {
                if s.pts.len() < 2 {
                    continue;
                }
                let mut j = s.pts.len() - 1;
                for i in 0..s.pts.len() {
                    let yi = s.pts[i][1];
                    let yj = s.pts[j][1];
                    if (yi > uy) != (yj > uy) {
                        let xint =
                            s.pts[j][0] + (uy - yj) * (s.pts[i][0] - s.pts[j][0]) / (yi - yj);
                        if ux < xint {
                            wind += if evenodd || yi > yj { 1 } else { -1 };
                        }
                    }
                    j = i;
                }
            }
            let hit = if evenodd { wind % 2 != 0 } else { wind != 0 };
            rv.set_bool(hit);
        }
        18 => {
            // isPointInStroke(a, b, c?)
            let a0 = args.get(0);
            let path_opt = as_obj(a0).filter(|o| get_prop(scope, *o, "_subs").is_some());
            let (xv, yv) = if path_opt.is_some() {
                (args.get(1), args.get(2))
            } else {
                (args.get(0), args.get(1))
            };
            if yv.is_undefined() {
                rv.set_bool(false);
                return None;
            }
            let (Some(x), Some(y)) = (xv.number_value(scope), yv.number_value(scope)) else {
                rv.set_bool(false);
                return None;
            };
            let [ux, uy] = inv_pt(m, x, y);
            let Some(owner) = path_opt.or_else(|| ensure_p2d(scope, global, st)) else {
                rv.set_bool(false);
                return None;
            };
            let subs = extract_subs(scope, owner);
            let lw = prop_f64(scope, this, "lineWidth").unwrap_or(1.0);
            let tol = (lw / 2.0).max(0.5);
            let mut hit = false;
            'outer: for s in subs {
                if s.pts.len() < 2 {
                    continue;
                }
                let n = if s.closed {
                    s.pts.len()
                } else {
                    s.pts.len() - 1
                };
                for i in 0..n {
                    let p1 = s.pts[i];
                    let p2 = s.pts[(i + 1) % s.pts.len()];
                    let dx = p2[0] - p1[0];
                    let dy = p2[1] - p1[1];
                    let len2 = dx * dx + dy * dy;
                    let t = if len2 != 0.0 {
                        (((ux - p1[0]) * dx + (uy - p1[1]) * dy) / len2).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let px = p1[0] + dx * t;
                    let py = p1[1] + dy * t;
                    if (ux - px).hypot(uy - py) <= tol {
                        hit = true;
                        break 'outer;
                    }
                }
            }
            rv.set_bool(hit);
        }
        19 => {
            // save()
            let stack = prop_arr(scope, st, "stack")?;
            let snap = v8::Object::new(scope);
            for prop in [
                "fillStyle",
                "strokeStyle",
                "globalAlpha",
                "globalCompositeOperation",
                "font",
                "lineWidth",
                "textAlign",
                "textBaseline",
            ] {
                if let Some(v) = get_prop(scope, this, prop) {
                    set_prop(scope, snap, prop, v);
                }
            }
            let fs = priv_get(scope, this, PRIV_C2D_FONT)
                .unwrap_or_else(|| v8::null(scope).into());
            set_prop(scope, snap, "_fontSlot", fs);
            if let Some(attr_st) = priv_get_obj(scope, this, PRIV_C2D_ATTR) {
                let cloned_attrs = v8::Object::new(scope);
                for &attr in super::canvas_api::STATE_ATTRS {
                    if let Some(v) = get_prop(scope, attr_st, attr) {
                        set_prop(scope, cloned_attrs, attr, v);
                    }
                }
                if let Some(ld) = prop_arr(scope, attr_st, "lineDash") {
                    let n = ld.length().min(16_384);
                    let copy_ld = v8::Array::new(scope, n as i32);
                    for i in 0..n {
                        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                            break;
                        }
                        if let Some(item) = ld.get_index(scope, i) {
                            copy_ld.set_index(scope, i, item);
                        }
                    }
                    set_prop(scope, cloned_attrs, "lineDash", copy_ld.into());
                }
                set_prop(scope, snap, "_attrs", cloned_attrs.into());
            } else {
                let null_v: Local<v8::Value> = v8::null(scope).into();
                set_prop(scope, snap, "_attrs", null_v);
            }
            let ma = mk_mat_arr(scope, m);
            set_prop(scope, snap, "_m", ma.into());
            let clip_v = get_prop(scope, st, "clip").unwrap_or_else(|| v8::null(scope).into());
            set_prop(scope, snap, "_clip", clip_v);
            let l = stack.length();
            stack.set_index(scope, l, snap.into());
        }
        20 => {
            // restore()
            let stack = prop_arr(scope, st, "stack")?;
            let snap = call_method(scope, stack.into(), "pop", &[]).and_then(as_obj)?;
            for prop in [
                "fillStyle",
                "strokeStyle",
                "globalAlpha",
                "globalCompositeOperation",
                "font",
                "lineWidth",
                "textAlign",
                "textBaseline",
            ] {
                if let Some(v) = get_prop(scope, snap, prop) {
                    set_prop(scope, this, prop, v);
                }
            }
            if let Some(fs) = get_prop(scope, snap, "_fontSlot") {
                if fs.is_null_or_undefined() {
                    let undef = v8::undefined(scope);
                    priv_set(scope, this, PRIV_C2D_FONT, undef.into());
                } else {
                    priv_set(scope, this, PRIV_C2D_FONT, fs);
                }
            }
            if let Some(saved_attrs) = get_prop(scope, snap, "_attrs") {
                if saved_attrs.is_null_or_undefined() {
                    if let Some(cur_st) = priv_get_obj(scope, this, PRIV_C2D_ATTR) {
                        super::canvas_api::fill_state_defaults(scope, cur_st);
                    }
                } else if let Some(saved_obj) = as_obj(saved_attrs) {
                    let restored = v8::Object::new(scope);
                    for &attr in super::canvas_api::STATE_ATTRS {
                        if let Some(v) = get_prop(scope, saved_obj, attr) {
                            set_prop(scope, restored, attr, v);
                        }
                    }
                    if let Some(ld) = prop_arr(scope, saved_obj, "lineDash") {
                        let n = ld.length().min(16_384);
                        let copy_ld = v8::Array::new(scope, n as i32);
                        for i in 0..n {
                            if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                                break;
                            }
                            if let Some(item) = ld.get_index(scope, i) {
                                copy_ld.set_index(scope, i, item);
                            }
                        }
                        set_prop(scope, restored, "lineDash", copy_ld.into());
                    }
                    priv_set(scope, this, PRIV_C2D_ATTR, restored.into());
                }
            }
            if let Some(ma) = get_prop(scope, snap, "_m") {
                set_prop(scope, st, "m", ma);
            }
            if let Some(cv) = get_prop(scope, snap, "_clip") {
                set_prop(scope, st, "clip", cv);
            }
        }
        _ => {}
    }
});

pub(crate) fn install_c2d_draw_methods(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    p: Local<'_, v8::Object>,
    include_internal: bool,
) {
    // Hidden `_buf` prototype getter and `_resize` prototype method (hidden by `hide_underscore`)
    if include_internal {
        if let Some(gf) = make_native_fn(scope, cb_c2d_buf_get, "get _buf", 0, None) {
            def_acc_on(scope, global, p, "_buf", gf, None);
            if let Some(oc) = prop_obj(scope, global, "Object") {
                let desc = v8::Object::new(scope);
                let f = v8::Boolean::new(scope, false);
                let t = v8::Boolean::new(scope, true);
                set_prop(scope, desc, "get", gf.into());
                set_prop(scope, desc, "enumerable", f.into());
                set_prop(scope, desc, "configurable", t.into());
                let bk = v8_str(scope, "_buf");
                let _ = call_method(
                    scope,
                    oc,
                    "defineProperty",
                    &[p.into(), bk.into(), desc.into()],
                );
            }
        }
        if let Some(rf) = make_native_fn(scope, cb_c2d_resize, "_resize", 2, None) {
            let rk = v8_str(scope, "_resize");
            let _ =
                p.define_own_property(scope, rk.into(), rf.into(), PropertyAttribute::DONT_ENUM);
        }
    }

    let flag = if include_internal { 0 } else { 32 };
    for (name, len, op) in [
        ("fillRect", 4, 0),
        ("clearRect", 4, 1),
        ("strokeRect", 4, 2),
        ("getImageData", 4, 3),
        ("putImageData", 3, 4),
        ("createImageData", 2, 5),
        ("drawImage", 9, 6),
        ("translate", 2, 7),
        ("scale", 2, 8),
        ("rotate", 1, 9),
        ("transform", 6, 10),
        ("setTransform", 6, 11),
        ("resetTransform", 0, 12),
        ("getTransform", 0, 13),
        ("fill", 2, 14),
        ("stroke", 1, 15),
        ("clip", 2, 16),
        ("isPointInPath", 3, 17),
        ("isPointInStroke", 2, 18),
        ("save", 0, 19),
        ("restore", 0, 20),
    ] {
        let ov = v8::Integer::new(scope, op | flag);
        if let Some(f) = make_native_fn(scope, cb_c2d_draw_op, name, len, Some(ov.into())) {
            let k = v8_str(scope, name);
            let _ = p.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }

    for (name, len, op) in [
        ("beginPath", 0, 0),
        ("moveTo", 2, 1),
        ("lineTo", 2, 2),
        ("closePath", 0, 3),
        ("bezierCurveTo", 6, 4),
        ("quadraticCurveTo", 4, 5),
        ("arc", 6, 6),
        ("arcTo", 5, 7),
        ("ellipse", 8, 8),
        ("rect", 4, 9),
    ] {
        let ov = v8::Integer::new(scope, op | flag);
        if let Some(f) = make_native_fn(scope, cb_c2d_path_fwd, name, len, Some(ov.into())) {
            let k = v8_str(scope, name);
            let _ = p.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }
}
