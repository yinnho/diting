//! V8 158 `Type::Void` Fast API callbacks for hot `CanvasRenderingContext2D`
//! path, transform, state, and draw methods (`beginPath`, `closePath`,
//! `moveTo`, `lineTo`, `bezierCurveTo`, `quadraticCurveTo`, `rect`, `arc`,
//! `translate`, `scale`, `rotate`, `resetTransform`, `clip`, `fill`, `stroke`,
//! `save`, `restore`, `fillRect`, `clearRect`).
//!
//! TurboFan passes unboxed `f64` coordinates directly in FP registers, skipping
//! `FunctionCallbackArguments` marshalling, `v8::Number` boxing, `args.data()`
//! decoding, and `check_min_args`. Every callback returns `Type::Void` (100%
//! lazy-deopt safe in V8 158) and registers all 3 external pointers via
//! `push_canvas2d_fast_api_refs`.

use v8::Local;

use super::canvas_api::{PRIV_C2D_ATTR, set_hot_style_val, set_native_paint_str};
use super::canvas_font::PRIV_C2D_FONT;
pub(super) use super::canvas2d_circle::clear_native_style_stack;
use super::canvas2d_circle::{
    fill_native_path_into, pop_restore_native_style_snap, push_native_style_snap,
    stroke_native_path_into, stroke_subs_ref, try_fast_clear_rect_native, try_fast_fill_native,
    try_fast_fill_native_rule, try_fast_fill_rect_native, try_fast_stroke_native,
};
use super::canvas2d_clip::{
    C2dClip, c2d_clip_native, clear_polys_clipped, clear_rect_device_clipped, fill_polys_clipped,
    fill_rect_device_clipped, fill_subs_clipped,
};
use super::canvas2d_draw::clone_line_dash_arr;
use super::canvas2d_gpu::{
    ensure_cpu_synced, materialize_deferred_p2d_native, try_gpu_clear_rect, try_gpu_fill_fast_path,
    try_gpu_fill_rect,
};
use super::canvas2d_raster::{
    BlendStyle, c2d_ab_of, c2d_id_fast, c2d_id_of, c2d_invalidate_font, c2d_state, extract_subs,
    js_round, mark_c2d_dirty_native, mul_mat, parse_color_cached_fill, parse_color_cached_stroke,
    tp_pt, with_c2d_native, with_c2d_native_mut,
};
use super::path2d::C2dPathCmd;
use crate::webidl::core::convert::throw_dom_exception;
use crate::webidl::core::v8_util::{as_arr, istr, priv_get, priv_get_obj, priv_set, prop_i32};
use crate::webidl::finalize::finalize_window::{
    RawCb, SyncCFunction, SyncCFunctionInfo, push_fast_cfunc_refs,
};

#[inline]
pub(super) fn get_istr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    key: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let k = istr(scope, key);
    obj.get(scope, k.into())
}

#[inline]
pub(super) fn set_istr(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &[u8],
    val: Local<'_, v8::Value>,
) {
    let k = istr(scope, key);
    let _ = obj.set(scope, k.into(), val);
}

#[inline]
pub(super) fn read_f64_istr(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &[u8],
    default: f64,
) -> f64 {
    get_istr(scope, obj, key)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(default)
}

#[inline]
pub(super) fn read_color_prop_cached(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    key: &[u8],
    c2d_id: u64,
    is_fill: bool,
) -> [u8; 4] {
    if let Some(Some(rgba)) = with_c2d_native(c2d_id, |ns| {
        if is_fill {
            ns.fill_rgba
        } else {
            ns.stroke_rgba
        }
    }) {
        return rgba;
    }
    let Some(v) = get_istr(scope, this, key) else {
        return [0, 0, 0, 255];
    };
    let mut buf = [0u8; 64];
    if let Ok(s) = Local::<v8::String>::try_from(v)
        && let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut buf)
    {
        return if is_fill {
            parse_color_cached_fill(c2d_id, ascii)
        } else {
            parse_color_cached_stroke(c2d_id, ascii)
        };
    }
    let raw = v.to_rust_string_lossy(scope);
    if is_fill {
        parse_color_cached_fill(c2d_id, &raw)
    } else {
        parse_color_cached_stroke(c2d_id, &raw)
    }
}

#[inline]
fn apply_path_cmd_native(c2d_id: u64, cmd: C2dPathCmd) {
    let _ = with_c2d_native_mut(c2d_id, |ns| {
        if ns.p2d_deferred {
            materialize_deferred_p2d_native(ns);
        }
        ns.exec_path_cmd(cmd);
    });
}

#[inline(never)]
fn exec_fast_path_cmd_slow(
    recv: Local<v8::Object>,
    cmd: C2dPathCmd,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    if let Some(c2d_id) = c2d_id_of(scope, recv) {
        apply_path_cmd_native(c2d_id, cmd);
    }
}

#[inline]
fn exec_fast_path_cmd(
    recv: Local<v8::Object>,
    cmd: C2dPathCmd,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    if let Some(c2d_id) = c2d_id_fast(recv) {
        apply_path_cmd_native(c2d_id, cmd);
        return;
    }
    exec_fast_path_cmd_slow(recv, cmd, opts);
}

#[inline(never)]
fn exec_fast_mat_slow(
    recv: Local<v8::Object>,
    mat: Option<[f64; 6]>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    if let Some(c2d_id) = c2d_id_of(scope, recv) {
        let _ = with_c2d_native_mut(c2d_id, |ns| {
            ns.mat = match mat {
                Some(o) => mul_mat(ns.mat, o),
                None => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            };
        });
    }
}

