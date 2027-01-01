//! Extra V8 158 `Type::Void` Fast API callbacks for Canvas2D path/draw ops
//! (`arcTo`, `ellipse` 7/8-arg, `strokeRect`, `transform`) plus external-ref
//! registration helper so `canvas2d_fast_api.rs` stays under the 1,500-line cap.

use v8::Local;

use super::canvas_api::{
    COMPOSITE_OPS, HOT_STYLE_ATTRS, LINE_CAP_VALS, LINE_JOIN_VALS, TEXT_ALIGN_VALS,
    TEXT_BASELINE_VALS,
};
use super::canvas2d_circle::{
    try_fast_clear_rect_native, try_fast_fill_native, try_fast_fill_native_rule,
    try_fast_fill_rect_native, try_fast_stroke_native, try_fast_stroke_rect_native,
};
use super::canvas2d_clip::{C2dClip, c2d_clip_native};
use super::canvas2d_fast_api::{
    INFO_0F64, INFO_1VAL, INFO_1VAL_2F64, c2d_clip_impl, c2d_fill_impl, c2d_stroke_impl,
    exec_fast_mat, exec_fast_path_cmd, fast_c2d_clip, fast_c2d_fill, fast_c2d_fill_text,
    fast_c2d_set_transform, fast_c2d_stroke, read_color_prop_cached, read_f64_istr,
};
use super::canvas2d_gpu::{
    ensure_cpu_synced, materialize_deferred_p2d_native, try_gpu_stroke_rect,
};
use super::canvas2d_raster::{
    BlendStyle, c2d_ab_of, c2d_id_fast, c2d_id_of, c2d_state, js_round, mark_c2d_dirty_native,
    mul_mat, set_c2d_paint_str_by_id, stamp_seg, tp_pt, with_c2d_native, with_c2d_native_mut,
};
use super::path2d::{C2dPathCmd, is_path2d_like};
use crate::webidl::core::convert::throw_dom_exception;
use crate::webidl::core::v8_util::prop_i32;
use crate::webidl::finalize::finalize_window::{
    RawCb, SyncCFunction, SyncCFunctionInfo, push_fast_cfunc_refs,
};

#[inline]
pub(super) fn fast_c2d_iface_name(
    scope: &mut v8::PinScope<'_, '_>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> &'static str {
    if opts.data.int32_value(scope).unwrap_or(0) & 32 != 0 {
        "OffscreenCanvasRenderingContext2D"
    } else {
        "CanvasRenderingContext2D"
    }
}

unsafe extern "C" fn fast_c2d_arc_to(
    recv: Local<v8::Object>,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    r: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if !(x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite() && r.is_finite())
        {
            return;
        }
        let opts = unsafe { &*options };
        if r < 0.0 {
            v8::callback_scope!(unsafe scope, opts);
            let iface = fast_c2d_iface_name(scope, opts);
            throw_dom_exception(
                scope,
                &format!(
                    "Failed to execute 'arcTo' on '{iface}': The radius provided is negative."
                ),
                "IndexSizeError",
            );
            return;
        }
        exec_fast_path_cmd(recv, C2dPathCmd::ArcTo(x1, y1, x2, y2, r), opts);
    });
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn fast_c2d_ellipse_inner(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    rx: f64,
    ry: f64,
    rot: f64,
    s: f64,
    e: f64,
    ccw: bool,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    if !(x.is_finite()
        && y.is_finite()
        && rx.is_finite()
        && ry.is_finite()
        && rot.is_finite()
        && s.is_finite()
        && e.is_finite())
    {
        return;
    }
    if rx < 0.0 || ry < 0.0 {
        v8::callback_scope!(unsafe scope, opts);
        let iface = fast_c2d_iface_name(scope, opts);
        throw_dom_exception(
            scope,
            &format!("Failed to execute 'ellipse' on '{iface}': The radius provided is negative."),
            "IndexSizeError",
        );
        return;
    }
    exec_fast_path_cmd(
        recv,
        C2dPathCmd::Ellipse(x, y, rx, ry, rot, s, e, ccw),
        opts,
    );
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn fast_c2d_ellipse(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    rx: f64,
    ry: f64,
    rot: f64,
    s: f64,
    e: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        fast_c2d_ellipse_inner(recv, x, y, rx, ry, rot, s, e, false, unsafe { &*options });
    });
}

/// Zero-`CallbackScope` JS boolean coercion for `undefined`/`false`/`null`/`true`
/// optional Fast API parameters (e.g. `arc(..., ccw)` / `ellipse(..., ccw)`).
#[inline(always)]
pub(super) fn fast_v8_bool(
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> bool {
    if val.is_undefined() || val.is_false() || val.is_null() {
        return false;
    }
    if val.is_true() {
        return true;
    }
    v8::callback_scope!(unsafe scope, opts);
    val.boolean_value(scope)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn fast_c2d_ellipse8(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    rx: f64,
    ry: f64,
    rot: f64,
    s: f64,
    e: f64,
    ccw_val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        let ccw = fast_v8_bool(ccw_val, opts);
        fast_c2d_ellipse_inner(recv, x, y, rx, ry, rot, s, e, ccw, opts);
    });
}

unsafe extern "C" fn fast_c2d_set_transform0(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    super::canvas2d_fast_api::C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        exec_fast_mat(recv, None, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_fill1(
    recv: Local<v8::Object>,
    arg0: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    super::canvas2d_fast_api::C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        if let Some(c2d_id) = c2d_id_fast(recv) {
            if arg0.is_undefined() {
                if try_fast_fill_native(c2d_id) {
                    return;
                }
            } else if let Ok(s) = Local::<v8::String>::try_from(arg0) {
                // SAFETY: `opts` belongs to the currently entered isolate on this thread.
                let isolate = unsafe { opts.isolate_unchecked() };
                let mut buf = [0u8; 16];
                let evenodd = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf)
                    .is_some_and(|r| r == "evenodd");
                if try_fast_fill_native_rule(c2d_id, evenodd) {
                    return;
                }
            }
        }
        v8::callback_scope!(unsafe scope, opts);
        let global = scope.get_current_context().global(scope);
        let Some(st) = c2d_state(scope, global, recv) else {
            return;
        };
        let c2d_id = c2d_id_of(scope, recv).unwrap_or(0);
        let (w, h, m) = with_c2d_native(c2d_id, |ns| (ns.w, ns.h, ns.mat)).unwrap_or_else(|| {
            (
                prop_i32(scope, st, "w").unwrap_or(300),
                prop_i32(scope, st, "h").unwrap_or(150),
                [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            )
        });
        let (path_opt, evenodd) = if let Ok(o) = Local::<v8::Object>::try_from(arg0)
            && is_path2d_like(scope, o)
        {
            (Some(o), false)
        } else {
            (
                None,
                arg0.is_string() && arg0.to_rust_string_lossy(scope) == "evenodd",
            )
        };
        c2d_fill_impl(scope, recv, st, c2d_id, w, h, m, path_opt, evenodd);
    });
}

unsafe extern "C" fn fast_c2d_clip1(
    recv: Local<v8::Object>,
    arg0: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    super::canvas2d_fast_api::C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        if let Some(c2d_id) = c2d_id_fast(recv) {
            if arg0.is_undefined() {
                if with_c2d_native_mut(c2d_id, |ns| {
                    if ns.p2d_deferred {
                        materialize_deferred_p2d_native(ns);
                    }
                    c2d_clip_native(ns, None, false);
                })
                .is_some()
                {
                    return;
                }
            } else if let Ok(s) = Local::<v8::String>::try_from(arg0) {
                // SAFETY: `opts` belongs to the currently entered isolate on this thread.
                let isolate = unsafe { opts.isolate_unchecked() };
                let mut buf = [0u8; 16];
                let evenodd = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf)
                    .is_some_and(|r| r == "evenodd");
                if with_c2d_native_mut(c2d_id, |ns| {
                    if ns.p2d_deferred {
                        materialize_deferred_p2d_native(ns);
                    }
                    c2d_clip_native(ns, None, evenodd);
                })
                .is_some()
                {
                    return;
                }
            }
        }
        v8::callback_scope!(unsafe scope, opts);
        let c2d_id = c2d_id_of(scope, recv).unwrap_or(0);
        let (path_opt, evenodd) = if let Ok(o) = Local::<v8::Object>::try_from(arg0)
            && is_path2d_like(scope, o)
        {
            (Some(o), false)
        } else {
            (
                None,
                arg0.is_string() && arg0.to_rust_string_lossy(scope) == "evenodd",
            )
        };
        c2d_clip_impl(scope, c2d_id, path_opt, evenodd);
    });
}

