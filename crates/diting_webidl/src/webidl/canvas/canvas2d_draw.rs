//! Native `CanvasRenderingContext2D` drawing, CSS color parser,
//! 2D affine transforms, Path2D forwarding, scanline rasterizer, clip masks,
//! ImageData transfer, and `save`/`restore`.

use crate::webidl::core::v8_helpers::rv_opt;
use std::cell::Cell;
use v8::{Local, PropertyAttribute};

use super::canvas2d_circle::{
    try_fast_clear_rect_native, try_fast_fill_native, try_fast_fill_native_rule,
    try_fast_fill_rect_native, try_fast_stroke_native, try_fast_stroke_rect_native,
};
use super::canvas2d_clip::{C2dClip, c2d_clip_native};
use super::canvas2d_fast_api::{
    c2d_clear_rect_impl, c2d_clip_impl, c2d_fill_impl, c2d_fill_rect_impl, c2d_restore_impl,
    c2d_save_impl, c2d_stroke_impl, read_color_prop_cached, read_f64_istr,
};
use super::canvas2d_gpu::{
    clear_gpu_fast_shape, ensure_cpu_synced, materialize_deferred_p2d,
    materialize_deferred_p2d_native, try_defer_path_op, try_gpu_stroke_rect,
};
use super::canvas2d_raster::{
    BlendStyle, MAX_C2D_BYTES, c2d_ab_of, c2d_draw_image_blit, c2d_id_fast, c2d_id_of,
    c2d_put_image_data, extract_subs, inv_pt, mark_c2d_dirty_native, mul_mat, read_mat_native,
    stamp_seg, tp_pt, with_c2d_native, with_c2d_native_mut, write_mat_native,
};
pub(crate) use super::canvas2d_raster::{c2d_state, init_c2d_state, js_round};
use super::path2d::{hit_test_path, hit_test_stroke, is_path2d_like, parse_c2d_path_cmd};
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::core::v8_util::{
    as_obj, priv_get, priv_set, prop_bool, prop_f64, prop_fn, prop_i32, prop_obj, prop_str_lossy,
    set_prop_bool, set_prop_f64, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, make_native_fn_fast};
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
            diting_runtime::tc_reset_safe!(tc);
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

#[inline]
pub(super) fn clone_line_dash_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ld: Local<'_, v8::Array>,
) -> Local<'s, v8::Array> {
    let n = ld.length().min(16_384);
    let copy = v8::Array::new(scope, n as i32);
    for i in 0..n {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        if let Some(item) = ld.get_index(scope, i) {
            copy.set_index(scope, i, item);
        }
    }
    copy
}

webidl_cb!(fn cb_c2d_buf_get(scope, global, args, mut rv) {
    let this = args.this();
    if let Some(id) = c2d_id_of(scope, this) {
        let _ = with_c2d_native_mut(id, |ns| {
            ns.buf_exposed = true;
            ns.dirty_y0 = 0;
            ns.dirty_y1 = ns.h;
        });
    }
    if let Some(st) = c2d_state(scope, global, this) {
        ensure_cpu_synced(scope, st);
        rv_opt(&mut rv, get_prop(scope, st, "buf"));
    }
});

webidl_cb!(fn cb_c2d_resize(scope, global, args) {
    let w = args.get(0).int32_value(scope).unwrap_or(300);
    let h = args.get(1).int32_value(scope).unwrap_or(150);
    init_c2d_state(scope, global, args.this(), w, h, false);
});