#[inline]
fn exec_fast_mat(
    recv: Local<v8::Object>,
    mat: Option<[f64; 6]>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    if let Some(c2d_id) = c2d_id_fast(recv) {
        let _ = with_c2d_native_mut(c2d_id, |ns| {
            ns.mat = match mat {
                Some(o) => mul_mat(ns.mat, o),
                None => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            };
        });
        return;
    }
    exec_fast_mat_slow(recv, mat, opts);
}

// ---------------------------------------------------------------------------
// Path & Transform Fast API callbacks (zero-PinScope on packed C2D wrappers)
// ---------------------------------------------------------------------------

unsafe extern "C" fn fast_c2d_begin_path(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        exec_fast_path_cmd(recv, C2dPathCmd::Clear, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_close_path(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        exec_fast_path_cmd(recv, C2dPathCmd::ClosePath, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_move_to(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if x.is_finite() && y.is_finite() {
            exec_fast_path_cmd(recv, C2dPathCmd::MoveTo(x, y), unsafe { &*options });
        }
    });
}

unsafe extern "C" fn fast_c2d_line_to(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if x.is_finite() && y.is_finite() {
            exec_fast_path_cmd(recv, C2dPathCmd::LineTo(x, y), unsafe { &*options });
        }
    });
}

unsafe extern "C" fn fast_c2d_bezier_to(
    recv: Local<v8::Object>,
    c1x: f64,
    c1y: f64,
    c2x: f64,
    c2y: f64,
    x: f64,
    y: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if c1x.is_finite()
            && c1y.is_finite()
            && c2x.is_finite()
            && c2y.is_finite()
            && x.is_finite()
            && y.is_finite()
        {
            exec_fast_path_cmd(
                recv,
                C2dPathCmd::BezierTo(c1x, c1y, c2x, c2y, x, y),
                unsafe { &*options },
            );
        }
    });
}

unsafe extern "C" fn fast_c2d_quad_to(
    recv: Local<v8::Object>,
    cx: f64,
    cy: f64,
    x: f64,
    y: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if cx.is_finite() && cy.is_finite() && x.is_finite() && y.is_finite() {
            exec_fast_path_cmd(recv, C2dPathCmd::QuadTo(cx, cy, x, y), unsafe { &*options });
        }
    });
}

unsafe extern "C" fn fast_c2d_rect(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() {
            exec_fast_path_cmd(recv, C2dPathCmd::Rect(x, y, w, h), unsafe { &*options });
        }
    });
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn fast_c2d_arc_inner(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    r: f64,
    s: f64,
    e: f64,
    ccw: bool,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    if !x.is_finite() || !y.is_finite() || !r.is_finite() || !s.is_finite() || !e.is_finite() {
        return;
    }
    if r < 0.0 {
        v8::callback_scope!(unsafe scope, opts);
        throw_dom_exception(
            scope,
            "Failed to execute 'arc' on 'CanvasRenderingContext2D': The radius provided is negative.",
            "IndexSizeError",
        );
        return;
    }
    exec_fast_path_cmd(recv, C2dPathCmd::Arc(x, y, r, s, e, ccw), opts);
}

unsafe extern "C" fn fast_c2d_arc(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    r: f64,
    s: f64,
    e: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        fast_c2d_arc_inner(recv, x, y, r, s, e, false, unsafe { &*options });
    });
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn fast_c2d_arc6(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    r: f64,
    s: f64,
    e: f64,
    ccw: bool,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        fast_c2d_arc_inner(recv, x, y, r, s, e, ccw, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_translate(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if x.is_finite() && y.is_finite() {
            exec_fast_mat(recv, Some([1.0, 0.0, 0.0, 1.0, x, y]), unsafe { &*options });
        }
    });
}

unsafe extern "C" fn fast_c2d_scale(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if x.is_finite() && y.is_finite() {
            exec_fast_mat(recv, Some([x, 0.0, 0.0, y, 0.0, 0.0]), unsafe { &*options });
        }
    });
}

unsafe extern "C" fn fast_c2d_rotate(
    recv: Local<v8::Object>,
    a: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if a.is_finite() {
            let (s, c) = a.sin_cos();
            exec_fast_mat(recv, Some([c, s, -s, c, 0.0, 0.0]), unsafe { &*options });
        }
    });
}

unsafe extern "C" fn fast_c2d_reset_transform(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        exec_fast_mat(recv, None, unsafe { &*options });
    });
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn fast_c2d_set_transform(
    recv: Local<v8::Object>,
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if !(a.is_finite()
            && b.is_finite()
            && c.is_finite()
            && d.is_finite()
            && e.is_finite()
            && f.is_finite())
        {
            return;
        }
        let mat = [a, b, c, d, e, f];
        if let Some(c2d_id) = c2d_id_fast(recv) {
            let _ = with_c2d_native_mut(c2d_id, |ns| ns.mat = mat);
            return;
        }
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        if let Some(c2d_id) = c2d_id_of(scope, recv) {
            let _ = with_c2d_native_mut(c2d_id, |ns| ns.mat = mat);
        }
    });
}