/// Zero-`CallbackScope` fast path for `cb_c2d_path_fwd` during Ignition/Sparkplug/Maglev
/// warmup or polymorphic calls: skips `CallbackScope::init` and `scope_owner::OWNER` TLS.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(super) fn try_path_fwd_no_scope(args: &v8::FunctionCallbackArguments<'_>) -> bool {
    let Ok(raw_i) = Local::<v8::Int32>::try_from(args.data()) else {
        return false;
    };
    let raw_op = raw_i.value();
    if raw_op < 0 {
        return false;
    }
    let op = raw_op & 31;
    const MIN_ARGS: [i32; 10] = [0, 2, 2, 0, 6, 4, 5, 5, 7, 4];
    let Some(&min_args) = MIN_ARGS.get(op as usize) else {
        return false;
    };
    let argc = args.length();
    if argc < min_args {
        return false;
    }
    let Some(c2d_id) = c2d_id_fast(args.this()) else {
        return false;
    };
    #[inline(always)]
    fn num(args: &v8::FunctionCallbackArguments<'_>, idx: i32) -> Option<f64> {
        Local::<v8::Number>::try_from(args.get(idx))
            .ok()
            .map(|n| n.value())
    }
    let cmd = match op {
        0 => C2dPathCmd::Clear,
        3 => C2dPathCmd::ClosePath,
        1 | 2 => {
            let (Some(x), Some(y)) = (num(args, 0), num(args, 1)) else {
                return false;
            };
            if !(x.is_finite() && y.is_finite()) {
                return true;
            }
            if op == 1 {
                C2dPathCmd::MoveTo(x, y)
            } else {
                C2dPathCmd::LineTo(x, y)
            }
        }
        4 => {
            let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                num(args, 0),
                num(args, 1),
                num(args, 2),
                num(args, 3),
                num(args, 4),
                num(args, 5),
            ) else {
                return false;
            };
            if !(a.is_finite()
                && b.is_finite()
                && c.is_finite()
                && d.is_finite()
                && e.is_finite()
                && f.is_finite())
            {
                return true;
            }
            C2dPathCmd::BezierTo(a, b, c, d, e, f)
        }
        5 | 9 => {
            let (Some(a), Some(b), Some(c), Some(d)) =
                (num(args, 0), num(args, 1), num(args, 2), num(args, 3))
            else {
                return false;
            };
            if !(a.is_finite() && b.is_finite() && c.is_finite() && d.is_finite()) {
                return true;
            }
            if op == 5 {
                C2dPathCmd::QuadTo(a, b, c, d)
            } else {
                C2dPathCmd::Rect(a, b, c, d)
            }
        }
        6 => {
            let (Some(x), Some(y), Some(r), Some(s), Some(e)) = (
                num(args, 0),
                num(args, 1),
                num(args, 2),
                num(args, 3),
                num(args, 4),
            ) else {
                return false;
            };
            if !(x.is_finite() && y.is_finite() && r.is_finite() && s.is_finite() && e.is_finite())
            {
                return true;
            }
            if r < 0.0 {
                return false;
            }
            let ccw = if argc <= 5 {
                false
            } else {
                let v = args.get(5);
                if v.is_undefined() || v.is_false() || v.is_null() {
                    false
                } else if v.is_true() {
                    true
                } else {
                    return false;
                }
            };
            C2dPathCmd::Arc(x, y, r, s, e, ccw)
        }
        7 => {
            let (Some(x1), Some(y1), Some(x2), Some(y2), Some(r)) = (
                num(args, 0),
                num(args, 1),
                num(args, 2),
                num(args, 3),
                num(args, 4),
            ) else {
                return false;
            };
            if !(x1.is_finite()
                && y1.is_finite()
                && x2.is_finite()
                && y2.is_finite()
                && r.is_finite())
            {
                return true;
            }
            if r < 0.0 {
                return false;
            }
            C2dPathCmd::ArcTo(x1, y1, x2, y2, r)
        }
        8 => {
            let (Some(x), Some(y), Some(rx), Some(ry), Some(rot), Some(s), Some(e)) = (
                num(args, 0),
                num(args, 1),
                num(args, 2),
                num(args, 3),
                num(args, 4),
                num(args, 5),
                num(args, 6),
            ) else {
                return false;
            };
            if !(x.is_finite()
                && y.is_finite()
                && rx.is_finite()
                && ry.is_finite()
                && rot.is_finite()
                && s.is_finite()
                && e.is_finite())
            {
                return true;
            }
            if rx < 0.0 || ry < 0.0 {
                return false;
            }
            let ccw = if argc <= 7 {
                false
            } else {
                let v = args.get(7);
                if v.is_undefined() || v.is_false() || v.is_null() {
                    false
                } else if v.is_true() {
                    true
                } else {
                    return false;
                }
            };
            C2dPathCmd::Ellipse(x, y, rx, ry, rot, s, e, ccw)
        }
        _ => return false,
    };
    with_c2d_native_mut(c2d_id, |ns| {
        if ns.gpu_active || ns.p2d_deferred {
            return false;
        }
        ns.exec_path_cmd(cmd);
        true
    })
    .unwrap_or(false)
}

/// Zero-`CallbackScope` fast path for `cb_c2d_draw_op` during Ignition/Sparkplug/Maglev
/// warmup for void numeric/no-arg ops (`fillRect`, `clearRect`, `strokeRect`, `translate`,
/// `scale`, `rotate`, `transform`, `setTransform`, `resetTransform`, `fill`, `stroke`,
/// `clip`, `save`, `restore`).
#[cfg_attr(not(debug_assertions), inline(always))]
pub(super) fn try_draw_op_no_scope(
    parts: &v8::FunctionCallbackInfoParts<'_>,
    args: &v8::FunctionCallbackArguments<'_>,
) -> bool {
    let Ok(raw_i) = Local::<v8::Int32>::try_from(args.data()) else {
        return false;
    };
    let raw_op = raw_i.value();
    if raw_op < 0 {
        return false;
    }
    let op = raw_op & 31;
    let Some(c2d_id) = c2d_id_fast(args.this()) else {
        return false;
    };
    let argc = args.length();
    #[inline(always)]
    fn num(args: &v8::FunctionCallbackArguments<'_>, idx: i32) -> Option<f64> {
        Local::<v8::Number>::try_from(args.get(idx))
            .ok()
            .map(|n| n.value())
    }
    match op {
        0..=2 if argc >= 4 => {
            let (Some(x), Some(y), Some(rw), Some(rh)) =
                (num(args, 0), num(args, 1), num(args, 2), num(args, 3))
            else {
                return false;
            };
            if !(x.is_finite() && y.is_finite() && rw.is_finite() && rh.is_finite()) {
                return true;
            }
            match op {
                0 => try_fast_fill_rect_native(c2d_id, x, y, rw, rh),
                1 => try_fast_clear_rect_native(c2d_id, x, y, rw, rh),
                _ => try_fast_stroke_rect_native(c2d_id, x, y, rw, rh),
            }
        }
        7 if argc >= 2 => {
            let (Some(x), Some(y)) = (num(args, 0), num(args, 1)) else {
                return false;
            };
            if x.is_finite() && y.is_finite() {
                let _ = with_c2d_native_mut(c2d_id, |ns| {
                    ns.mat[4] += ns.mat[0] * x + ns.mat[2] * y;
                    ns.mat[5] += ns.mat[1] * x + ns.mat[3] * y;
                });
            }
            true
        }
        8 if argc >= 2 => {
            let (Some(x), Some(y)) = (num(args, 0), num(args, 1)) else {
                return false;
            };
            if x.is_finite() && y.is_finite() {
                let _ = with_c2d_native_mut(c2d_id, |ns| {
                    ns.mat[0] *= x;
                    ns.mat[1] *= x;
                    ns.mat[2] *= y;
                    ns.mat[3] *= y;
                });
            }
            true
        }
        9 if argc >= 1 => {
            let Some(a) = num(args, 0) else {
                return false;
            };
            if a.is_finite() {
                let (s, c) = a.sin_cos();
                let _ = with_c2d_native_mut(c2d_id, |ns| {
                    ns.mat = mul_mat(ns.mat, [c, s, -s, c, 0.0, 0.0]);
                });
            }
            true
        }
        10 | 11 if argc >= 6 => {
            let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                num(args, 0),
                num(args, 1),
                num(args, 2),
                num(args, 3),
                num(args, 4),
                num(args, 5),
            ) else {
                return false;
            };
            if a.is_finite()
                && b.is_finite()
                && c.is_finite()
                && d.is_finite()
                && e.is_finite()
                && f.is_finite()
            {
                let o = [a, b, c, d, e, f];
                let _ = with_c2d_native_mut(c2d_id, |ns| {
                    ns.mat = if op == 10 { mul_mat(ns.mat, o) } else { o };
                });
            }
            true
        }
        11 if argc == 0 || (argc == 1 && args.get(0).is_undefined()) => {
            let _ = with_c2d_native_mut(c2d_id, |ns| ns.mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
            true
        }
        12 => {
            let _ = with_c2d_native_mut(c2d_id, |ns| ns.mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
            true
        }
        14 if argc == 0 => try_fast_fill_native(c2d_id),
        14 if argc == 1 => {
            let a0 = args.get(0);
            if a0.is_undefined() {
                try_fast_fill_native(c2d_id)
            } else if let Ok(s) = Local::<v8::String>::try_from(a0) {
                // SAFETY: `parts.isolate` is the active V8 isolate for this callback.
                let isolate =
                    unsafe { v8::Isolate::ref_from_raw_isolate_ptr_unchecked(&parts.isolate) };
                let mut buf = [0u8; 16];
                let evenodd = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf)
                    .is_some_and(|r| r == "evenodd");
                try_fast_fill_native_rule(c2d_id, evenodd)
            } else {
                false
            }
        }
        15 if argc == 0 || (argc == 1 && args.get(0).is_undefined()) => {
            try_fast_stroke_native(c2d_id)
        }
        16 if argc == 0 => with_c2d_native_mut(c2d_id, |ns| {
            if ns.p2d_deferred {
                materialize_deferred_p2d_native(ns);
            }
            c2d_clip_native(ns, None, false);
        })
        .is_some(),
        16 if argc == 1 => {
            let a0 = args.get(0);
            let evenodd = if a0.is_undefined() {
                false
            } else if let Ok(s) = Local::<v8::String>::try_from(a0) {
                // SAFETY: `parts.isolate` is the active V8 isolate for this callback.
                let isolate =
                    unsafe { v8::Isolate::ref_from_raw_isolate_ptr_unchecked(&parts.isolate) };
                let mut buf = [0u8; 16];
                crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf)
                    .is_some_and(|r| r == "evenodd")
            } else {
                return false;
            };
            with_c2d_native_mut(c2d_id, |ns| {
                if ns.p2d_deferred {
                    materialize_deferred_p2d_native(ns);
                }
                c2d_clip_native(ns, None, evenodd);
            })
            .is_some()
        }
        19 => super::canvas2d_fast_api::try_fast_save_native(c2d_id),
        20 => {
            // Single-borrow zero-`CallbackScope` restore: invalidate cached paint string
            // slots 3/4 using `args.data()` (a non-string Smi) when style changed.
            if let Some((fill_ch, stroke_ch)) =
                super::canvas2d_fast_api::try_fast_restore_native(c2d_id)
            {
                if fill_ch || stroke_ch {
                    let this = args.this();
                    let sentinel = args.data();
                    if fill_ch {
                        this.set_internal_field(3, sentinel.into());
                    }
                    if stroke_ch {
                        this.set_internal_field(4, sentinel.into());
                    }
                }
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Zero-`CallbackScope` fast path for `cb_ctx_hot_style_set` during Ignition/Sparkplug/Maglev:
/// skips `CallbackScope::init` and `scope_owner::OWNER` TLS on all 9 hot Canvas2D style setters.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(super) fn try_hot_style_set_no_scope(
    parts: &v8::FunctionCallbackInfoParts<'_>,
    args: &v8::FunctionCallbackArguments<'_>,
) -> bool {
    let Ok(idx_i) = Local::<v8::Int32>::try_from(parts.data) else {
        return false;
    };
    let idx = idx_i.value() as u32;
    if idx >= HOT_STYLE_ATTRS.len() as u32 {
        return false;
    }
    let this = args.this();
    let Some(id) = c2d_id_fast(this) else {
        return false;
    };
    let v = args.get(0);
    match idx {
        0 | 1 => {
            let Ok(s) = Local::<v8::String>::try_from(v) else {
                return false;
            };
            // SAFETY: `parts.isolate` is the active V8 isolate for this callback.
            let isolate =
                unsafe { v8::Isolate::ref_from_raw_isolate_ptr_unchecked(&parts.isolate) };
            let mut buf = [0u8; 64];
            let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf) else {
                return false;
            };
            if set_c2d_paint_str_by_id(id, idx == 0, ascii) {
                this.set_internal_field((3 + idx) as usize, v.into());
            }
            true
        }
        2 => {
            let Ok(n) = Local::<v8::Number>::try_from(v) else {
                return false;
            };
            let x = n.value();
            if x.is_finite() && (0.0..=1.0).contains(&x) {
                let _ = with_c2d_native_mut(id, |ns| ns.global_alpha = x);
            }
            true
        }
        3 => {
            let Ok(n) = Local::<v8::Number>::try_from(v) else {
                return false;
            };
            let x = n.value();
            if x.is_finite() && x > 0.0 {
                let _ = with_c2d_native_mut(id, |ns| ns.line_width = x);
            }
            true
        }
        4..=8 => {
            let Ok(s) = Local::<v8::String>::try_from(v) else {
                return false;
            };
            // SAFETY: `parts.isolate` is the active V8 isolate for this callback.
            let isolate =
                unsafe { v8::Isolate::ref_from_raw_isolate_ptr_unchecked(&parts.isolate) };
            let mut buf = [0u8; 32];
            let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf) else {
                return false;
            };
            let allowed = match idx {
                4 => COMPOSITE_OPS,
                5 => TEXT_ALIGN_VALS,
                6 => TEXT_BASELINE_VALS,
                7 => LINE_CAP_VALS,
                _ => LINE_JOIN_VALS,
            };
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
            true
        }
        _ => false,
    }
}