#[cfg(test)]
pub(super) static C2D_PATH_SLOW_HITS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
pub(super) static C2D_DRAW_SLOW_HITS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[inline(never)]
fn cb_c2d_path_fwd_slow(info: &v8::FunctionCallbackInfo) {
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe cb_scope, info);
    let scope: &mut v8::PinScope<'_, '_> = &mut *cb_scope;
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
    let Some(&(mname, min_args)) = PATH_ARITY.get(op as usize) else {
        return;
    };
    if min_args > 0
        && (args.length() as u32) < u32::from(min_args)
        && !crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            args.length(),
            i32::from(min_args),
            iface,
            mname,
        )
    {
        return;
    }
    let this = args.this();
    if let Some(c2d_id) = c2d_id_fast(this) {
        let cmd = match op {
            0 => Some(super::path2d::C2dPathCmd::Clear),
            3 => Some(super::path2d::C2dPathCmd::ClosePath),
            _ => parse_c2d_path_cmd(scope, iface, op, &args),
        };
        let Some(cmd) = cmd else {
            return;
        };
        let done = with_c2d_native_mut(c2d_id, |ns| {
            if ns.gpu_active || ns.p2d_deferred {
                return false;
            }
            ns.exec_path_cmd(cmd);
            true
        })
        .unwrap_or(false);
        if done {
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    let Some(st) = c2d_state(scope, global, this) else {
        return;
    };
    if try_defer_path_op(scope, global, st, op, &args) {
        return;
    }
    let Some(c2d_id) = c2d_id_of(scope, this) else {
        return;
    };
    let Some(cmd) = parse_c2d_path_cmd(scope, iface, op, &args) else {
        return;
    };
    let _ = with_c2d_native_mut(c2d_id, |ns| {
        if ns.p2d_deferred {
            materialize_deferred_p2d_native(ns);
        } else if ns.gpu_active
            && let Some(gid) = ns.gpu_id
        {
            clear_gpu_fast_shape(gid);
        }
        ns.exec_path_cmd(cmd);
    });
}

webidl_cb!(@entry pub(super) fn cb_c2d_path_fwd(info) {
    #[cfg(test)]
    C2D_PATH_SLOW_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    if super::canvas2d_path_fast::try_path_fwd_no_scope(&args) {
        return;
    }
    cb_c2d_path_fwd_slow(info);
});

webidl_cb!(@entry pub(super) fn cb_c2d_draw_op(info) {
    #[cfg(test)]
    C2D_DRAW_SLOW_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    if super::canvas2d_path_fast::try_draw_op_no_scope(&parts, &args) {
        return;
    }
    let mut rv = v8::ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe cb_scope, info);
    let scope: &mut v8::PinScope<'_, '_> = &mut *cb_scope;
    cb_c2d_draw_op_slow(scope, &args, &mut rv);
});

