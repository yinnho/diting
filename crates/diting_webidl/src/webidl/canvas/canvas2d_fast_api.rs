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

use super::canvas_api::{
    COMPOSITE_OPS, LINE_CAP_VALS, LINE_JOIN_VALS, TEXT_ALIGN_VALS, TEXT_BASELINE_VALS,
    set_hot_style_val,
};
pub(super) use super::canvas2d_circle::blend::{
    c2d_restore_impl, c2d_save_impl, try_fast_restore_native, try_fast_save_native,
};
use super::canvas2d_circle::{
    fill_native_path_into, stroke_native_path_into, stroke_subs_ref, try_fast_clear_rect_native,
    try_fast_fill_native, try_fast_fill_native_rule, try_fast_fill_rect_native,
    try_fast_stroke_native,
};
use super::canvas2d_clip::{
    C2dClip, c2d_clip_native, clear_polys_clipped, clear_rect_device_clipped, fill_polys_clipped,
    fill_rect_device_clipped, fill_subs_clipped,
};
use super::canvas2d_gpu::{
    ensure_cpu_synced, materialize_deferred_p2d_native, try_gpu_clear_rect, try_gpu_fill_fast_path,
    try_gpu_fill_rect,
};
use super::canvas2d_raster::{
    BlendStyle, c2d_ab_of, c2d_id_fast, c2d_id_of, c2d_state, extract_subs, js_round,
    mark_c2d_dirty_native, mul_mat, parse_color_cached_fill, parse_color_cached_stroke,
    set_c2d_paint_str_by_id, tp_pt, with_c2d_native, with_c2d_native_mut,
};
use super::path2d::C2dPathCmd;
use crate::webidl::core::convert::throw_dom_exception;
use crate::webidl::core::v8_util::{istr, prop_i32};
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

#[cfg(test)]
pub(super) static C2D_PATH_FAST_HITS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
pub(super) static C2D_DRAW_FAST_HITS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[inline]
pub(super) fn exec_fast_path_cmd(
    recv: Local<v8::Object>,
    cmd: C2dPathCmd,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    C2D_PATH_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
pub(super) fn exec_fast_mat(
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
        let iface = super::canvas2d_path_fast::fast_c2d_iface_name(scope, opts);
        throw_dom_exception(
            scope,
            &format!("Failed to execute 'arc' on '{iface}': The radius provided is negative."),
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
    ccw_val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        let ccw = super::canvas2d_path_fast::fast_v8_bool(ccw_val, opts);
        fast_c2d_arc_inner(recv, x, y, r, s, e, ccw, opts);
    });
}