unsafe extern "C" fn fast_c2d_stroke1(
    recv: Local<v8::Object>,
    arg0: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    super::canvas2d_fast_api::C2D_DRAW_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if arg0.is_undefined()
            && let Some(c2d_id) = c2d_id_fast(recv)
            && try_fast_stroke_native(c2d_id)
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
        let (w, h, m) = with_c2d_native(c2d_id, |ns| (ns.w, ns.h, ns.mat)).unwrap_or_else(|| {
            (
                prop_i32(scope, st, "w").unwrap_or(300),
                prop_i32(scope, st, "h").unwrap_or(150),
                [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            )
        });
        let path_opt = Local::<v8::Object>::try_from(arg0)
            .ok()
            .filter(|&o| is_path2d_like(scope, o));
        c2d_stroke_impl(scope, recv, st, c2d_id, w, h, m, path_opt);
    });
}

unsafe extern "C" fn fast_c2d_fill_text4(
    recv: Local<v8::Object>,
    text: Local<v8::Value>,
    x: f64,
    y: f64,
    _max_width: Local<v8::Value>,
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

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn fast_c2d_transform(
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
        if a.is_finite()
            && b.is_finite()
            && c.is_finite()
            && d.is_finite()
            && e.is_finite()
            && f.is_finite()
        {
            exec_fast_mat(recv, Some([a, b, c, d, e, f]), unsafe { &*options });
        }
    });
}

#[inline(never)]
fn fast_c2d_stroke_rect_slow(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    rw: f64,
    rh: f64,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    let global = scope.get_current_context().global(scope);
    let Some(st) = c2d_state(scope, global, recv) else {
        return;
    };
    let c2d_id = c2d_id_of(scope, recv).unwrap_or(0);
    if c2d_id != 0 && try_fast_stroke_rect_native(c2d_id, x, y, rw, rh) {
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
    let rgba = read_color_prop_cached(scope, recv, b"strokeStyle", c2d_id, false);
    let lw = read_f64_istr(scope, recv, b"lineWidth", 1.0);
    let ga = read_f64_istr(scope, recv, b"globalAlpha", 1.0);
    let style = BlendStyle::new(rgba, ga);
    if style.is_transparent() {
        return;
    }
    if try_gpu_stroke_rect(scope, recv, st, x, y, rw, rh, lw, m, rgba, ga) {
        return;
    }
    ensure_cpu_synced(scope, st);
    let rad = (js_round(lw.max(1.0) / 2.0) as i32).max(1);
    let Some(ab) = c2d_ab_of(scope, recv, st) else {
        return;
    };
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

unsafe extern "C" fn fast_c2d_stroke_rect(
    recv: Local<v8::Object>,
    x: f64,
    y: f64,
    rw: f64,
    rh: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if !(x.is_finite() && y.is_finite() && rw.is_finite() && rh.is_finite()) {
            return;
        }
        if let Some(c2d_id) = c2d_id_fast(recv)
            && try_fast_stroke_rect_native(c2d_id, x, y, rw, rh)
        {
            return;
        }
        fast_c2d_stroke_rect_slow(recv, x, y, rw, rh, unsafe { &*options });
    });
}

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

static INFO_7F64: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::Float64.as_info(),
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

static INFO_7F64_VAL: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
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

static INFO_1VAL_2F64_VAL: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

#[repr(transparent)]
pub(super) struct SyncCFunctionPair(pub(super) [v8::fast_api::CFunction; 2]);
// SAFETY: `CFunction` holds immutable static code & metadata pointers.
unsafe impl Sync for SyncCFunctionPair {}

pub(super) static FAST_C2D_ARC_TO: SyncCFunction =
    SyncCFunction::new(fast_c2d_arc_to as *const std::ffi::c_void, &INFO_5F64);
pub(super) static FAST_C2D_STROKE_RECT: SyncCFunction =
    SyncCFunction::new(fast_c2d_stroke_rect as *const std::ffi::c_void, &INFO_4F64);
pub(super) static FAST_C2D_TRANSFORM: SyncCFunction =
    SyncCFunction::new(fast_c2d_transform as *const std::ffi::c_void, &INFO_6F64);