#[inline(never)]
fn cb_c2d_draw_op_slow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> Option<()> {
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
        && (args.length() as u32) < u32::from(min_args)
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
    let this = args.this();
    // Single-borrow native fast paths for packed Canvas2D wrappers: bypasses
    // `global`, `c2d_state`, `c2d_ab_of`, `get_backing_store`, and 6 redundant
    // `_tlv_get_addr` TLS borrows during Ignition/Sparkplug/Maglev warmup.
    if let Some(c2d_id) = c2d_id_fast(this) {
        match op {
            14 => {
                let argc = args.length();
                if argc == 0 {
                    if try_fast_fill_native(c2d_id) {
                        return None;
                    }
                } else if argc == 1 {
                    let a0 = args.get(0);
                    if a0.is_undefined() {
                        if try_fast_fill_native(c2d_id) {
                            return None;
                        }
                    } else if let Ok(s) = Local::<v8::String>::try_from(a0) {
                        let mut buf = [0u8; 16];
                        let evenodd = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut buf)
                            .is_some_and(|r| r == "evenodd");
                        if try_fast_fill_native_rule(c2d_id, evenodd) {
                            return None;
                        }
                    }
                }
            }
            15 => {
                if (args.length() == 0 || args.get(0).is_undefined())
                    && try_fast_stroke_native(c2d_id)
                {
                    return None;
                }
            }
            16 => {
                if args.length() == 0 || args.get(0).is_undefined() {
                    let _ = with_c2d_native_mut(c2d_id, |ns| {
                        if ns.p2d_deferred {
                            materialize_deferred_p2d_native(ns);
                        }
                        c2d_clip_native(ns, None, false);
                    });
                    return None;
                }
            }
            0 => {
                let (Some(x), Some(y), Some(rw), Some(rh)) = (
                    args.get(0).number_value(scope),
                    args.get(1).number_value(scope),
                    args.get(2).number_value(scope),
                    args.get(3).number_value(scope),
                ) else {
                    return None;
                };
                if !x.is_finite() || !y.is_finite() || !rw.is_finite() || !rh.is_finite() {
                    return None;
                }
                if try_fast_fill_rect_native(c2d_id, x, y, rw, rh) {
                    return None;
                }
            }
            1 => {
                let (Some(x), Some(y), Some(rw), Some(rh)) = (
                    args.get(0).number_value(scope),
                    args.get(1).number_value(scope),
                    args.get(2).number_value(scope),
                    args.get(3).number_value(scope),
                ) else {
                    return None;
                };
                if !x.is_finite() || !y.is_finite() || !rw.is_finite() || !rh.is_finite() {
                    return None;
                }
                if try_fast_clear_rect_native(c2d_id, x, y, rw, rh) {
                    return None;
                }
            }
            2 => {
                let (Some(x), Some(y), Some(rw), Some(rh)) = (
                    args.get(0).number_value(scope),
                    args.get(1).number_value(scope),
                    args.get(2).number_value(scope),
                    args.get(3).number_value(scope),
                ) else {
                    return None;
                };
                if !x.is_finite() || !y.is_finite() || !rw.is_finite() || !rh.is_finite() {
                    return None;
                }
                if try_fast_stroke_rect_native(c2d_id, x, y, rw, rh) {
                    return None;
                }
            }
            7 => {
                let (Some(x), Some(y)) = (
                    args.get(0).number_value(scope),
                    args.get(1).number_value(scope),
                ) else {
                    return None;
                };
                if x.is_finite() && y.is_finite() {
                    let _ = with_c2d_native_mut(c2d_id, |ns| {
                        ns.mat = mul_mat(ns.mat, [1.0, 0.0, 0.0, 1.0, x, y]);
                    });
                }
                return None;
            }
            8 => {
                let (Some(x), Some(y)) = (
                    args.get(0).number_value(scope),
                    args.get(1).number_value(scope),
                ) else {
                    return None;
                };
                if x.is_finite() && y.is_finite() {
                    let _ = with_c2d_native_mut(c2d_id, |ns| {
                        ns.mat = mul_mat(ns.mat, [x, 0.0, 0.0, y, 0.0, 0.0]);
                    });
                }
                return None;
            }
            9 => {
                let a = args.get(0).number_value(scope)?;
                if a.is_finite() {
                    let (s, c) = a.sin_cos();
                    let _ = with_c2d_native_mut(c2d_id, |ns| {
                        ns.mat = mul_mat(ns.mat, [c, s, -s, c, 0.0, 0.0]);
                    });
                }
                return None;
            }
            10 => {
                let mut o = [0.0; 6];
                for (i, slot) in o.iter_mut().enumerate() {
                    *slot = args.get(i as i32).number_value(scope)?;
                }
                if o.iter().all(|v| v.is_finite()) {
                    let _ = with_c2d_native_mut(c2d_id, |ns| ns.mat = mul_mat(ns.mat, o));
                }
                return None;
            }
            11 if args.length() >= 6 => {
                let mut o = [0.0; 6];
                for (i, slot) in o.iter_mut().enumerate() {
                    *slot = args.get(i as i32).number_value(scope)?;
                }
                if o.iter().all(|v| v.is_finite()) {
                    let _ = with_c2d_native_mut(c2d_id, |ns| ns.mat = o);
                }
                return None;
            }
            11 if args.length() == 0 || (args.length() == 1 && args.get(0).is_undefined()) => {
                let _ = with_c2d_native_mut(c2d_id, |ns| ns.mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
                return None;
            }
            12 => {
                let _ = with_c2d_native_mut(c2d_id, |ns| ns.mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
                return None;
            }
            13 => {
                let m = read_mat_native(c2d_id);
                let out = v8::Object::new(scope);
                for (k, v) in [
                    (b"a".as_slice(), m[0]),
                    (b"b", m[1]),
                    (b"c", m[2]),
                    (b"d", m[3]),
                    (b"e", m[4]),
                    (b"f", m[5]),
                ] {
                    let ks = crate::webidl::core::v8_util::istr(scope, k);
                    let nv = v8::Number::new(scope, v);
                    let _ = out.set(scope, ks.into(), nv.into());
                }
                rv.set(out.into());
                return None;
            }
            19 => {
                if super::canvas2d_circle::blend::try_fast_save_native(c2d_id) {
                    return None;
                }
                if let Some(st) = this
                    .get_internal_field(scope, 1)
                    .and_then(|d| Local::<v8::Value>::try_from(d).ok())
                    .and_then(as_obj)
                {
                    c2d_save_impl(scope, this, st, c2d_id);
                    return None;
                }
            }
            20 => {
                if let Some((fill_ch, stroke_ch)) =
                    super::canvas2d_circle::blend::try_fast_restore_native(c2d_id)
                {
                    if fill_ch || stroke_ch {
                        let undef: Local<v8::Value> = v8::undefined(scope).into();
                        if fill_ch {
                            this.set_internal_field(3, undef.into());
                        }
                        if stroke_ch {
                            this.set_internal_field(4, undef.into());
                        }
                    }
                    return None;
                }
                if let Some(st) = this
                    .get_internal_field(scope, 1)
                    .and_then(|d| Local::<v8::Value>::try_from(d).ok())
                    .and_then(as_obj)
                {
                    c2d_restore_impl(scope, this, st, c2d_id);
                    return None;
                }
            }
            _ => {}
        }
    }
    let global = scope.get_current_context().global(scope);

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
            && let Some(inst) = id_ctor.new_instance(scope, &[wv.into(), hv.into()])
        {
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
    let c2d_id = c2d_id_of(scope, this).unwrap_or(0);
    let (w, h, m) = with_c2d_native(c2d_id, |ns| (ns.w, ns.h, ns.mat)).unwrap_or_else(|| {
        (
            prop_i32(scope, st, "w").unwrap_or(300),
            prop_i32(scope, st, "h").unwrap_or(150),
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        )
    });

    match op {
        0 => {
            // fillRect(x, y, rw, rh)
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
            c2d_fill_rect_impl(scope, this, st, c2d_id, x, y, rw, rh);
        }
        1 => {
            // clearRect(x, y, rw, rh)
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
            c2d_clear_rect_impl(scope, this, st, c2d_id, x, y, rw, rh);
        }
        2 => {
            // strokeRect(x, y, rw, rh)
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
            if with_c2d_native(c2d_id, |ns| ns.clip.is_empty()).unwrap_or(false) {
                return None;
            }
            let rgba = read_color_prop_cached(scope, this, b"strokeStyle", c2d_id, false);
            let lw = read_f64_istr(scope, this, b"lineWidth", 1.0);
            let ga = read_f64_istr(scope, this, b"globalAlpha", 1.0);
            let style = BlendStyle::new(rgba, ga);
            if style.is_transparent() {
                return None;
            }
            if try_gpu_stroke_rect(scope, this, st, x, y, rw, rh, lw, m, rgba, ga) {
                return None;
            }
            ensure_cpu_synced(scope, st);
            let rad = (js_round(lw.max(1.0) / 2.0) as i32).max(1);
            let ab = c2d_ab_of(scope, this, st)?;
            let store = ab.get_backing_store();
            let pts = [
                tp_pt(m, x, y),
                tp_pt(m, x + rw, y),
                tp_pt(m, x + rw, y + rh),
                tp_pt(m, x, y + rh),
            ];
            let drew = with_c2d_native(c2d_id, |ns| {
                for i in 0..4 {
                    stamp_seg(
                        &store,
                        &ns.clip,
                        w,
                        h,
                        pts[i],
                        pts[(i + 1) % 4],
                        rad,
                        &style,
                    );
                }
                true
            })
            .unwrap_or_else(|| {
                for i in 0..4 {
                    stamp_seg(
                        &store,
                        &C2dClip::None,
                        w,
                        h,
                        pts[i],
                        pts[(i + 1) % 4],
                        rad,
                        &style,
                    );
                }
                true
            });
            if drew {
                mark_c2d_dirty_native(c2d_id);
            }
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
            let src_ab = get_prop(scope, st, "ab")
                .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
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
                DrawImageSrc::Owned(crate::webidl::fetch::fetch_helpers::read_bytes_from_val(
                    scope, d_val,
                ))
            };
            let dst = dst_ab.get_backing_store();
            let src_cells: &[Cell<u8>] = match &mut src {
                DrawImageSrc::BackingStore { store, offset, len } => {
                    &store[*offset..*offset + *len]
                }
                DrawImageSrc::Owned(v) => Cell::from_mut(v.as_mut_slice()).as_slice_of_cells(),
            };
            if c2d_put_image_data(&dst, w, h, src_cells, iw, ih, dx, dy) {
                mark_c2d_dirty_native(c2d_id);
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
            let ga = read_f64_istr(scope, this, b"globalAlpha", 1.0);
            let dst = dst_ab.get_backing_store();
            let src_cells: &[Cell<u8>] = match &mut src_pixels {
                DrawImageSrc::BackingStore { store, offset, len } => {
                    &store[*offset..*offset + *len]
                }
                DrawImageSrc::Owned(v) => Cell::from_mut(v.as_mut_slice()).as_slice_of_cells(),
            };
            let touched = with_c2d_native(c2d_id, |ns| {
                c2d_draw_image_blit(
                    &dst, &ns.clip, w, h, src_cells, src_w, src_h, sx, sy, sw, sh, cap_dx, cap_dy,
                    cap_dw, cap_dh, ga,
                )
            })
            .unwrap_or_else(|| {
                c2d_draw_image_blit(
                    &dst,
                    &C2dClip::None,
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
                )
            });
            if touched {
                mark_c2d_dirty_native(c2d_id);
            }
        }
        7 => {
            // translate(x, y)
            let (Some(x), Some(y)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
            ) else {
                return None;
            };
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            write_mat_native(c2d_id, mul_mat(m, [1.0, 0.0, 0.0, 1.0, x, y]));
        }
        8 => {
            // scale(x, y)
            let (Some(x), Some(y)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
            ) else {
                return None;
            };
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            write_mat_native(c2d_id, mul_mat(m, [x, 0.0, 0.0, y, 0.0, 0.0]));
        }
        9 => {
            // rotate(a)
            let a = args.get(0).number_value(scope)?;
            if !a.is_finite() {
                return None;
            }
            let (s, c) = a.sin_cos();
            write_mat_native(c2d_id, mul_mat(m, [c, s, -s, c, 0.0, 0.0]));
        }
        10 => {
            // transform(a, b, c, d, e, f)
            let mut o = [0.0; 6];
            for (i, slot) in o.iter_mut().enumerate() {
                let n = (args.get(i as i32).number_value(scope))?;
                *slot = n;
            }
            if !o.iter().all(|v| v.is_finite()) {
                return None;
            }
            write_mat_native(c2d_id, mul_mat(m, o));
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
                write_mat_native(c2d_id, o);
            } else if args.length() == 0 || (args.length() == 1 && args.get(0).is_undefined()) {
                write_mat_native(c2d_id, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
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
                        Some(v) => v.number_value(scope)?,
                        None => def,
                    };
                }
                if !o.iter().all(|v| v.is_finite()) {
                    return None;
                }
                write_mat_native(c2d_id, o);
            } else {
                throw_type_error(
                    scope,
                    "Failed to execute 'setTransform' on 'CanvasRenderingContext2D': Valid arities are: [0], [1], [6].",
                );
            }
        }
        12 => {
            // resetTransform()
            write_mat_native(c2d_id, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        }
        13 => {
            // getTransform()
            let m = read_mat_native(c2d_id);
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
                let po = as_obj(a0).filter(|o| is_path2d_like(scope, *o));
                (po, args.get(1))
            };
            let evenodd = rule_val.is_string() && rule_val.to_rust_string_lossy(scope) == "evenodd";
            c2d_fill_impl(scope, this, st, c2d_id, w, h, m, path_opt, evenodd);
        }
        15 => {
            // stroke(path?)
            let path_opt = as_obj(args.get(0)).filter(|o| is_path2d_like(scope, *o));
            c2d_stroke_impl(scope, this, st, c2d_id, w, h, m, path_opt);
        }
        16 => {
            // clip(path?, rule?)
            let a0 = args.get(0);
            let (path_opt, rule_val) = if a0.is_string() {
                (None, a0)
            } else {
                let po = as_obj(a0).filter(|o| is_path2d_like(scope, *o));
                (po, args.get(1))
            };
            let evenodd = rule_val.is_string() && rule_val.to_rust_string_lossy(scope) == "evenodd";
            c2d_clip_impl(scope, c2d_id, path_opt, evenodd);
        }
        17 => {
            // isPointInPath(a, b, c)
            let a0 = args.get(0);
            let path_opt = as_obj(a0).filter(|o| is_path2d_like(scope, *o));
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
            let evenodd = rule_v.is_string() && rule_v.to_rust_string_lossy(scope) == "evenodd";
            let hit = if let Some(owner) = path_opt {
                hit_test_path(&extract_subs(scope, owner), ux, uy, evenodd)
            } else {
                materialize_deferred_p2d(scope, global, st);
                with_c2d_native_mut(c2d_id, |ns| {
                    ns.materialize_fast_circle();
                    hit_test_path(&ns.path.subs, ux, uy, evenodd)
                })
                .unwrap_or(false)
            };
            rv.set_bool(hit);
        }
        18 => {
            // isPointInStroke(a, b, c?)
            let a0 = args.get(0);
            let path_opt = as_obj(a0).filter(|o| is_path2d_like(scope, *o));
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
            let lw = prop_f64(scope, this, "lineWidth").unwrap_or(1.0);
            let tol = (lw / 2.0).max(0.5);
            let hit = if let Some(owner) = path_opt {
                hit_test_stroke(&extract_subs(scope, owner), ux, uy, tol)
            } else {
                materialize_deferred_p2d(scope, global, st);
                with_c2d_native_mut(c2d_id, |ns| {
                    ns.materialize_fast_circle();
                    hit_test_stroke(&ns.path.subs, ux, uy, tol)
                })
                .unwrap_or(false)
            };
            rv.set_bool(hit);
        }
        19 => {
            c2d_save_impl(scope, this, st, c2d_id);
        }
        20 => {
            c2d_restore_impl(scope, this, st, c2d_id);
        }
        _ => {}
    }
    None
}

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
        let fn_opt = match super::canvas2d_fast_api::draw_fast_cfuncs(op) {
            Some(cfs) => {
                make_native_fn_fast(scope, cb_c2d_draw_op, cfs, name, len, Some(ov.into()))
            }
            None => make_native_fn(scope, cb_c2d_draw_op, name, len, Some(ov.into())),
        };
        if let Some(f) = fn_opt {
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
        let fn_opt = match super::canvas2d_fast_api::path_fast_cfuncs(op) {
            Some(cfs) => {
                make_native_fn_fast(scope, cb_c2d_path_fwd, cfs, name, len, Some(ov.into()))
            }
            None => make_native_fn(scope, cb_c2d_path_fwd, name, len, Some(ov.into())),
        };
        if let Some(f) = fn_opt {
            let k = v8_str(scope, name);
            let _ = p.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }
}