unsafe extern "C" fn fast_c2d_translate(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
    #[cfg(test)]
    C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
    #[cfg(test)]
    C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
    #[cfg(test)]
    C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        exec_fast_mat(recv, None, unsafe { &*options });
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn fast_c2d_set_transform(
    recv: Local<v8::Object>,
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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

// `c2d_save_impl` / `c2d_restore_impl` live in `canvas2d_blend.rs` (re-exported above).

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
    #[cfg(test)]
    C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
    #[cfg(test)]
    C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
pub(super) fn exec_c2d_noarg_draw_op(
    recv: Local<v8::Object>,
    op: i32,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    if (op == 19 || op == 20)
        && let Some(c2d_id) = c2d_id_fast(recv)
        && let Some(raw) = recv.get_internal_field(scope, 1)
        && let Ok(val) = Local::<v8::Value>::try_from(raw)
        && let Ok(st) = Local::<v8::Object>::try_from(val)
    {
        if op == 19 {
            c2d_save_impl(scope, recv, st, c2d_id);
        } else {
            c2d_restore_impl(scope, recv, st, c2d_id);
        }
        return;
    }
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

pub(super) unsafe extern "C" fn fast_c2d_fill(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
    #[cfg(test)]
    C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if let Some(c2d_id) = c2d_id_fast(recv)
            && try_fast_stroke_native(c2d_id)
        {
            return;
        }
        exec_c2d_noarg_draw_op(recv, 15, unsafe { &*options });
    });
}

pub(super) unsafe extern "C" fn fast_c2d_clip(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
    #[cfg(test)]
    C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if let Some(c2d_id) = c2d_id_fast(recv)
            && try_fast_save_native(c2d_id)
        {
            return;
        }
        exec_c2d_noarg_draw_op(recv, 19, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_restore(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if let Some(c2d_id) = c2d_id_fast(recv)
            && let Some((fill_ch, stroke_ch)) = try_fast_restore_native(c2d_id)
        {
            if fill_ch || stroke_ch {
                let opts = unsafe { &*options };
                v8::callback_scope!(unsafe scope, opts);
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                if fill_ch {
                    recv.set_internal_field(3, undef.into());
                }
                if stroke_ch {
                    recv.set_internal_field(4, undef.into());
                }
            }
            return;
        }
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
            if set_c2d_paint_str_by_id(id, is_fill, ascii) {
                recv.set_internal_field(if is_fill { 3 } else { 4 }, val.into());
            }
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

#[inline]
fn fast_c2d_enum_style_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    idx: u32,
    allowed: &'static [&'static str],
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    if let Some(id) = c2d_id_fast(recv)
        && let Ok(s) = Local::<v8::String>::try_from(val)
    {
        // SAFETY: `opts` belongs to the currently entered isolate on this thread.
        let isolate = unsafe { opts.isolate_unchecked() };
        let mut buf = [0u8; 32];
        if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf) {
            if let Some(matched) = allowed.iter().copied().find(|&op| op == ascii) {
                let _ = with_c2d_native_mut(id, |ns| match idx {
                    4 => {
                        ns.global_composite_op = matched;
                        ns.global_composite_default = matched == "source-over";
                    }
                    5 => ns.text_align = matched,
                    6 => ns.text_baseline = matched,
                    7 => ns.line_cap = matched,
                    _ => ns.line_join = matched,
                });
            }
            return;
        }
    }
    fast_c2d_style_set_slow(recv, val, idx, opts);
}

unsafe extern "C" fn fast_c2d_global_comp_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        fast_c2d_enum_style_set(recv, val, 4, COMPOSITE_OPS, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_text_align_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        fast_c2d_enum_style_set(recv, val, 5, TEXT_ALIGN_VALS, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_text_baseline_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        fast_c2d_enum_style_set(recv, val, 6, TEXT_BASELINE_VALS, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_line_cap_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        fast_c2d_enum_style_set(recv, val, 7, LINE_CAP_VALS, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_line_join_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        fast_c2d_enum_style_set(recv, val, 8, LINE_JOIN_VALS, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_font_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        if let Some(id) = c2d_id_fast(recv)
            && let Ok(s) = Local::<v8::String>::try_from(val)
        {
            // SAFETY: `opts` belongs to the currently entered isolate on this thread.
            let isolate = unsafe { opts.isolate_unchecked() };
            let mut buf = [0u8; 64];
            if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf)
                && super::canvas2d_raster::try_fast_set_font_from_lru(id, ascii)
            {
                return;
            }
        }
        v8::callback_scope!(unsafe scope, opts);
        let global = scope.get_current_context().global(scope);
        super::canvas2d_elem::set_c2d_font_val(scope, global, recv, val);
    });
}

unsafe extern "C" fn fast_c2d_fill_text(
    recv: Local<v8::Object>,
    text: Local<v8::Value>,
    x: f64,
    y: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let opts = unsafe { &*options };
        if let Some(c2d_id) = c2d_id_fast(recv)
            && let Ok(s) = Local::<v8::String>::try_from(text)
        {
            // SAFETY: `opts` belongs to the currently entered isolate on this thread.
            let isolate = unsafe { opts.isolate_unchecked() };
            let mut buf = [0u8; 128];
            if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf)
                && super::canvas2d_text::try_fast_fill_text_native(c2d_id, ascii, x, y)
            {
                return;
            }
        }
        v8::callback_scope!(unsafe scope, opts);
        super::canvas2d_text::fill_text_core(scope, recv, text, x, y);
    });
}

pub(super) static INFO_1VAL: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Void.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

static INFO_1VAL_2F64: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

// ---------------------------------------------------------------------------
// Static CFunctionInfo / SyncCFunction descriptors (ALL Type::Void)
// ---------------------------------------------------------------------------

pub(super) static INFO_0F64: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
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

static INFO_5F64_VAL: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::V8Value.as_info(),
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
    v8::fast_api::CFunction::new(fast_c2d_arc6 as *const std::ffi::c_void, &INFO_5F64_VAL.0),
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
pub(crate) static FAST_C2D_GLOBAL_COMP_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_global_comp_set as *const std::ffi::c_void,
    &INFO_1VAL,
);
pub(crate) static FAST_C2D_TEXT_ALIGN_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_text_align_set as *const std::ffi::c_void,
    &INFO_1VAL,
);
pub(crate) static FAST_C2D_TEXT_BASELINE_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_text_baseline_set as *const std::ffi::c_void,
    &INFO_1VAL,
);
pub(crate) static FAST_C2D_LINE_CAP_SET: SyncCFunction =
    SyncCFunction::new(fast_c2d_line_cap_set as *const std::ffi::c_void, &INFO_1VAL);