pub(super) static FAST_C2D_ELLIPSE_OVERLOADS: SyncCFunctionPair = SyncCFunctionPair([
    v8::fast_api::CFunction::new(fast_c2d_ellipse as *const std::ffi::c_void, &INFO_7F64.0),
    v8::fast_api::CFunction::new(
        fast_c2d_ellipse8 as *const std::ffi::c_void,
        &INFO_7F64_VAL.0,
    ),
]);
pub(super) static FAST_C2D_FILL_OVERLOADS: SyncCFunctionPair = SyncCFunctionPair([
    v8::fast_api::CFunction::new(fast_c2d_fill as *const std::ffi::c_void, &INFO_0F64.0),
    v8::fast_api::CFunction::new(fast_c2d_fill1 as *const std::ffi::c_void, &INFO_1VAL.0),
]);
pub(super) static FAST_C2D_STROKE_OVERLOADS: SyncCFunctionPair = SyncCFunctionPair([
    v8::fast_api::CFunction::new(fast_c2d_stroke as *const std::ffi::c_void, &INFO_0F64.0),
    v8::fast_api::CFunction::new(fast_c2d_stroke1 as *const std::ffi::c_void, &INFO_1VAL.0),
]);
pub(super) static FAST_C2D_FILL_TEXT_OVERLOADS: SyncCFunctionPair = SyncCFunctionPair([
    v8::fast_api::CFunction::new(
        fast_c2d_fill_text as *const std::ffi::c_void,
        &INFO_1VAL_2F64.0,
    ),
    v8::fast_api::CFunction::new(
        fast_c2d_fill_text4 as *const std::ffi::c_void,
        &INFO_1VAL_2F64_VAL.0,
    ),
]);
pub(super) static FAST_C2D_CLIP_OVERLOADS: SyncCFunctionPair = SyncCFunctionPair([
    v8::fast_api::CFunction::new(fast_c2d_clip as *const std::ffi::c_void, &INFO_0F64.0),
    v8::fast_api::CFunction::new(fast_c2d_clip1 as *const std::ffi::c_void, &INFO_1VAL.0),
]);
pub(super) static FAST_C2D_SET_TRANSFORM_OVERLOADS: SyncCFunctionPair = SyncCFunctionPair([
    v8::fast_api::CFunction::new(
        fast_c2d_set_transform0 as *const std::ffi::c_void,
        &INFO_0F64.0,
    ),
    v8::fast_api::CFunction::new(
        fast_c2d_set_transform as *const std::ffi::c_void,
        &INFO_6F64.0,
    ),
]);

pub(super) fn push_wave15b_fast_api_refs(refs: &mut Vec<RawCb>) {
    for cf in [
        &FAST_C2D_ARC_TO,
        &FAST_C2D_STROKE_RECT,
        &FAST_C2D_TRANSFORM,
        &crate::webidl::html::html_controls::FAST_INPUT_CHECKED_GET,
    ] {
        push_fast_cfunc_refs(refs, cf);
    }
    for cfunc in [
        &FAST_C2D_ELLIPSE_OVERLOADS.0[0],
        &FAST_C2D_ELLIPSE_OVERLOADS.0[1],
        &FAST_C2D_FILL_OVERLOADS.0[0],
        &FAST_C2D_FILL_OVERLOADS.0[1],
        &FAST_C2D_STROKE_OVERLOADS.0[0],
        &FAST_C2D_STROKE_OVERLOADS.0[1],
        &FAST_C2D_FILL_TEXT_OVERLOADS.0[0],
        &FAST_C2D_FILL_TEXT_OVERLOADS.0[1],
        &FAST_C2D_CLIP_OVERLOADS.0[0],
        &FAST_C2D_CLIP_OVERLOADS.0[1],
        &FAST_C2D_SET_TRANSFORM_OVERLOADS.0[0],
        &FAST_C2D_SET_TRANSFORM_OVERLOADS.0[1],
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
    super::canvas2d_cold_attrs::push_cold_attr_fast_api_refs(refs);
}

/// Shared argument parser for slow-path Canvas2D & Path2D path commands.
pub(crate) fn parse_c2d_path_cmd(
    scope: &mut v8::PinScope<'_, '_>,
    iface: &str,
    op: i32,
    args: &v8::FunctionCallbackArguments<'_>,
) -> Option<C2dPathCmd> {
    let arg_f = |sc: &mut v8::PinScope<'_, '_>, idx: i32| -> Option<f64> {
        let v = args.get(idx);
        if let Ok(n) = Local::<v8::Number>::try_from(v) {
            return Some(n.value());
        }
        if v.is_undefined() {
            Some(f64::NAN)
        } else {
            v.number_value(sc)
        }
    };
    match op {
        0 => Some(C2dPathCmd::Clear),
        1 => {
            let (x, y) = (arg_f(scope, 0)?, arg_f(scope, 1)?);
            (x.is_finite() && y.is_finite()).then_some(C2dPathCmd::MoveTo(x, y))
        }
        2 => {
            let (x, y) = (arg_f(scope, 0)?, arg_f(scope, 1)?);
            (x.is_finite() && y.is_finite()).then_some(C2dPathCmd::LineTo(x, y))
        }
        3 => Some(C2dPathCmd::ClosePath),
        4 => {
            let (c1x, c1y, c2x, c2y, x, y) = (
                arg_f(scope, 0)?,
                arg_f(scope, 1)?,
                arg_f(scope, 2)?,
                arg_f(scope, 3)?,
                arg_f(scope, 4)?,
                arg_f(scope, 5)?,
            );
            [c1x, c1y, c2x, c2y, x, y]
                .iter()
                .all(|v| v.is_finite())
                .then_some(C2dPathCmd::BezierTo(c1x, c1y, c2x, c2y, x, y))
        }
        5 => {
            let (cx, cy, x, y) = (
                arg_f(scope, 0)?,
                arg_f(scope, 1)?,
                arg_f(scope, 2)?,
                arg_f(scope, 3)?,
            );
            [cx, cy, x, y]
                .iter()
                .all(|v| v.is_finite())
                .then_some(C2dPathCmd::QuadTo(cx, cy, x, y))
        }
        6 => {
            let (x, y, r, s, e) = (
                arg_f(scope, 0)?,
                arg_f(scope, 1)?,
                arg_f(scope, 2)?,
                arg_f(scope, 3)?,
                arg_f(scope, 4)?,
            );
            let ccw = args.get(5).boolean_value(scope);
            if ![x, y, r, s, e].iter().all(|v| v.is_finite()) {
                return None;
            }
            if r < 0.0 {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'arc' on '{iface}': The radius provided is negative."
                    ),
                    "IndexSizeError",
                );
                return None;
            }
            Some(C2dPathCmd::Arc(x, y, r, s, e, ccw))
        }
        7 => {
            let (x1, y1, x2, y2, r) = (
                arg_f(scope, 0)?,
                arg_f(scope, 1)?,
                arg_f(scope, 2)?,
                arg_f(scope, 3)?,
                arg_f(scope, 4)?,
            );
            if ![x1, y1, x2, y2, r].iter().all(|v| v.is_finite()) {
                return None;
            }
            if r < 0.0 {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'arcTo' on '{iface}': The radius provided is negative."
                    ),
                    "IndexSizeError",
                );
                return None;
            }
            Some(C2dPathCmd::ArcTo(x1, y1, x2, y2, r))
        }
        8 => {
            let (x, y, rx, ry, rot, s, e) = (
                arg_f(scope, 0)?,
                arg_f(scope, 1)?,
                arg_f(scope, 2)?,
                arg_f(scope, 3)?,
                arg_f(scope, 4)?,
                arg_f(scope, 5)?,
                arg_f(scope, 6)?,
            );
            let ccw = args.get(7).boolean_value(scope);
            if ![x, y, rx, ry, rot, s, e].iter().all(|v| v.is_finite()) {
                return None;
            }
            if rx < 0.0 || ry < 0.0 {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'ellipse' on '{iface}': The radius provided is negative."
                    ),
                    "IndexSizeError",
                );
                return None;
            }
            Some(C2dPathCmd::Ellipse(x, y, rx, ry, rot, s, e, ccw))
        }
        9 => {
            let (x, y, w, h) = (
                arg_f(scope, 0)?,
                arg_f(scope, 1)?,
                arg_f(scope, 2)?,
                arg_f(scope, 3)?,
            );
            [x, y, w, h]
                .iter()
                .all(|v| v.is_finite())
                .then_some(C2dPathCmd::Rect(x, y, w, h))
        }
        _ => None,
    }
}

const PRIV_C2D_CHILD_FAST: &[u8] = b"diting#c2d_child_fast";