/// Native snapshot of the 5 hot style properties mirrored in
/// [`super::canvas2d_raster::NativeC2dState`], letting `c2d_save_impl` /
/// `c2d_restore_impl` skip 5 V8 getter/setter FFI calls and CSS color
/// re-parsing per `save()`/`restore()` pair.
pub(crate) struct NativeStyleSnap {
    pub(super) depth: usize,
    pub(super) fill_str: super::canvas2d_circle::blend::ColorStr,
    pub(super) fill_rgba: Option<[u8; 4]>,
    pub(super) last_fill_rgba: [u8; 4],
    pub(super) fill_is_obj: bool,
    pub(super) stroke_str: super::canvas2d_circle::blend::ColorStr,
    pub(super) stroke_rgba: Option<[u8; 4]>,
    pub(super) last_stroke_rgba: [u8; 4],
    pub(super) stroke_is_obj: bool,
    pub(super) global_alpha: f64,
    pub(super) line_width: f64,
    pub(super) global_composite_op: &'static str,
    pub(super) global_composite_default: bool,
    pub(super) text_align: &'static str,
    pub(super) text_baseline: &'static str,
    pub(super) line_cap: &'static str,
    pub(super) line_join: &'static str,
}

#[inline]
pub(super) fn push_native_style_snap(
    ns: &mut super::canvas2d_raster::NativeC2dState,
    depth: usize,
) {
    use super::canvas2d_circle::blend::ColorStr;
    let entry = NativeStyleSnap {
        depth,
        fill_str: if ns.fill_is_obj {
            ColorStr::from_str("")
        } else {
            ns.last_fill_str.clone()
        },
        fill_rgba: ns.fill_rgba,
        last_fill_rgba: ns.last_fill_rgba,
        fill_is_obj: ns.fill_is_obj,
        stroke_str: if ns.stroke_is_obj {
            ColorStr::from_str("")
        } else {
            ns.last_stroke_str.clone()
        },
        stroke_rgba: ns.stroke_rgba,
        last_stroke_rgba: ns.last_stroke_rgba,
        stroke_is_obj: ns.stroke_is_obj,
        global_alpha: ns.global_alpha,
        line_width: ns.line_width,
        global_composite_op: ns.global_composite_op,
        global_composite_default: ns.global_composite_default,
        text_align: ns.text_align,
        text_baseline: ns.text_baseline,
        line_cap: ns.line_cap,
        line_join: ns.line_join,
    };
    let v = &mut ns.style_stack;
    if !v.is_empty() && (depth == 1 || v.last().is_some_and(|last| last.depth >= depth)) {
        v.retain(|e| e.depth < depth);
    }
    v.push(entry);
}