pub(crate) static FAST_C2D_LINE_JOIN_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_line_join_set as *const std::ffi::c_void,
    &INFO_1VAL,
);
pub(crate) static FAST_C2D_FONT_SET: SyncCFunction =
    SyncCFunction::new(fast_c2d_font_set as *const std::ffi::c_void, &INFO_1VAL);
pub(crate) static FAST_C2D_FILL_TEXT: SyncCFunction = SyncCFunction::new(
    fast_c2d_fill_text as *const std::ffi::c_void,
    &INFO_1VAL_2F64,
);

#[inline]
pub(super) fn hot_style_set_fast_cfunc(idx: usize) -> Option<&'static SyncCFunction> {
    match idx {
        0 => Some(&FAST_C2D_FILL_STYLE_SET),
        1 => Some(&FAST_C2D_STROKE_STYLE_SET),
        2 => Some(&FAST_C2D_GLOBAL_ALPHA_SET),
        3 => Some(&FAST_C2D_LINE_WIDTH_SET),
        4 => Some(&FAST_C2D_GLOBAL_COMP_SET),
        5 => Some(&FAST_C2D_TEXT_ALIGN_SET),
        6 => Some(&FAST_C2D_TEXT_BASELINE_SET),
        7 => Some(&FAST_C2D_LINE_CAP_SET),
        8 => Some(&FAST_C2D_LINE_JOIN_SET),
        _ => None,
    }
}

#[inline]
pub(super) fn draw_fast_cfuncs(op: i32) -> Option<&'static [v8::fast_api::CFunction]> {
    match op {
        0 => Some(FAST_C2D_FILL_RECT.as_slice()),
        1 => Some(FAST_C2D_CLEAR_RECT.as_slice()),
        2 => Some(super::canvas2d_path_fast::FAST_C2D_STROKE_RECT.as_slice()),
        7 => Some(FAST_C2D_TRANSLATE.as_slice()),
        8 => Some(FAST_C2D_SCALE.as_slice()),
        9 => Some(FAST_C2D_ROTATE.as_slice()),
        10 => Some(super::canvas2d_path_fast::FAST_C2D_TRANSFORM.as_slice()),
        11 => Some(&super::canvas2d_path_fast::FAST_C2D_SET_TRANSFORM_OVERLOADS.0),
        12 => Some(FAST_C2D_RESET_TRANSFORM.as_slice()),
        14 => Some(&super::canvas2d_path_fast::FAST_C2D_FILL_OVERLOADS.0),
        15 => Some(FAST_C2D_STROKE.as_slice()),
        16 => Some(&super::canvas2d_path_fast::FAST_C2D_CLIP_OVERLOADS.0),
        19 => Some(FAST_C2D_SAVE.as_slice()),
        20 => Some(FAST_C2D_RESTORE.as_slice()),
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
        7 => Some(super::canvas2d_path_fast::FAST_C2D_ARC_TO.as_slice()),
        8 => Some(&super::canvas2d_path_fast::FAST_C2D_ELLIPSE_OVERLOADS.0),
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
        &FAST_C2D_GLOBAL_COMP_SET,
        &FAST_C2D_TEXT_ALIGN_SET,
        &FAST_C2D_TEXT_BASELINE_SET,
        &FAST_C2D_LINE_CAP_SET,
        &FAST_C2D_LINE_JOIN_SET,
        &FAST_C2D_FONT_SET,
        &FAST_C2D_FILL_TEXT,
    ] {
        push_fast_cfunc_refs(refs, cf);
    }
    for cfunc in [
        &FAST_C2D_ARC_OVERLOADS.0[0],
        &FAST_C2D_ARC_OVERLOADS.0[1],
        crate::webidl::dom::treewalker_api::tw_current_set_cfunc(),
    ] {
        // SAFETY: Identical to `push_fast_cfunc_refs`: registers `&CFunction`,
        // `address()`, and `type_info()` for each static CFunction.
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
    super::canvas2d_path_fast::push_wave15b_fast_api_refs(refs);
}