/// Re-instantiate `CanvasRenderingContext2D.prototype`'s V8 158 Fast API
/// methods and hot style/font setters inside `win`'s `child_ctx` ONCE per
/// same-origin iframe. V8 158 TurboFan only lowers Fast API calls when the
/// target `JSFunction` belongs to the caller's `NativeContext`; without this,
/// iframe workloads (`Perf-Dashboard`, `Charts-chartjs`) get 0% Fast API hits
/// and route every `beginPath`/`moveTo`/`lineTo`/`arc`/`fill`/`stroke` through
/// the slow `cb_c2d_path_fwd` / `cb_c2d_draw_op` boundary.
///
/// Unload GC safety: every installed function has `creation_context == child_ctx`,
/// so `iframe_proto::scrub_child_proto_iframe_props` automatically restores
/// `host_proto`'s canonical descriptors on iframe disposal with zero leaks.
pub(super) fn ensure_child_c2d_fast_apis(
    scope: &mut v8::PinScope<'_, '_>,
    _top_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    host_proto: Local<'_, v8::Object>,
    child_proto: Local<'_, v8::Object>,
) {
    use crate::webidl::core::v8_util::{as_obj, istr, priv_get_bool, priv_set};
    use crate::webidl::finalize::finalize_window::make_native_fn_fast;

    if priv_get_bool(scope, child_proto, PRIV_C2D_CHILD_FAST) {
        return;
    }
    if crate::webidl::iframe::iframe_context::is_win_xo_or_sb(scope, win) {
        return;
    }
    let Some(child_ctx) =
        crate::webidl::iframe::iframe_context::existing_child_context_for_win(scope, win)
    else {
        return;
    };
    priv_set(
        scope,
        child_proto,
        PRIV_C2D_CHILD_FAST,
        v8::Boolean::new(scope, true).into(),
    );

    let cscope = &mut v8::ContextScope::new(scope, child_ctx);
    let k_val = istr(cscope, b"value");
    let k_get = istr(cscope, b"get");
    let k_set = istr(cscope, b"set");

    let replace_method_if_unpatched = |sc: &mut v8::PinScope<'_, '_>,
                                       name: &str,
                                       arity: i32,
                                       cb: RawCb,
                                       cfs: &'static [v8::fast_api::CFunction],
                                       data_i: Option<i32>| {
        let kn: Local<v8::Name> = istr(sc, name.as_bytes()).into();
        let (Some(hd), Some(cd)) = (
            host_proto
                .get_own_property_descriptor(sc, kn)
                .and_then(as_obj),
            child_proto
                .get_own_property_descriptor(sc, kn)
                .and_then(as_obj),
        ) else {
            return;
        };
        let (Some(hv), Some(cv)) = (hd.get(sc, k_val.into()), cd.get(sc, k_val.into())) else {
            return;
        };
        if !hv.strict_equals(cv) {
            return;
        }
        let data_v: Option<Local<v8::Value>> = data_i.map(|d| v8::Integer::new(sc, d).into());
        if let Some(f) = make_native_fn_fast(sc, cb, cfs, name, arity, data_v) {
            crate::webidl::core::bootstrap::mark_native_direct(sc, f.into(), None);
            let _ = child_proto.define_own_property(sc, kn, f.into(), v8::PropertyAttribute::NONE);
        }
    };

    // All 10 Canvas2D path methods (exact Chrome 157 `.length` from `finalize_gen.rs`).
    for (name, arity, op) in [
        ("beginPath", 0, 0),
        ("moveTo", 2, 1),
        ("lineTo", 2, 2),
        ("closePath", 0, 3),
        ("bezierCurveTo", 6, 4),
        ("quadraticCurveTo", 4, 5),
        ("arc", 5, 6),
        ("arcTo", 5, 7),
        ("ellipse", 7, 8),
        ("rect", 4, 9),
    ] {
        if let Some(cfs) = super::canvas2d_fast_api::path_fast_cfuncs(op) {
            replace_method_if_unpatched(
                cscope,
                name,
                arity,
                super::canvas2d_draw::cb_c2d_path_fwd,
                cfs,
                Some(op),
            );
        }
    }

    // All 14 Canvas2D draw / transform / state Fast API methods (exact Chrome 157 `.length`).
    for (name, arity, op) in [
        ("fillRect", 4, 0),
        ("clearRect", 4, 1),
        ("strokeRect", 4, 2),
        ("translate", 2, 7),
        ("scale", 2, 8),
        ("rotate", 1, 9),
        ("transform", 6, 10),
        ("setTransform", 0, 11),
        ("resetTransform", 0, 12),
        ("fill", 0, 14),
        ("stroke", 0, 15),
        ("clip", 0, 16),
        ("save", 0, 19),
        ("restore", 0, 20),
    ] {
        if let Some(cfs) = super::canvas2d_fast_api::draw_fast_cfuncs(op) {
            replace_method_if_unpatched(
                cscope,
                name,
                arity,
                super::canvas2d_draw::cb_c2d_draw_op,
                cfs,
                Some(op),
            );
        }
    }

    replace_method_if_unpatched(
        cscope,
        "fillText",
        3,
        super::canvas2d_text::cb_c2d_fill_text,
        &FAST_C2D_FILL_TEXT_OVERLOADS.0,
        None,
    );
    replace_method_if_unpatched(
        cscope,
        "setLineDash",
        1,
        super::canvas_api::cb_ctx_set_line_dash,
        super::canvas2d_cold_attrs::FAST_C2D_SET_LINE_DASH.as_slice(),
        None,
    );

    let replace_setter_if_unpatched = |sc: &mut v8::PinScope<'_, '_>,
                                       name: &str,
                                       cb: RawCb,
                                       cfs: &'static [v8::fast_api::CFunction],
                                       data_i: i32| {
        let kn: Local<v8::Name> = istr(sc, name.as_bytes()).into();
        let (Some(hd), Some(cd)) = (
            host_proto
                .get_own_property_descriptor(sc, kn)
                .and_then(as_obj),
            child_proto
                .get_own_property_descriptor(sc, kn)
                .and_then(as_obj),
        ) else {
            return;
        };
        let (Some(hs), Some(cs), Some(cg)) = (
            hd.get(sc, k_set.into()),
            cd.get(sc, k_set.into()),
            cd.get(sc, k_get.into()),
        ) else {
            return;
        };
        if !hs.strict_equals(cs) {
            return;
        }
        let sname = format!("set {name}");
        let dv: Local<v8::Value> = v8::Integer::new(sc, data_i).into();
        if let Some(sf) = make_native_fn_fast(sc, cb, cfs, &sname, 1, Some(dv)) {
            crate::webidl::core::bootstrap::mark_native_direct(sc, sf.into(), None);
            let mut desc = v8::PropertyDescriptor::new_from_get_set(cg, sf.into());
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let _ = child_proto.define_property(sc, kn, &desc);
        }
    };

    replace_setter_if_unpatched(
        cscope,
        "font",
        super::canvas2d_elem::cb_c2d_font_acc,
        super::canvas2d_fast_api::FAST_C2D_FONT_SET.as_slice(),
        1,
    );
    for (i, &name) in super::canvas_api::HOT_STYLE_ATTRS.iter().enumerate() {
        if let Some(cf) = super::canvas2d_fast_api::hot_style_set_fast_cfunc(i) {
            replace_setter_if_unpatched(
                cscope,
                name,
                super::canvas_api::cb_ctx_hot_style_set,
                cf.as_slice(),
                i as i32,
            );
        }
    }
    for (i, &name) in super::canvas_api::STATE_ATTRS.iter().enumerate() {
        if let Some(cf) = super::canvas2d_cold_attrs::cold_attr_set_fast_cfunc(i) {
            replace_setter_if_unpatched(
                cscope,
                name,
                super::canvas_api::cb_ctx_state_set,
                cf.as_slice(),
                i as i32,
            );
        }
    }
}

#[cfg(test)]
mod wave16b_tests {
    use std::rc::Rc;
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    use diting_dom::DomTree;
    use diting_runtime::vm::Vm;

    use crate::webidl::canvas::canvas2d_draw::{C2D_DRAW_SLOW_HITS, C2D_PATH_SLOW_HITS};
    use crate::webidl::canvas::canvas2d_fast_api::{C2D_DRAW_FAST_HITS, C2D_PATH_FAST_HITS};
    use crate::webidl::security::trusted_types_sinks::ext::{
        TT_TC_FAST_FALLBACKS, TT_TC_FAST_HITS, TT_TC_SLOW_HITS,
    };