// ---------------------------------------------------------------------------
// Shared Draw / Clip / Save / Restore Implementations
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(super) fn c2d_fill_rect_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    c2d_id: u64,
    x: f64,
    y: f64,
    rw: f64,
    rh: f64,
) {
    if c2d_id != 0 && try_fast_fill_rect_native(c2d_id, x, y, rw, rh) {
        return;
    }
    let (w, h, m, clip_empty) =
        with_c2d_native(c2d_id, |ns| (ns.w, ns.h, ns.mat, ns.clip.is_empty())).unwrap_or_else(
            || {
                (
                    prop_i32(scope, st, "w").unwrap_or(300),
                    prop_i32(scope, st, "h").unwrap_or(150),
                    [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    false,
                )
            },
        );
    if clip_empty {
        return;
    }
    let rgba = read_color_prop_cached(scope, this, b"fillStyle", c2d_id, true);
    let ga = read_f64_istr(scope, this, b"globalAlpha", 1.0);
    if rgba[3] == 0 || ga <= 0.0 {
        return;
    }
    if try_gpu_fill_rect(scope, this, st, x, y, rw, rh, m, rgba, ga) {
        return;
    }
    ensure_cpu_synced(scope, st);
    let Some(ab) = c2d_ab_of(scope, this, st) else {
        return;
    };
    let store = ab.get_backing_store();
    let touched = if m[1] == 0.0 && m[2] == 0.0 {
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
        with_c2d_native(c2d_id, |ns| {
            fill_rect_device_clipped(&store, &ns.clip, w, h, px0, py0, px1, py1, ga, rgba)
        })
        .unwrap_or_else(|| {
            fill_rect_device_clipped(&store, &C2dClip::None, w, h, px0, py0, px1, py1, ga, rgba)
        })
    } else {
        let poly = vec![
            tp_pt(m, x, y),
            tp_pt(m, x + rw, y),
            tp_pt(m, x + rw, y + rh),
            tp_pt(m, x, y + rh),
        ];
        let style = BlendStyle::new(rgba, ga);
        with_c2d_native(c2d_id, |ns| {
            fill_polys_clipped(
                &store,
                &ns.clip,
                w,
                h,
                std::slice::from_ref(&poly),
                false,
                &style,
            )
        })
        .unwrap_or_else(|| {
            fill_polys_clipped(
                &store,
                &C2dClip::None,
                w,
                h,
                std::slice::from_ref(&poly),
                false,
                &style,
            )
        })
    };
    if touched {
        mark_c2d_dirty_native(c2d_id);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn c2d_clear_rect_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    c2d_id: u64,
    x: f64,
    y: f64,
    rw: f64,
    rh: f64,
) {
    if c2d_id != 0 && try_fast_clear_rect_native(c2d_id, x, y, rw, rh) {
        return;
    }
    let (w, h, m, clip_empty) =
        with_c2d_native(c2d_id, |ns| (ns.w, ns.h, ns.mat, ns.clip.is_empty())).unwrap_or_else(
            || {
                (
                    prop_i32(scope, st, "w").unwrap_or(300),
                    prop_i32(scope, st, "h").unwrap_or(150),
                    [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    false,
                )
            },
        );
    if clip_empty {
        return;
    }
    if try_gpu_clear_rect(scope, st, x, y, rw, rh, m) {
        return;
    }
    ensure_cpu_synced(scope, st);
    let Some(ab) = c2d_ab_of(scope, this, st) else {
        return;
    };
    let store = ab.get_backing_store();
    let touched = if m[1] == 0.0 && m[2] == 0.0 {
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
        with_c2d_native(c2d_id, |ns| {
            clear_rect_device_clipped(&store, &ns.clip, w, h, px0, py0, px1, py1)
        })
        .unwrap_or_else(|| {
            clear_rect_device_clipped(&store, &C2dClip::None, w, h, px0, py0, px1, py1)
        })
    } else {
        let poly = vec![
            tp_pt(m, x, y),
            tp_pt(m, x + rw, y),
            tp_pt(m, x + rw, y + rh),
            tp_pt(m, x, y + rh),
        ];
        with_c2d_native(c2d_id, |ns| {
            clear_polys_clipped(&store, &ns.clip, w, h, std::slice::from_ref(&poly))
        })
        .unwrap_or_else(|| {
            clear_polys_clipped(&store, &C2dClip::None, w, h, std::slice::from_ref(&poly))
        })
    };
    if touched {
        mark_c2d_dirty_native(c2d_id);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn c2d_fill_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    c2d_id: u64,
    w: i32,
    h: i32,
    m: [f64; 6],
    path_opt: Option<Local<'_, v8::Object>>,
    evenodd: bool,
) {
    if path_opt.is_none() && c2d_id != 0 && try_fast_fill_native_rule(c2d_id, evenodd) {
        return;
    }
    if with_c2d_native(c2d_id, |ns| ns.clip.is_empty()).unwrap_or(false) {
        return;
    }
    let rgba = read_color_prop_cached(scope, this, b"fillStyle", c2d_id, true);
    let ga = with_c2d_native(c2d_id, |ns| ns.global_alpha)
        .unwrap_or_else(|| read_f64_istr(scope, this, b"globalAlpha", 1.0));
    if rgba[3] == 0 || ga <= 0.0 {
        return;
    }
    if path_opt.is_none() && try_gpu_fill_fast_path(scope, this, st, m, rgba, ga) {
        return;
    }
    ensure_cpu_synced(scope, st);
    let Some(ab) = c2d_ab_of(scope, this, st) else {
        return;
    };
    let store = ab.get_backing_store();
    let touched = if let Some(owner) = path_opt {
        let subs = extract_subs(scope, owner);
        if subs.is_empty() {
            return;
        }
        let style = BlendStyle::new(rgba, ga);
        with_c2d_native(c2d_id, |ns| {
            fill_subs_clipped(&store, &ns.clip, w, h, &subs, m, evenodd, rgba, ga, &style)
        })
        .unwrap_or_else(|| {
            fill_subs_clipped(
                &store,
                &C2dClip::None,
                w,
                h,
                &subs,
                m,
                evenodd,
                rgba,
                ga,
                &style,
            )
        })
    } else {
        with_c2d_native_mut(c2d_id, |ns| {
            fill_native_path_into(ns, &store, w, h, m, rgba, ga, evenodd)
        })
        .unwrap_or(false)
    };
    if touched {
        mark_c2d_dirty_native(c2d_id);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn c2d_stroke_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    c2d_id: u64,
    w: i32,
    h: i32,
    m: [f64; 6],
    path_opt: Option<Local<'_, v8::Object>>,
) {
    if path_opt.is_none() && c2d_id != 0 && try_fast_stroke_native(c2d_id) {
        return;
    }
    if with_c2d_native(c2d_id, |ns| ns.clip.is_empty()).unwrap_or(false) {
        return;
    }
    let rgba = read_color_prop_cached(scope, this, b"strokeStyle", c2d_id, false);
    let (ga, lw) =
        with_c2d_native(c2d_id, |ns| (ns.global_alpha, ns.line_width)).unwrap_or_else(|| {
            (
                read_f64_istr(scope, this, b"globalAlpha", 1.0),
                read_f64_istr(scope, this, b"lineWidth", 1.0),
            )
        });
    if rgba[3] == 0 || ga <= 0.0 {
        return;
    }
    ensure_cpu_synced(scope, st);
    let Some(ab) = c2d_ab_of(scope, this, st) else {
        return;
    };
    let store = ab.get_backing_store();
    let touched = if let Some(owner) = path_opt {
        let subs = extract_subs(scope, owner);
        let style = BlendStyle::new(rgba, ga);
        let rad = (js_round(lw.max(1.0) / 2.0) as i32).max(1);
        with_c2d_native(c2d_id, |ns| {
            stroke_subs_ref(&store, &ns.clip, w, h, m, &subs, rad, style.as_ref())
        })
        .unwrap_or_else(|| {
            stroke_subs_ref(&store, &C2dClip::None, w, h, m, &subs, rad, style.as_ref())
        })
    } else {
        with_c2d_native_mut(c2d_id, |ns| {
            stroke_native_path_into(ns, &store, w, h, m, rgba, ga, lw)
        })
        .unwrap_or(false)
    };
    if touched {
        mark_c2d_dirty_native(c2d_id);
    }
}

pub(super) fn c2d_clip_impl(
    scope: &mut v8::PinScope<'_, '_>,
    c2d_id: u64,
    path_opt: Option<Local<'_, v8::Object>>,
    evenodd: bool,
) {
    if let Some(owner) = path_opt {
        let subs = extract_subs(scope, owner);
        let _ = with_c2d_native_mut(c2d_id, |ns| c2d_clip_native(ns, Some(&subs), evenodd));
    } else {
        let _ = with_c2d_native_mut(c2d_id, |ns| {
            if ns.p2d_deferred {
                materialize_deferred_p2d_native(ns);
            }
            c2d_clip_native(ns, None, evenodd);
        });
    }
}

const SAVE_PROP_BYTES: [&[u8]; 7] = [
    b"fillStyle",
    b"strokeStyle",
    b"globalAlpha",
    b"globalCompositeOperation",
    b"lineWidth",
    b"textAlign",
    b"textBaseline",
];

pub(super) fn c2d_save_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    c2d_id: u64,
) {
    let Some(stack) = get_istr(scope, st, b"stack").and_then(as_arr) else {
        return;
    };
    let native_info = with_c2d_native_mut(c2d_id, |ns| {
        ns.mat_stack.push(ns.mat);
        ns.clip_stack.push(ns.clip.clone());
        ns.attr_ver_stack.push(ns.attr_ver);
        ns.has_line_dash_stack.push(ns.has_line_dash);
        push_native_style_snap(c2d_id, ns, ns.mat_stack.len());
        (
            ns.attr_ver,
            ns.cached_attr_snap_ver,
            ns.fill_is_obj,
            ns.stroke_is_obj,
        )
    });
    let snap = v8::Array::new(scope, 9);
    if let Some((_, _, fill_is_obj, stroke_is_obj)) = native_info {
        if fill_is_obj && let Some(v) = get_istr(scope, this, b"fillStyle") {
            snap.set_index(scope, 0, v);
        }
        if stroke_is_obj && let Some(v) = get_istr(scope, this, b"strokeStyle") {
            snap.set_index(scope, 1, v);
        }
        for (i, prop) in SAVE_PROP_BYTES.iter().enumerate().skip(5) {
            if let Some(v) = get_istr(scope, this, prop) {
                snap.set_index(scope, i as u32, v);
            }
        }
    } else {
        for (i, prop) in SAVE_PROP_BYTES.iter().enumerate() {
            if let Some(v) = get_istr(scope, this, prop) {
                snap.set_index(scope, i as u32, v);
            }
        }
    }
    let fs = priv_get(scope, this, PRIV_C2D_FONT).unwrap_or_else(|| v8::null(scope).into());
    snap.set_index(scope, 7, fs);
    let attr_ver_info = native_info.map(|(a, b, _, _)| (a, b));
    if let Some((attr_ver, cached_ver)) = attr_ver_info
        && attr_ver == cached_ver
        && let Some(cached) = get_istr(scope, st, b"attrSnap")
    {
        snap.set_index(scope, 8, cached);
    } else if let Some(attr_st) = priv_get_obj(scope, this, PRIV_C2D_ATTR) {
        let n_attrs = super::canvas_api::STATE_ATTRS.len();
        let attr_arr = v8::Array::new(scope, (n_attrs + 1) as i32);
        for (i, &attr) in super::canvas_api::STATE_ATTRS.iter().enumerate() {
            if let Some(v) = get_istr(scope, attr_st, attr.as_bytes()) {
                attr_arr.set_index(scope, i as u32, v);
            }
        }
        if let Some(ld) = get_istr(scope, attr_st, b"lineDash").and_then(as_arr) {
            let copy_ld = clone_line_dash_arr(scope, ld);
            attr_arr.set_index(scope, n_attrs as u32, copy_ld.into());
        }
        let attr_v: Local<v8::Value> = attr_arr.into();
        snap.set_index(scope, 8, attr_v);
        if let Some((attr_ver, _)) = attr_ver_info {
            set_istr(scope, st, b"attrSnap", attr_v);
            let _ = with_c2d_native_mut(c2d_id, |ns| ns.cached_attr_snap_ver = attr_ver);
        }
    } else {
        let null_v: Local<v8::Value> = v8::null(scope).into();
        snap.set_index(scope, 8, null_v);
        if let Some((attr_ver, _)) = attr_ver_info {
            set_istr(scope, st, b"attrSnap", null_v);
            let _ = with_c2d_native_mut(c2d_id, |ns| ns.cached_attr_snap_ver = attr_ver);
        }
    }
    let l = stack.length();
    stack.set_index(scope, l, snap.into());
}

pub(super) fn c2d_restore_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    c2d_id: u64,
) {
    let Some(stack) = get_istr(scope, st, b"stack").and_then(as_arr) else {
        return;
    };
    let len = stack.length();
    if len == 0 {
        return;
    }
    let Some(snap) = stack
        .get_index(scope, len - 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let new_len = v8::Integer::new_from_unsigned(scope, len - 1);
    set_istr(scope, stack.into(), b"length", new_len.into());
    let (attrs_unchanged, restored_native, fill_was_obj, stroke_was_obj) =
        with_c2d_native_mut(c2d_id, |ns| {
            let expected_depth = ns.mat_stack.len();
            if let Some(saved_m) = ns.mat_stack.pop() {
                ns.mat = saved_m;
            }
            if let Some(saved_clip) = ns.clip_stack.pop() {
                ns.clip = saved_clip;
            }
            if let Some(saved_dash) = ns.has_line_dash_stack.pop() {
                ns.has_line_dash = saved_dash;
            }
            let attrs_ok = ns
                .attr_ver_stack
                .pop()
                .is_some_and(|saved_ver| saved_ver == ns.attr_ver);
            match pop_restore_native_style_snap(c2d_id, ns, expected_depth) {
                Some((fo, so)) => (attrs_ok, true, fo, so),
                None => (attrs_ok, false, false, false),
            }
        })
        .unwrap_or((false, false, false, false));
    if restored_native {
        if fill_was_obj
            && let Some(v) = snap.get_index(scope, 0)
            && !v.is_undefined()
            && !get_istr(scope, this, b"fillStyle").is_some_and(|cur| cur.strict_equals(v))
        {
            set_istr(scope, this, b"fillStyle", v);
        }
        if stroke_was_obj
            && let Some(v) = snap.get_index(scope, 1)
            && !v.is_undefined()
            && !get_istr(scope, this, b"strokeStyle").is_some_and(|cur| cur.strict_equals(v))
        {
            set_istr(scope, this, b"strokeStyle", v);
        }
        for (i, prop) in SAVE_PROP_BYTES.iter().enumerate().skip(5) {
            if let Some(v) = snap.get_index(scope, i as u32)
                && !v.is_undefined()
                && !get_istr(scope, this, prop).is_some_and(|cur| cur.strict_equals(v))
            {
                set_istr(scope, this, prop, v);
            }
        }
    } else {
        for (i, prop) in SAVE_PROP_BYTES.iter().enumerate() {
            if let Some(v) = snap.get_index(scope, i as u32)
                && !v.is_undefined()
                && !get_istr(scope, this, prop).is_some_and(|cur| cur.strict_equals(v))
            {
                set_istr(scope, this, prop, v);
            }
        }
    }
    if let Some(fs) = snap.get_index(scope, 7) {
        let cur_fs = priv_get(scope, this, PRIV_C2D_FONT);
        let unchanged = if fs.is_null_or_undefined() {
            cur_fs.is_none_or(|c| c.is_null_or_undefined())
        } else {
            cur_fs.is_some_and(|c| c.strict_equals(fs))
        };
        if !unchanged {
            if fs.is_null_or_undefined() {
                let undef = v8::undefined(scope);
                priv_set(scope, this, PRIV_C2D_FONT, undef.into());
            } else {
                priv_set(scope, this, PRIV_C2D_FONT, fs);
            }
            c2d_invalidate_font(scope, this);
        }
    }
    if !attrs_unchanged && let Some(saved_attrs) = snap.get_index(scope, 8) {
        if saved_attrs.is_null_or_undefined() {
            if let Some(cur_st) = priv_get_obj(scope, this, PRIV_C2D_ATTR) {
                super::canvas_api::fill_state_defaults(scope, cur_st);
            }
            let _ = with_c2d_native_mut(c2d_id, |ns| {
                ns.attr_ver = ns.attr_ver.wrapping_add(1);
                ns.cached_attr_snap_ver = u64::MAX;
            });
        } else if let Ok(attr_arr) = Local::<v8::Array>::try_from(saved_attrs) {
            let target_st = match priv_get_obj(scope, this, PRIV_C2D_ATTR) {
                Some(o) => o,
                None => {
                    let o = v8::Object::new(scope);
                    priv_set(scope, this, PRIV_C2D_ATTR, o.into());
                    o
                }
            };
            let n_attrs = super::canvas_api::STATE_ATTRS.len();
            for (i, &attr) in super::canvas_api::STATE_ATTRS.iter().enumerate() {
                if let Some(v) = attr_arr.get_index(scope, i as u32)
                    && !v.is_undefined()
                {
                    set_istr(scope, target_st, attr.as_bytes(), v);
                }
            }
            if let Some(ld) = attr_arr
                .get_index(scope, n_attrs as u32)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let copy_ld = clone_line_dash_arr(scope, ld);
                set_istr(scope, target_st, b"lineDash", copy_ld.into());
            }
            set_istr(scope, st, b"attrSnap", saved_attrs);
            let _ = with_c2d_native_mut(c2d_id, |ns| {
                ns.attr_ver = ns.attr_ver.wrapping_add(1);
                ns.cached_attr_snap_ver = ns.attr_ver;
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Draw / State Fast API callbacks
// ---------------------------------------------------------------------------

unsafe extern "C" fn fast_c2d_fill_rect(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    rw: f64,
    rh: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if !x.is_finite() || !y.is_finite() || !rw.is_finite() || !rh.is_finite() {
            return;
        }
        if let Some(c2d_id) = c2d_id_fast(recv)
            && try_fast_fill_rect_native(c2d_id, x, y, rw, rh)
        {
            return;
        }
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let global = scope.get_current_context().global(scope);
        let Some(st) = c2d_state(scope, global, recv) else {
            return;
        };
        let c2d_id = c2d_id_of(scope, recv).unwrap_or(0);
        c2d_fill_rect_impl(scope, recv, st, c2d_id, x, y, rw, rh);
    });
}

unsafe extern "C" fn fast_c2d_clear_rect(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    rw: f64,
    rh: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if !x.is_finite() || !y.is_finite() || !rw.is_finite() || !rh.is_finite() {
            return;
        }
        if let Some(c2d_id) = c2d_id_fast(recv)
            && try_fast_clear_rect_native(c2d_id, x, y, rw, rh)
        {
            return;
        }
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let global = scope.get_current_context().global(scope);
        let Some(st) = c2d_state(scope, global, recv) else {
            return;
        };
        let c2d_id = c2d_id_of(scope, recv).unwrap_or(0);
        c2d_clear_rect_impl(scope, recv, st, c2d_id, x, y, rw, rh);
    });
}

#[inline]
fn exec_c2d_noarg_draw_op(
    recv: Local<v8::Object>,
    op: i32,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    let global = scope.get_current_context().global(scope);
    let Some(st) = c2d_state(scope, global, recv) else {
        return;
    };
    let c2d_id = c2d_id_of(scope, recv).unwrap_or(0);
    match op {
        19 => c2d_save_impl(scope, recv, st, c2d_id),
        20 => c2d_restore_impl(scope, recv, st, c2d_id),
        16 => c2d_clip_impl(scope, c2d_id, None, false),
        _ => {
            let (w, h, m) =
                with_c2d_native(c2d_id, |ns| (ns.w, ns.h, ns.mat)).unwrap_or_else(|| {
                    (
                        prop_i32(scope, st, "w").unwrap_or(300),
                        prop_i32(scope, st, "h").unwrap_or(150),
                        [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    )
                });
            match op {
                14 => c2d_fill_impl(scope, recv, st, c2d_id, w, h, m, None, false),
                15 => c2d_stroke_impl(scope, recv, st, c2d_id, w, h, m, None),
                _ => {}
            }
        }
    }
}

unsafe extern "C" fn fast_c2d_fill(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if let Some(c2d_id) = c2d_id_fast(recv)
            && try_fast_fill_native(c2d_id)
        {
            return;
        }
        exec_c2d_noarg_draw_op(recv, 14, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_stroke(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if let Some(c2d_id) = c2d_id_fast(recv)
            && try_fast_stroke_native(c2d_id)
        {
            return;
        }
        exec_c2d_noarg_draw_op(recv, 15, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_clip(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if let Some(c2d_id) = c2d_id_fast(recv) {
            let _ = with_c2d_native_mut(c2d_id, |ns| {
                if ns.p2d_deferred {
                    materialize_deferred_p2d_native(ns);
                }
                c2d_clip_native(ns, None, false);
            });
            return;
        }
        exec_c2d_noarg_draw_op(recv, 16, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_save(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        exec_c2d_noarg_draw_op(recv, 19, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_restore(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        exec_c2d_noarg_draw_op(recv, 20, unsafe { &*options });
    });
}

#[inline(never)]
fn fast_c2d_style_set_slow(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    idx: u32,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    set_hot_style_val(scope, recv, idx, val);
}

#[inline]
fn fast_c2d_paint_style_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    is_fill: bool,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    if let Some(id) = c2d_id_fast(recv)
        && let Ok(s) = Local::<v8::String>::try_from(val)
    {
        // SAFETY: `opts` belongs to the currently entered isolate on this thread.
        let isolate = unsafe { opts.isolate_unchecked() };
        let mut buf = [0u8; 64];
        if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf) {
            let _ = with_c2d_native_mut(id, |ns| set_native_paint_str(ns, is_fill, ascii));
            return;
        }
    }
    fast_c2d_style_set_slow(recv, val, if is_fill { 0 } else { 1 }, opts);
}

unsafe extern "C" fn fast_c2d_fill_style_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        fast_c2d_paint_style_set(recv, val, true, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_stroke_style_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        fast_c2d_paint_style_set(recv, val, false, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_global_alpha_set(
    recv: Local<v8::Object>,
    n: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if let Some(id) = c2d_id_fast(recv) {
            if n.is_finite() && (0.0..=1.0).contains(&n) {
                let _ = with_c2d_native_mut(id, |ns| ns.global_alpha = n);
            }
            return;
        }
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
        set_hot_style_val(scope, recv, 2, nv);
    });
}

unsafe extern "C" fn fast_c2d_line_width_set(
    recv: Local<v8::Object>,
    n: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if let Some(id) = c2d_id_fast(recv) {
            if n.is_finite() && n > 0.0 {
                let _ = with_c2d_native_mut(id, |ns| ns.line_width = n);
            }
            return;
        }
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
        set_hot_style_val(scope, recv, 3, nv);
    });
}

static INFO_1VAL: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

// ---------------------------------------------------------------------------
// Static CFunctionInfo / SyncCFunction descriptors (ALL Type::Void)
// ---------------------------------------------------------------------------

static INFO_0F64: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

static INFO_1F64: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

static INFO_2F64: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

static INFO_4F64: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

static INFO_5F64: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

static INFO_5F64_BOOL: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Bool.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

#[repr(transparent)]
struct SyncCFunctionPair([v8::fast_api::CFunction; 2]);
// SAFETY: `CFunction` holds immutable static code & metadata pointers.
unsafe impl Sync for SyncCFunctionPair {}

static FAST_C2D_ARC_OVERLOADS: SyncCFunctionPair = SyncCFunctionPair([
    v8::fast_api::CFunction::new(fast_c2d_arc as *const std::ffi::c_void, &INFO_5F64.0),
    v8::fast_api::CFunction::new(fast_c2d_arc6 as *const std::ffi::c_void, &INFO_5F64_BOOL.0),
]);

static INFO_6F64: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

pub(crate) static FAST_C2D_BEGIN_PATH: SyncCFunction =
    SyncCFunction::new(fast_c2d_begin_path as *const std::ffi::c_void, &INFO_0F64);
pub(crate) static FAST_C2D_CLOSE_PATH: SyncCFunction =
    SyncCFunction::new(fast_c2d_close_path as *const std::ffi::c_void, &INFO_0F64);
pub(crate) static FAST_C2D_MOVE_TO: SyncCFunction =
    SyncCFunction::new(fast_c2d_move_to as *const std::ffi::c_void, &INFO_2F64);
pub(crate) static FAST_C2D_LINE_TO: SyncCFunction =
    SyncCFunction::new(fast_c2d_line_to as *const std::ffi::c_void, &INFO_2F64);
pub(crate) static FAST_C2D_BEZIER_TO: SyncCFunction =
    SyncCFunction::new(fast_c2d_bezier_to as *const std::ffi::c_void, &INFO_6F64);
pub(crate) static FAST_C2D_QUAD_TO: SyncCFunction =
    SyncCFunction::new(fast_c2d_quad_to as *const std::ffi::c_void, &INFO_4F64);
pub(crate) static FAST_C2D_RECT: SyncCFunction =
    SyncCFunction::new(fast_c2d_rect as *const std::ffi::c_void, &INFO_4F64);
pub(crate) static FAST_C2D_TRANSLATE: SyncCFunction =
    SyncCFunction::new(fast_c2d_translate as *const std::ffi::c_void, &INFO_2F64);
pub(crate) static FAST_C2D_SCALE: SyncCFunction =
    SyncCFunction::new(fast_c2d_scale as *const std::ffi::c_void, &INFO_2F64);
pub(crate) static FAST_C2D_ROTATE: SyncCFunction =
    SyncCFunction::new(fast_c2d_rotate as *const std::ffi::c_void, &INFO_1F64);
pub(crate) static FAST_C2D_RESET_TRANSFORM: SyncCFunction = SyncCFunction::new(
    fast_c2d_reset_transform as *const std::ffi::c_void,
    &INFO_0F64,
);
pub(crate) static FAST_C2D_SET_TRANSFORM: SyncCFunction = SyncCFunction::new(
    fast_c2d_set_transform as *const std::ffi::c_void,
    &INFO_6F64,
);
pub(crate) static FAST_C2D_FILL_RECT: SyncCFunction =
    SyncCFunction::new(fast_c2d_fill_rect as *const std::ffi::c_void, &INFO_4F64);
pub(crate) static FAST_C2D_CLEAR_RECT: SyncCFunction =
    SyncCFunction::new(fast_c2d_clear_rect as *const std::ffi::c_void, &INFO_4F64);
pub(crate) static FAST_C2D_FILL: SyncCFunction =
    SyncCFunction::new(fast_c2d_fill as *const std::ffi::c_void, &INFO_0F64);
pub(crate) static FAST_C2D_STROKE: SyncCFunction =
    SyncCFunction::new(fast_c2d_stroke as *const std::ffi::c_void, &INFO_0F64);
pub(crate) static FAST_C2D_CLIP: SyncCFunction =
    SyncCFunction::new(fast_c2d_clip as *const std::ffi::c_void, &INFO_0F64);
pub(crate) static FAST_C2D_SAVE: SyncCFunction =
    SyncCFunction::new(fast_c2d_save as *const std::ffi::c_void, &INFO_0F64);
pub(crate) static FAST_C2D_RESTORE: SyncCFunction =
    SyncCFunction::new(fast_c2d_restore as *const std::ffi::c_void, &INFO_0F64);
pub(crate) static FAST_C2D_FILL_STYLE_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_fill_style_set as *const std::ffi::c_void,
    &INFO_1VAL,
);
pub(crate) static FAST_C2D_STROKE_STYLE_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_stroke_style_set as *const std::ffi::c_void,
    &INFO_1VAL,
);
pub(crate) static FAST_C2D_GLOBAL_ALPHA_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_global_alpha_set as *const std::ffi::c_void,
    &INFO_1F64,
);
pub(crate) static FAST_C2D_LINE_WIDTH_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_line_width_set as *const std::ffi::c_void,
    &INFO_1F64,
);

#[inline]
pub(super) fn hot_style_set_fast_cfunc(idx: usize) -> Option<&'static SyncCFunction> {
    match idx {
        0 => Some(&FAST_C2D_FILL_STYLE_SET),
        1 => Some(&FAST_C2D_STROKE_STYLE_SET),
        2 => Some(&FAST_C2D_GLOBAL_ALPHA_SET),
        3 => Some(&FAST_C2D_LINE_WIDTH_SET),
        _ => None,
    }
}

#[inline]
pub(super) fn draw_fast_cfunc(op: i32) -> Option<&'static SyncCFunction> {
    match op {
        0 => Some(&FAST_C2D_FILL_RECT),
        1 => Some(&FAST_C2D_CLEAR_RECT),
        7 => Some(&FAST_C2D_TRANSLATE),
        8 => Some(&FAST_C2D_SCALE),
        9 => Some(&FAST_C2D_ROTATE),
        11 => Some(&FAST_C2D_SET_TRANSFORM),
        12 => Some(&FAST_C2D_RESET_TRANSFORM),
        14 => Some(&FAST_C2D_FILL),
        15 => Some(&FAST_C2D_STROKE),
        16 => Some(&FAST_C2D_CLIP),
        19 => Some(&FAST_C2D_SAVE),
        20 => Some(&FAST_C2D_RESTORE),
        _ => None,
    }
}

#[inline]
pub(super) fn path_fast_cfuncs(op: i32) -> Option<&'static [v8::fast_api::CFunction]> {
    match op {
        0 => Some(FAST_C2D_BEGIN_PATH.as_slice()),
        1 => Some(FAST_C2D_MOVE_TO.as_slice()),
        2 => Some(FAST_C2D_LINE_TO.as_slice()),
        3 => Some(FAST_C2D_CLOSE_PATH.as_slice()),
        4 => Some(FAST_C2D_BEZIER_TO.as_slice()),
        5 => Some(FAST_C2D_QUAD_TO.as_slice()),
        6 => Some(&FAST_C2D_ARC_OVERLOADS.0),
        9 => Some(FAST_C2D_RECT.as_slice()),
        _ => None,
    }
}