#[cfg(test)]
mod tests {
    #[test]
    fn v8_turbofan_wave13_canvas2d_fast_apis_text_metrics_and_bad_receivers() {
        use crate::webidl::canvas::canvas_api::install_canvas_api;
        use crate::webidl::canvas::canvas_font::install_canvas_font;
        use crate::webidl::canvas::canvas2d_elem::install_canvas2d;
        use crate::webidl::core::v8_util::priv_get_fn;
        use diting_runtime::vm::Vm;

        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            install_canvas_font(scope, global);
            install_canvas2d(scope, global);
            install_canvas_api(scope, global);
            let get_ctx = priv_get_fn(scope, global, b"diting#g:canvasGetContext")
                .expect("canvasGetContext installed");
            let canvas = v8::Object::new(scope);
            let wk = v8::String::new(scope, "width").unwrap();
            let hk = v8::String::new(scope, "height").unwrap();
            let _ = canvas.set(scope, wk.into(), v8::Integer::new(scope, 128).into());
            let _ = canvas.set(scope, hk.into(), v8::Integer::new(scope, 64).into());
            let mode = v8::String::new(scope, "2d").unwrap();
            let ctx = get_ctx.call(scope, canvas.into(), &[mode.into()]).unwrap();
            let ck = v8::String::new(scope, "__ctx").unwrap();
            let _ = global.set(scope, ck.into(), ctx);

            let src = v8::String::new(
                scope,
                r#"
                (() => {
                    let opCalls = 0;
                    globalThis._OPS = {
                        op_canvas_text(txt, fs, b, m, rgba) {
                            opCalls++;
                            const w = 12, h = 8;
                            const data = new Uint8Array(w * h * 4);
                            for (let i = 0; i < w * h; i++) {
                                data[i * 4] = rgba[0];
                                data[i * 4 + 1] = rgba[1];
                                data[i * 4 + 2] = rgba[2];
                                data[i * 4 + 3] = 200;
                            }
                            return { width: w, height: h, baseline: 6, data };
                        },
                    };
                    const c = __ctx;
                    function hotLoop(n) {
                        for (let i = 0; i < n; i++) {
                            c.save();
                            c.lineJoin = (i & 1) ? 'round' : 'miter';
                            c.lineCap = (i & 1) ? 'square' : 'butt';
                            c.textAlign = (i & 1) ? 'center' : 'left';
                            c.textBaseline = (i & 1) ? 'middle' : 'top';
                            c.globalCompositeOperation = 'source-over';
                            c.font = (i & 1) ? '12px sans-serif' : '10px sans-serif';
                            c.fillStyle = '#336699';
                            c.fillText('123', 10, 20);
                            c.restore();
                        }
                    }
                    // Exceed TurboFan tier-up threshold (15,000 iterations).
                    hotLoop(15000);
                    if (opCalls !== 2) throw new Error('expected 2 cached glyph tile fills, got ' + opCalls);

                    // Verify save/restore restored defaults cleanly.
                    if (c.lineJoin !== 'miter') throw new Error('lineJoin=' + c.lineJoin);
                    if (c.lineCap !== 'butt') throw new Error('lineCap=' + c.lineCap);
                    if (c.textAlign !== 'start') throw new Error('textAlign=' + c.textAlign);
                    if (c.textBaseline !== 'alphabetic') throw new Error('textBaseline=' + c.textBaseline);
                    if (c.font !== '10px sans-serif') throw new Error('font=' + c.font);

                    // Verify non-default font persists across save/restore and invalid values ignored.
                    c.font = 'bold 16px sans-serif';
                    c.lineJoin = 'bevel';
                    c.save();
                    c.font = '20px monospace';
                    c.lineJoin = 'round';
                    c.font = 'not-a-valid-font';
                    if (c.font !== '20px monospace') throw new Error('invalid font mutated: ' + c.font);
                    c.restore();
                    if (c.font !== 'bold 16px sans-serif') throw new Error('restored font=' + c.font);
                    if (c.lineJoin !== 'bevel') throw new Error('restored lineJoin=' + c.lineJoin);

                    // Verify fillText rendered non-zero pixels.
                    const img = c.getImageData(0, 0, 40, 32);
                    let lit = 0;
                    for (let i = 3; i < img.data.length; i += 4) if (img.data[i] > 0) lit++;
                    if (lit === 0) throw new Error('fillText drew 0 pixels');

                    // Verify packed TextMetrics getters & bad-receiver throw.
                    c.font = '14px sans-serif';
                    c.textAlign = 'center';
                    c.textBaseline = 'middle';
                    const tm = c.measureText('Hello');
                    if (!(tm.width > 0)) throw new Error('tm.width=' + tm.width);
                    for (const k of [
                        'actualBoundingBoxLeft', 'actualBoundingBoxRight',
                        'actualBoundingBoxAscent', 'actualBoundingBoxDescent',
                        'fontBoundingBoxAscent', 'fontBoundingBoxDescent',
                        'alphabeticBaseline', 'hangingBaseline', 'ideographicBaseline',
                    ]) {
                        if (typeof tm[k] !== 'number' || Number.isNaN(tm[k])) {
                            throw new Error('tm.' + k + '=' + tm[k]);
                        }
                    }
                    let tmBadThrew = false;
                    try {
                        Object.getOwnPropertyDescriptor(Object.getPrototypeOf(tm), 'width').get.call({});
                    } catch (e) { tmBadThrew = e instanceof TypeError; }
                    if (!tmBadThrew) throw new Error('TextMetrics bad receiver did not throw TypeError');

                    // Verify bad-receiver safety on every newly added Fast API setter/method after tier-up.
                    const proto = Object.getPrototypeOf(c);
                    for (const prop of ['lineJoin', 'lineCap', 'textAlign', 'textBaseline', 'globalCompositeOperation', 'font']) {
                        const set = Object.getOwnPropertyDescriptor(proto, prop).set;
                        let threw = false;
                        try { set.call({}, 'round'); } catch (e) { threw = e instanceof TypeError; }
                        if (!threw) throw new Error(prop + ' bad receiver did not throw');
                    }
                    let ftThrew = false;
                    try { proto.fillText.call({}, 'x', 0, 0); } catch (e) { ftThrew = e instanceof TypeError; }
                    if (!ftThrew) throw new Error('fillText bad receiver did not throw');
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
            let out = v8::Script::compile(scope, src, None)
                .unwrap()
                .run(scope)
                .unwrap()
                .to_rust_string_lossy(scope);
            assert_eq!(out, "ok");
        });
    }

    #[test]
    fn v8_turbofan_wave15b_multi_canvas_monomorphic_path_fast_apis() {
        use crate::webidl::canvas::canvas_api::install_canvas_api;
        use crate::webidl::canvas::canvas_font::install_canvas_font;
        use crate::webidl::canvas::canvas2d_elem::install_canvas2d;
        use crate::webidl::core::v8_util::priv_get_fn;
        use diting_runtime::vm::Vm;

        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            install_canvas_font(scope, global);
            install_canvas2d(scope, global);
            install_canvas_api(scope, global);
            let get_ctx = priv_get_fn(scope, global, b"diting#g:canvasGetContext")
                .expect("canvasGetContext installed");
            let ctxs = v8::Array::new(scope, 10);
            let mode = v8::String::new(scope, "2d").unwrap();
            let wk = v8::String::new(scope, "width").unwrap();
            let hk = v8::String::new(scope, "height").unwrap();
            for i in 0..10u32 {
                let canvas = v8::Object::new(scope);
                let _ = canvas.set(scope, wk.into(), v8::Integer::new(scope, 64).into());
                let _ = canvas.set(scope, hk.into(), v8::Integer::new(scope, 64).into());
                let ctx = get_ctx.call(scope, canvas.into(), &[mode.into()]).unwrap();
                ctxs.set_index(scope, i, ctx);
            }
            let ck = v8::String::new(scope, "__ctxs").unwrap();
            let _ = global.set(scope, ck.into(), ctxs.into());

            super::C2D_PATH_FAST_HITS.store(0, std::sync::atomic::Ordering::Relaxed);
            let t0 = std::time::Instant::now();
            let src = v8::String::new(
                scope,
                r#"
                (() => {
                    if (typeof globalThis.DOMException !== 'function') {
                        globalThis.DOMException = class DOMException extends Error {
                            constructor(msg, name) {
                                super(msg);
                                this.name = name || 'Error';
                            }
                        };
                    }
                    function drawAll(ctxs, iters) {
                        for (let i = 0; i < iters; i++) {
                            const c = ctxs[i % ctxs.length];
                            c.beginPath();
                            c.moveTo(2, 2);
                            c.lineTo(20, 4);
                            c.quadraticCurveTo(25, 15, 20, 25);
                            c.bezierCurveTo(15, 30, 10, 30, 4, 25);
                            c.rect(5, 5, 10, 10);
                            c.arc(32, 32, 8, 0, 6.2831853);
                            c.arc(40, 40, 6, 0, 3.1415926, true);
                            c.arcTo(50, 10, 50, 30, 5);
                            c.ellipse(20, 45, 8, 4, 0, 0, 6.2831853);
                            c.ellipse(45, 45, 6, 3, 0, 0, 3.1415926, false);
                            c.closePath();
                        }
                    }
                    // Exceed TurboFan tier-up across 10 distinct canvas contexts (verifies monomorphic Map).
                    drawAll(__ctxs, 12000);

                    const c = __ctxs[0];
                    // Non-finite args must be silent no-ops.
                    c.beginPath();
                    c.moveTo(NaN, 1);
                    c.lineTo(Infinity, 2);
                    c.rect(0, 0, NaN, 5);
                    c.arc(10, 10, NaN, 0, 6.28);
                    c.arcTo(10, 10, 20, 20, Infinity);
                    c.ellipse(10, 10, NaN, 5, 0, 0, 6.28);
                    c.transform(NaN, 0, 0, 1, 0, 0);
                    c.strokeRect(0, 0, NaN, 10);

                    // Negative radii must throw IndexSizeError DOMException (slow path + TurboFan Fast API).
                    function hotArc(ctx, r) { ctx.arc(10, 10, r, 0, 6.28); }
                    function hotArcTo(ctx, r) { ctx.arcTo(10, 10, 20, 20, r); }
                    function hotEllipse(ctx, rx) { ctx.ellipse(10, 10, rx, 5, 0, 0, 6.28); }
                    for (let i = 0; i < 6000; i++) {
                        hotArc(c, 5);
                        hotArcTo(c, 5);
                        hotEllipse(c, 5);
                    }
                    for (const [label, fn] of [
                        ['arc5', () => c.arc(10, 10, -1, 0, 6.28)],
                        ['arc6', () => c.arc(10, 10, -2, 0, 6.28, true)],
                        ['arcTo', () => c.arcTo(10, 10, 20, 20, -1)],
                        ['ellipse7', () => c.ellipse(10, 10, -1, 5, 0, 0, 6.28)],
                        ['ellipse8', () => c.ellipse(10, 10, 5, -1, 0, 0, 6.28, false)],
                        ['hotArc', () => hotArc(c, -1)],
                        ['hotArcTo', () => hotArcTo(c, -1)],
                        ['hotEllipse', () => hotEllipse(c, -1)],
                    ]) {
                        let ok = false;
                        try { fn(); } catch (e) { ok = e && e.name === 'IndexSizeError'; }
                        if (!ok) throw new Error(label + ' did not throw IndexSizeError');
                    }

                    // Verify roundRect direct native path + strokeRect + transform draw pixels.
                    c.beginPath();
                    c.roundRect(4, 4, 24, 24, 4);
                    c.fillStyle = '#ff0000';
                    c.fill();
                    c.strokeStyle = '#00ff00';
                    c.strokeRect(34, 4, 16, 16);
                    c.transform(1, 0, 0, 1, 2, 3);
                    const t = c.getTransform();
                    if (t.e !== 2 || t.f !== 3) throw new Error('transform mismatch: ' + t.e + ',' + t.f);
                    const img = c.getImageData(0, 0, 64, 64);
                    let red = 0, green = 0;
                    for (let i = 0; i < img.data.length; i += 4) {
                        if (img.data[i] > 200 && img.data[i + 3] > 0) red++;
                        if (img.data[i + 1] > 200 && img.data[i + 3] > 0) green++;
                    }
                    if (red === 0 || green === 0) throw new Error('missing pixels red=' + red + ' green=' + green);
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
            let out = v8::Script::compile(scope, src, None)
                .unwrap()
                .run(scope)
                .unwrap()
                .to_rust_string_lossy(scope);
            let elapsed = t0.elapsed();
            let hits = super::C2D_PATH_FAST_HITS.load(std::sync::atomic::Ordering::Relaxed);
            assert_eq!(out, "ok");
            assert!(
                hits > 50_000,
                "expected TurboFan Fast API hits across 10 canvases > 50,000, got {hits} ({elapsed:?})"
            );
            eprintln!("wave15b_canvas2d_10ctx_12k: hits={hits}, elapsed={elapsed:?}");
        });
    }
}