    fn boot_full_vm() -> Vm {
        crate::init_runtime();
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
        });
        vm
    }

    static C2D_COUNTER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn wave16b_iframe_42_canvases_turbofan_fast_api_and_semantics() {
        let _guard = C2D_COUNTER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut vm = boot_full_vm();

        // Warmup 42 canvases inside an iframe (`Perf-Dashboard` TimeSeriesChart shape),
        // then measure steady-state TurboFan hits after tier-up.
        let setup_res = vm
            .eval_string(
                r#"
                (() => {
                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    globalThis.__w16b_fr = fr;
                    return fr.contentWindow.eval(`
                        (() => {
                            const canvases = [];
                            const ctxs = [];
                            for (let i = 0; i < 42; i++) {
                                const c = document.createElement('canvas');
                                c.width = 200;
                                c.height = 100;
                                const ctx = c.getContext('2d');
                                canvases.push(c);
                                ctxs.push(ctx);
                            }
                            if (!(ctxs[0] instanceof CanvasRenderingContext2D)) {
                                throw new Error('instanceof CanvasRenderingContext2D failed');
                            }
                            if (ctxs[0].canvas !== canvases[0]) {
                                throw new Error('ctx.canvas mismatch');
                            }
                            if (Object.getOwnPropertyNames(ctxs[0]).length !== 0) {
                                throw new Error('unexpected own props: ' + Object.getOwnPropertyNames(ctxs[0]).join(','));
                            }
                            if (CanvasRenderingContext2D.prototype.lineTo.length !== 2
                                || CanvasRenderingContext2D.prototype.arc.length !== 5
                                || CanvasRenderingContext2D.prototype.fill.length !== 0) {
                                throw new Error('method .length mismatch');
                            }
                            if (!Function.prototype.toString.call(ctxs[0].lineTo).includes('[native code]')) {
                                throw new Error('toString native check failed');
                            }
                            let threwBadFill = false;
                            try {
                                Object.getOwnPropertyDescriptor(CanvasRenderingContext2D.prototype, 'fillStyle').set.call({}, '#f00');
                            } catch (e) {
                                threwBadFill = e instanceof TypeError;
                            }
                            if (!threwBadFill) throw new Error('bad fillStyle receiver did not throw TypeError');
                            let threwBadFont = false;
                            try {
                                Object.getOwnPropertyDescriptor(CanvasRenderingContext2D.prototype, 'font').set.call({}, '12px sans-serif');
                            } catch (e) {
                                threwBadFont = e instanceof TypeError;
                            }
                            if (!threwBadFont) throw new Error('bad font receiver did not throw TypeError');

                            function renderChart(context) {
                                context.scale(2, 2);
                                context.clearRect(0, 0, 100, 50);
                                context.font = '10px sans-serif';
                                context.strokeStyle = '#336699';
                                context.fillStyle = '#cc3333';
                                context.lineWidth = 1;
                                for (let g = 0; g < 5; g++) {
                                    context.beginPath();
                                    context.moveTo(g * 20, 0);
                                    context.lineTo(g * 20, 50);
                                    context.closePath();
                                    context.stroke();
                                }
                                context.save();
                                context.beginPath();
                                context.rect(0, 0, 100, 50);
                                context.clip();
                                context.lineJoin = 'round';
                                context.beginPath();
                                for (let p = 0; p < 50; p++) {
                                    context.lineTo(p * 2, 25 + (p & 7));
                                }
                                context.stroke();
                                for (let p = 0; p < 20; p++) {
                                    context.beginPath();
                                    context.arc(p * 5, 25, 2, 0, 2 * Math.PI);
                                    context.fill();
                                }
                                context.fillRect(2, 2, 4, 4);
                                context.restore();
                                context.setTransform(1, 0, 0, 1, 0, 0);
                            }
                            globalThis.__w16b_ctxs = ctxs;
                            globalThis.__w16b_canvases = canvases;
                            globalThis.__w16b_render = renderChart;
                            // Warmup past TurboFan compilation threshold
                            for (let iter = 0; iter < 60; iter++) {
                                for (let i = 0; i < ctxs.length; i++) renderChart(ctxs[i]);
                            }
                            return 'ready';
                        })()
                    `);
                })()
                "#,
            )
            .unwrap();
        assert_eq!(setup_res, "ready");

        // Measured post-tier-up run: 20 iters × 42 canvases × 113 path ops = 94,920 path ops,
        // 20 iters × 42 canvases × 33 draw/state ops = 27,720 draw ops.
        C2D_PATH_FAST_HITS.store(0, Ordering::Relaxed);
        C2D_PATH_SLOW_HITS.store(0, Ordering::Relaxed);
        C2D_DRAW_FAST_HITS.store(0, Ordering::Relaxed);
        C2D_DRAW_SLOW_HITS.store(0, Ordering::Relaxed);
        let t0 = Instant::now();
        let run_res = vm
            .eval_string(
                r#"
                __w16b_fr.contentWindow.eval(`
                    (() => {
                        const ctxs = __w16b_ctxs;
                        const renderChart = __w16b_render;
                        for (let iter = 0; iter < 20; iter++) {
                            for (let i = 0; i < ctxs.length; i++) renderChart(ctxs[i]);
                        }
                        return 'ok:' + Object.getOwnPropertyNames(ctxs[0]).length;
                    })()
                `)
                "#,
            )
            .unwrap();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let path_fast = C2D_PATH_FAST_HITS.load(Ordering::Relaxed);
        let path_slow = C2D_PATH_SLOW_HITS.load(Ordering::Relaxed);
        let draw_fast = C2D_DRAW_FAST_HITS.load(Ordering::Relaxed);
        let draw_slow = C2D_DRAW_SLOW_HITS.load(Ordering::Relaxed);
        eprintln!(
            "[W16B Canvas2D iframe 42x20] path_fast={path_fast} path_slow={path_slow} draw_fast={draw_fast} draw_slow={draw_slow} elapsed={elapsed_ms:.2}ms"
        );
        assert_eq!(run_res, "ok:0", "packed ctx must remain zero-own-props");
        assert!(
            path_fast > 50_000,
            "expected >50,000 iframe Canvas2D path Fast API hits, got {path_fast}"
        );
        assert_eq!(
            path_slow, 0,
            "expected 0 post-tier-up cb_c2d_path_fwd slow calls on 42 iframe canvases, got {path_slow}"
        );
        assert!(
            draw_fast > 15_000,
            "expected >15,000 iframe Canvas2D draw/state Fast API hits, got {draw_fast}"
        );
        assert_eq!(
            draw_slow, 0,
            "expected 0 post-tier-up cb_c2d_draw_op slow calls on 42 iframe canvases, got {draw_slow}"
        );

        // Verify pixels, font, save/restore, reset, and resize semantics after the hot loop.
        let verify_res = vm
            .eval_string(
                r#"
                __w16b_fr.contentWindow.eval(`
                    (() => {
                        const c0 = __w16b_canvases[0];
                        const ctx0 = __w16b_ctxs[0];
                        const img = ctx0.getImageData(2, 2, 4, 4).data;
                        let nonZero = 0;
                        for (let i = 0; i < img.length; i++) if (img[i] !== 0) nonZero++;
                        if (nonZero === 0) throw new Error('canvas pixels all zero');
                        ctx0.save();
                        ctx0.font = '14px monospace';
                        if (!ctx0.font.includes('14px')) throw new Error('font set failed: ' + ctx0.font);
                        ctx0.restore();
                        if (!ctx0.font.includes('10px')) throw new Error('font restore failed: ' + ctx0.font);
                        ctx0.reset();
                        if (ctx0.fillStyle !== '#000000' || ctx0.lineWidth !== 1) {
                            throw new Error('reset failed: ' + ctx0.fillStyle + ' ' + ctx0.lineWidth);
                        }
                        ctx0.fillStyle = '#00ff00';
                        c0.width = 50;
                        if (ctx0.fillStyle !== '#000000') {
                            throw new Error('resize did not reset fillStyle: ' + ctx0.fillStyle);
                        }
                        return 'ok:' + Object.getOwnPropertyNames(ctx0).length;
                    })()
                `)
                "#,
            )
            .unwrap();
        assert_eq!(verify_res, "ok:0");

        // Verify monkey-patch preservation + clean iframe removal.
        let mp_res = vm
            .eval_string(
                r#"
                (() => {
                    __w16b_fr.remove();
                    delete globalThis.__w16b_fr;
                    const fr2 = document.createElement('iframe');
                    document.body.appendChild(fr2);
                    const out = fr2.contentWindow.eval(`
                        (() => {
                            let called = 0;
                            CanvasRenderingContext2D.prototype.lineTo = function() { called++; };
                            const c = document.createElement('canvas');
                            const ctx = c.getContext('2d');
                            ctx.lineTo(1, 2);
                            return String(called);
                        })()
                    `);
                    fr2.remove();
                    return out;
                })()
                "#,
            )
            .unwrap();
        assert_eq!(
            mp_res, "1",
            "ensure_child_c2d_fast_apis must not overwrite user monkey-patches"
        );
    }

    #[test]
    fn wave16b_iframe_text_content_fast_api_noop_clear_and_spec_parity() {
        let mut vm = boot_full_vm();

        // Warmup inside iframe so concurrent TurboFan finishes tiering up before measurement.
        let warm = vm
            .eval_string(
                r#"
                (() => {
                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    globalThis.__w16b_tc_fr = fr;
                    fr.contentWindow.eval(`
                        globalThis.__tcSpan = document.createElement('span');
                        document.body.appendChild(globalThis.__tcSpan);
                        globalThis.__tcS3 = document.createElement('span');
                        globalThis.__hotTc = function(el, n) {
                            for (let i = 0; i < n; i++) {
                                el.textContent = 'val-' + (i & 7);
                            }
                        };
                        globalThis.__clearNull = function(el, n) {
                            for (let i = 0; i < n; i++) el.textContent = null;
                        };
                        for (let w = 0; w < 4; w++) {
                            globalThis.__hotTc(globalThis.__tcSpan, 4000);
                            globalThis.__clearNull(globalThis.__tcS3, 2000);
                        }
                    `);
                    return 'warm';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(warm, "warm");

        TT_TC_FAST_HITS.store(0, Ordering::Relaxed);
        TT_TC_FAST_FALLBACKS.store(0, Ordering::Relaxed);
        TT_TC_SLOW_HITS.store(0, Ordering::Relaxed);
        let t0 = Instant::now();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    const fr = globalThis.__w16b_tc_fr;
                    const out = fr.contentWindow.eval(`
                        (() => {
                            const span = globalThis.__tcSpan;
                            const s3 = globalThis.__tcS3;
                            globalThis.__hotTc(span, 15000);
                            if (span.textContent !== 'val-7') throw new Error('hotTc mismatch');

                            // Identical unwrapped text no-op must preserve value
                            const s2 = document.createElement('span');
                            s2.textContent = 'steady';
                            s2.textContent = 'steady';
                            if (s2.textContent !== 'steady') throw new Error('steady mismatch');

                            // Live-wrapped Text node MUST still be replaced per DOM spec!
                            const oldT = s2.firstChild;
                            s2.textContent = 'steady';
                            if (s2.firstChild === oldT || oldT.parentNode !== null) {
                                throw new Error('wrapped Text node was not replaced');
                            }

                            // null/undefined coerces to empty string via Fast API
                            globalThis.__clearNull(s3, 5000);
                            if (s3.textContent !== '' || s3.childNodes.length !== 0) {
                                throw new Error('null textContent failed');
                            }

                            // Element with multiple Element children cleared by textContent = ""
                            const box = document.createElement('div');
                            box.innerHTML = '<span>a</span><b>b</b><i>c</i>';
                            document.body.appendChild(box);
                            box.textContent = '';
                            if (box.childNodes.length !== 0) {
                                throw new Error('bulk clear failed: ' + box.childNodes.length);
                            }

                            // MutationObserver still fires on textContent = ""
                            let moRemoved = 0;
                            const obs = new MutationObserver((recs) => {
                                for (const r of recs) moRemoved += r.removedNodes.length;
                            });
                            box.innerHTML = '<span>x</span><span>y</span>';
                            obs.observe(box, { childList: true });
                            box.textContent = '';
                            const taken = obs.takeRecords();
                            for (const r of taken) moRemoved += r.removedNodes.length;
                            obs.disconnect();
                            if (moRemoved !== 2) throw new Error('MO removed=' + moRemoved);

                            // Descriptor shape, native toString, and harmless non-Node receiver parity
                            const desc = Object.getOwnPropertyDescriptor(Node.prototype, 'textContent');
                            if (!desc || !desc.set || desc.set.length !== 1) {
                                throw new Error('textContent setter desc mismatch');
                            }
                            if (!Function.prototype.toString.call(desc.set).includes('[native code]')) {
                                throw new Error('textContent setter toString mismatch');
                            }
                            const plain = {};
                            desc.set.call(plain, 'ignored');
                            if (plain.textContent !== undefined) {
                                throw new Error('non-Node receiver mutated');
                            }

                            return 'ok';
                        })()
                    `);
                    fr.remove();
                    return out;
                })()
                "#,
            )
            .unwrap();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let tc_fast = TT_TC_FAST_HITS.load(Ordering::Relaxed);
        let tc_fb = TT_TC_FAST_FALLBACKS.load(Ordering::Relaxed);
        let tc_slow = TT_TC_SLOW_HITS.load(Ordering::Relaxed);
        eprintln!(
            "[W16B Iframe textContent] tc_fast={tc_fast} tc_fallback={tc_fb} tc_slow={tc_slow} elapsed={elapsed_ms:.2}ms"
        );
        assert_eq!(res, "ok");
        assert!(
            tc_fast > 10_000,
            "expected >10,000 iframe textContent Fast API hits, got {tc_fast}"
        );
        assert_eq!(tc_fb, 0, "expected 0 Fast API fallbacks, got {tc_fb}");
    }

    #[test]
    fn wave16b_domparser_has_details_and_replace_children_parity_and_bench() {
        let mut vm = boot_full_vm();

        let res = vm
            .eval_string(
                r#"
                (() => {
                    const dp = new DOMParser();

                    // 1. Fast-parse & html5ever-fallback <details> detection
                    const d1 = dp.parseFromString('<details open><summary>S</summary><p>Body</p></details>', 'text/html');
                    if (!d1.querySelector('details') || !d1.querySelector('details').open) {
                        throw new Error('fast-parse details failed');
                    }
                    const d2 = dp.parseFromString('<table><tr><td><details open><summary>T</summary>X</details></td></tr></table>', 'text/html');
                    if (!d2.querySelector('details') || !d2.querySelector('details').open) {
                        throw new Error('fallback-parse details failed');
                    }

                    // 2. Quirks vs standards, doctype, XML contentType, invalid MIME
                    const dq = dp.parseFromString('<div>q</div>', 'text/html');
                    if (dq.compatMode !== 'BackCompat') throw new Error('expected BackCompat: ' + dq.compatMode);
                    const ds = dp.parseFromString('<!DOCTYPE html><div>s</div>', 'text/html');
                    if (ds.compatMode !== 'CSS1Compat' || !ds.doctype || ds.doctype.name !== 'html') {
                        throw new Error('expected CSS1Compat + doctype');
                    }
                    const dx = dp.parseFromString('<root><a/></root>', 'text/xml');
                    if (dx.contentType !== 'text/xml' || dx.documentElement.tagName !== 'root') {
                        throw new Error('XML parse mismatch: ' + dx.contentType);
                    }
                    let badMime = false;
                    try { dp.parseFromString('', 'text/plain'); } catch (e) { badMime = e instanceof TypeError; }
                    if (!badMime) throw new Error('invalid MIME did not throw TypeError');

                    // 3. replaceChildren <= 16 (stack array) and > 16 (100-item ES5) + strings + cross-doc + MO
                    const ul = document.createElement('ul');
                    document.body.appendChild(ul);
                    const small = [];
                    for (let i = 0; i < 8; i++) {
                        const li = document.createElement('li');
                        li.textContent = 's' + i;
                        small.push(li);
                    }
                    ul.replaceChildren(...small);
                    if (ul.children.length !== 8 || ul.firstElementChild.textContent !== 's0') {
                        throw new Error('small replaceChildren failed');
                    }
                    // Mixed string + node fallback
                    const span = document.createElement('span');
                    ul.replaceChildren('hello', span);
                    if (ul.childNodes.length !== 2 || ul.firstChild.nodeType !== 3 || ul.lastChild !== span) {
                        throw new Error('mixed string replaceChildren failed');
                    }

                    // Build 100-item TodoMVC-ES5 style >20KB HTML and benchmark DOMParser + replaceChildren
                    let htmlParts = [];
                    for (let i = 0; i < 100; i++) {
                        htmlParts.push(
                            '<li data-id="' + i + '" class="' + (i % 3 === 0 ? 'completed' : '') + '">'
                            + '<div class="view"><input class="toggle" type="checkbox"' + (i % 3 === 0 ? ' checked' : '') + '>'
                            + '<label>Todo item number ' + i + ' with realistic ES5 template payload</label>'
                            + '<button class="destroy"></button></div></li>'
                        );
                    }
                    const bigHtml = htmlParts.join('');
                    if (bigHtml.length < 15000) throw new Error('payload too small: ' + bigHtml.length);

                    const tDp0 = performance.now();
                    let lastDoc = null;
                    for (let iter = 0; iter < 50; iter++) {
                        lastDoc = dp.parseFromString(bigHtml, 'text/html');
                    }
                    const dpMs = performance.now() - tDp0;
                    if (lastDoc.body.children.length !== 100) {
                        throw new Error('expected 100 li children, got ' + lastDoc.body.children.length);
                    }

                    // Measure replaceChildren with 100 DOMParser-adopted <li> children
                    const tRc0 = performance.now();
                    for (let iter = 0; iter < 50; iter++) {
                        const doc = dp.parseFromString(bigHtml, 'text/html');
                        ul.replaceChildren(...doc.body.children);
                    }
                    const dpRcMs = performance.now() - tRc0;
                    if (ul.children.length !== 100 || ul.firstElementChild.ownerDocument !== document) {
                        throw new Error('adopted replaceChildren ownerDocument/len mismatch');
                    }
                    return 'ok:' + bigHtml.length + ':' + dpMs.toFixed(2) + ':' + dpRcMs.toFixed(2);
                })()
                "#,
            )
            .unwrap();
        eprintln!("[W16B ES5 DOMParser + replaceChildren] {res}");
        assert!(res.starts_with("ok:"), "unexpected result: {res}");
    }

    #[test]
    fn wave21c_c2d_hot_style_restore_css_decl_iframes_and_html_controls() {
        let mut vm = boot_full_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    // 1. Canvas2D @entry hot styles, restore() slot invalidation, long font LRU,
                    //    4-arg fillText, and 1-arg stroke(Path2D).
                    const cv = document.createElement('canvas');
                    cv.width = 120;
                    cv.height = 60;
                    const ctx = cv.getContext('2d');
                    const longFont = '12px -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "Helvetica Neue", Arial, sans-serif';
                    ctx.font = longFont;
                    ctx.font = longFont;
                    ctx.fillStyle = 'rgba(54, 162, 235, 0.5)';
                    ctx.strokeStyle = '#ff6384';
                    ctx.save();
                    ctx.fillStyle = '#00ff00';
                    ctx.strokeStyle = 'rgb(10, 20, 30)';
                    ctx.lineWidth = 3;
                    ctx.globalAlpha = 0.75;
                    ctx.restore();
                    if (ctx.fillStyle !== 'rgba(54, 162, 235, 0.5)' && ctx.fillStyle !== 'rgba(54, 162, 235, 0.50)') {
                        throw new Error('restore fillStyle mismatch: ' + ctx.fillStyle);
                    }
                    if (ctx.strokeStyle !== '#ff6384') {
                        throw new Error('restore strokeStyle mismatch: ' + ctx.strokeStyle);
                    }
                    const p2d = new Path2D();
                    p2d.moveTo(5, 5);
                    p2d.lineTo(100, 45);
                    for (let i = 0; i < 40; i++) {
                        ctx.fillStyle = 'rgba(255, 99, 132, ' + ((i + 1) / 40).toFixed(4) + ')';
                        ctx.stroke(p2d);
                        ctx.fillText('Tick ' + i, 10, 30, 80);
                    }
                    const px = ctx.getImageData(0, 0, 120, 60).data;
                    let nonZero = 0;
                    for (let i = 3; i < px.length; i += 4) if (px[i] > 0) nonZero++;
                    if (nonZero === 0) throw new Error('expected painted pixels from stroke(Path2D) + fillText4');

                    // 2. Shared CSSStyleDeclaration ObjectTemplate across top + sequential iframes,
                    //    plus overflow/flex shorthand canonicalization parity.
                    const d0 = document.createElement('div');
                    d0.style.color = 'red';
                    d0.style.overflow = 'hidden auto';
                    d0.style.flex = '1 0 auto';
                    if (!(d0.style instanceof CSSStyleDeclaration)) throw new Error('top CSSStyleDeclaration instanceof');
                    if (d0.style.overflowX !== 'hidden' || d0.style.overflowY !== 'auto') {
                        throw new Error('overflow shorthand mismatch: ' + d0.style.overflowX + '/' + d0.style.overflowY);
                    }
                    d0.style.overflow = 'overlay';
                    if (d0.style.overflowX !== 'hidden') throw new Error('invalid overflow overlay must be ignored');
                    if (d0.style.flexGrow !== '1' || d0.style.flexShrink !== '0' || d0.style.flexBasis !== 'auto') {
                        throw new Error('flex shorthand mismatch: ' + d0.style.flex);
                    }
                    for (let k = 0; k < 3; k++) {
                        const fr = document.createElement('iframe');
                        document.body.appendChild(fr);
                        const ok = fr.contentWindow.eval(`
                            (() => {
                                const el = document.createElement('div');
                                el.style.opacity = '0.5';
                                el.style['background-color'] = 'rgb(1, 2, 3)';
                                if (!(el.style instanceof CSSStyleDeclaration)) throw new Error('iframe CSSStyleDeclaration instanceof');
                                if (Object.getPrototypeOf(el.style) !== CSSStyleDeclaration.prototype) throw new Error('iframe proto mismatch');
                                if (el.style.opacity !== '0.5' || el.style.backgroundColor !== 'rgb(1, 2, 3)') throw new Error('iframe style write mismatch');
                                return true;
                            })()
                        `);
                        if (!ok) throw new Error('iframe style check failed');
                        fr.remove();
                    }

                    // 3. HTMLInputElement value/selectionDirection + reflect plain-attr writes.
                    const inp = document.createElement('input');
                    inp.type = 'TEXT';
                    if (inp.type !== 'text') throw new Error('inp.type mismatch: ' + inp.type);
                    inp.value = 'hello world';
                    if (inp.value !== 'hello world') throw new Error('inp.value mismatch');
                    if (inp.selectionStart !== 11 || inp.selectionEnd !== 11 || inp.selectionDirection !== 'none') {
                        throw new Error('selection mismatch: ' + inp.selectionStart + '/' + inp.selectionEnd + '/' + inp.selectionDirection);
                    }
                    inp.setSelectionRange(2, 7, 'backward');
                    if (inp.selectionStart !== 2 || inp.selectionEnd !== 7 || inp.selectionDirection !== 'backward') {
                        throw new Error('setSelectionRange mismatch');
                    }
                    inp.value = 'reset';
                    if (inp.selectionDirection !== 'none' || inp.selectionStart !== 5) {
                        throw new Error('value reset did not reset selectionDirection to none');
                    }
                    inp.title = 'Todo title';
                    inp.placeholder = 'What needs to be done?';
                    inp.tabIndex = 3;
                    if (inp.getAttribute('title') !== 'Todo title' || inp.title !== 'Todo title'
                        || inp.getAttribute('placeholder') !== 'What needs to be done?'
                        || inp.tabIndex !== 3) {
                        throw new Error('reflect plain attr write/read mismatch');
                    }
                    const btn = document.createElement('button');
                    btn.setAttribute('type', 'RESET');
                    if (btn.type !== 'reset') throw new Error('button.type enum mismatch: ' + btn.type);
                    const im = document.createElement('img');
                    im.setAttribute('crossorigin', 'USE-CREDENTIALS');
                    if (im.crossOrigin !== 'use-credentials') throw new Error('img.crossOrigin mismatch');
                    return 'ok:' + nonZero;
                })()
                "#,
            )
            .unwrap();
        assert!(res.starts_with("ok:"), "unexpected result: {res}");
    }

    #[test]
    fn wave24b_iframe_shadow_template_canvas_fast_api_clear_rect_scale_and_fill_rule() {
        let _guard = C2D_COUNTER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut vm = boot_full_vm();

        let setup = vm
            .eval_string(
                r#"
                (() => {
                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    globalThis.__w24b_fr = fr;
                    return fr.contentWindow.eval(`
                        (() => {
                            const tmpl = document.createElement('template');
                            tmpl.innerHTML = '<canvas width="200" height="120"></canvas>';
                            const hosts = [];
                            const ctxs = [];
                            for (let i = 0; i < 8; i++) {
                                const host = document.createElement('div');
                                const sr = host.attachShadow({ mode: 'open' });
                                sr.appendChild(tmpl.content.cloneNode(true));
                                document.body.appendChild(host);
                                const cv = sr.querySelector('canvas');
                                const ctx = cv.getContext('2d');
                                hosts.push(host);
                                ctxs.push(ctx);
                            }
                            if (!(ctxs[0] instanceof CanvasRenderingContext2D)) {
                                throw new Error('shadow iframe ctx instanceof failed');
                            }
                            // Test fill('evenodd') + clip('evenodd') + clearRect under scale(2, 2)
                            const c0 = ctxs[0];
                            c0.save();
                            c0.beginPath();
                            c0.rect(0, 0, 100, 60);
                            c0.rect(20, 10, 60, 40);
                            c0.fillStyle = 'rgb(255, 0, 0)';
                            c0.fill('evenodd');
                            const hole = c0.getImageData(50, 30, 1, 1).data;
                            const ring = c0.getImageData(10, 30, 1, 1).data;
                            if (hole[3] !== 0 || ring[0] !== 255 || ring[3] !== 255) {
                                throw new Error('fill evenodd mismatch: hole=' + hole[3] + ' ring=' + ring[0]);
                            }
                            c0.restore();

                            c0.save();
                            c0.scale(2, 2);
                            c0.clearRect(0, 0, 100, 60);
                            c0.restore();
                            const cleared = c0.getImageData(10, 30, 1, 1).data;
                            if (cleared[3] !== 0) {
                                throw new Error('scale(2,2) clearRect did not clear pixel');
                            }

                            function drawSeries(ctx) {
                                ctx.save();
                                ctx.scale(2, 2);
                                ctx.clearRect(0, 0, 100, 60);
                                ctx.strokeStyle = '#336699';
                                ctx.fillStyle = 'rgba(51, 102, 153, 0.25)';
                                ctx.lineWidth = 1;
                                ctx.beginPath();
                                ctx.moveTo(2, 30);
                                for (let p = 1; p < 60; p++) {
                                    ctx.lineTo(2 + p * 1.5, 30 + ((p * 7) % 13) - 6);
                                }
                                ctx.stroke();
                                ctx.beginPath();
                                ctx.rect(4, 10, 90, 40);
                                ctx.clip('nonzero');
                                ctx.fill('evenodd');
                                ctx.restore();
                            }
                            globalThis.__w24b_ctxs = ctxs;
                            globalThis.__w24b_draw = drawSeries;
                            for (let it = 0; it < 200; it++) {
                                for (let i = 0; i < ctxs.length; i++) drawSeries(ctxs[i]);
                            }
                            return 'ready';
                        })()
                    `);
                })()
                "#,
            )
            .unwrap();
        assert_eq!(setup, "ready");

        C2D_PATH_FAST_HITS.store(0, Ordering::Relaxed);
        C2D_PATH_SLOW_HITS.store(0, Ordering::Relaxed);
        C2D_DRAW_FAST_HITS.store(0, Ordering::Relaxed);
        C2D_DRAW_SLOW_HITS.store(0, Ordering::Relaxed);
        let run = vm
            .eval_string(
                r#"
                __w24b_fr.contentWindow.eval(`
                    (() => {
                        for (let it = 0; it < 40; it++) {
                            for (let i = 0; i < __w24b_ctxs.length; i++) __w24b_draw(__w24b_ctxs[i]);
                        }
                        return 'done';
                    })()
                `)
                "#,
            )
            .unwrap();
        let pf = C2D_PATH_FAST_HITS.load(Ordering::Relaxed);
        let ps = C2D_PATH_SLOW_HITS.load(Ordering::Relaxed);
        let df = C2D_DRAW_FAST_HITS.load(Ordering::Relaxed);
        let ds = C2D_DRAW_SLOW_HITS.load(Ordering::Relaxed);
        let verify = vm
            .eval_string(
                r#"
                __w24b_fr.contentWindow.eval(`
                    (() => {
                        const d = __w24b_ctxs[0].getImageData(0, 0, 200, 120).data;
                        let lit = 0;
                        for (let i = 3; i < d.length; i += 4) if (d[i] > 0) lit++;
                        return 'ok:' + lit;
                    })()
                `)
                "#,
            )
            .unwrap();
        eprintln!(
            "[W24B Shadow+Template Iframe Canvas] run={run} verify={verify} path_fast={pf} path_slow={ps} draw_fast={df} draw_slow={ds}"
        );
        assert_eq!(run, "done");
        assert!(
            verify.starts_with("ok:") && verify != "ok:0",
            "unexpected {verify}"
        );
        assert!(
            pf > 10_000,
            "expected shadow+template iframe path Fast API hits, got pf={pf} ps={ps}"
        );
        assert_eq!(
            ps, 0,
            "expected 0 path slow hits on shadow+template iframe canvas, got {ps}"
        );
        assert!(
            df > 1_000,
            "expected shadow+template iframe draw Fast API hits, got df={df} ds={ds}"
        );
        assert_eq!(
            ds, 0,
            "expected 0 draw slow hits on shadow+template iframe canvas, got {ds}"
        );
    }
}