pub(crate) fn push_canvas2d_fast_api_refs(refs: &mut Vec<RawCb>) {
    for cf in [
        &FAST_C2D_BEGIN_PATH,
        &FAST_C2D_CLOSE_PATH,
        &FAST_C2D_MOVE_TO,
        &FAST_C2D_LINE_TO,
        &FAST_C2D_BEZIER_TO,
        &FAST_C2D_QUAD_TO,
        &FAST_C2D_RECT,
        &FAST_C2D_TRANSLATE,
        &FAST_C2D_SCALE,
        &FAST_C2D_ROTATE,
        &FAST_C2D_SET_TRANSFORM,
        &FAST_C2D_RESET_TRANSFORM,
        &FAST_C2D_FILL_RECT,
        &FAST_C2D_CLEAR_RECT,
        &FAST_C2D_FILL,
        &FAST_C2D_STROKE,
        &FAST_C2D_CLIP,
        &FAST_C2D_SAVE,
        &FAST_C2D_RESTORE,
        &FAST_C2D_FILL_STYLE_SET,
        &FAST_C2D_STROKE_STYLE_SET,
        &FAST_C2D_GLOBAL_ALPHA_SET,
        &FAST_C2D_LINE_WIDTH_SET,
    ] {
        push_fast_cfunc_refs(refs, cf);
    }
    for cfunc in &FAST_C2D_ARC_OVERLOADS.0 {
        // SAFETY: Identical to `push_fast_cfunc_refs`: registers `&CFunction`,
        // `address()`, and `type_info()` for each overload in the static pair.
        unsafe {
            refs.push(
                std::mem::transmute::<*const v8::fast_api::CFunction, RawCb>(
                    cfunc as *const v8::fast_api::CFunction,
                ),
            );
            refs.push(std::mem::transmute::<*const std::ffi::c_void, RawCb>(
                cfunc.address(),
            ));
            refs.push(std::mem::transmute::<
                *const v8::fast_api::CFunctionInfo,
                RawCb,
            >(
                cfunc.type_info() as *const v8::fast_api::CFunctionInfo
            ));
        }
    }
}