/// Restore the native style snapshot for `expected_depth`.
/// Returns `Some((fill_was_obj, stroke_was_obj, fill_changed, stroke_changed))`.
#[inline]
pub(super) fn pop_restore_native_style_snap(
    ns: &mut super::canvas2d_raster::NativeC2dState,
    expected_depth: usize,
) -> Option<(bool, bool, bool, bool)> {
    let ss = if ns
        .style_stack
        .last()
        .is_some_and(|e| e.depth == expected_depth)
    {
        ns.style_stack.pop()?
    } else {
        return None;
    };
    ns.global_alpha = ss.global_alpha;
    ns.line_width = ss.line_width;
    ns.global_composite_op = ss.global_composite_op;
    ns.global_composite_default = ss.global_composite_default;
    ns.text_align = ss.text_align;
    ns.text_baseline = ss.text_baseline;
    ns.line_cap = ss.line_cap;
    ns.line_join = ss.line_join;
    let fill_changed = if !ss.fill_is_obj {
        let changed = ns.fill_is_obj || ns.last_fill_str.as_str() != ss.fill_str.as_str();
        ns.fill_is_obj = false;
        ns.fill_rgba = ss.fill_rgba;
        ns.last_fill_rgba = ss.last_fill_rgba;
        ns.last_fill_str = ss.fill_str;
        changed
    } else {
        true
    };
    let stroke_changed = if !ss.stroke_is_obj {
        let changed = ns.stroke_is_obj || ns.last_stroke_str.as_str() != ss.stroke_str.as_str();
        ns.stroke_is_obj = false;
        ns.stroke_rgba = ss.stroke_rgba;
        ns.last_stroke_rgba = ss.last_stroke_rgba;
        ns.last_stroke_str = ss.stroke_str;
        changed
    } else {
        true
    };
    Some((
        ss.fill_is_obj,
        ss.stroke_is_obj,
        fill_changed,
        stroke_changed,
    ))
}
