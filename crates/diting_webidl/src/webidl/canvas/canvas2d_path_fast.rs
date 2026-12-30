//! Extra V8 158 `Type::Void` Fast API callbacks for Canvas2D path/draw ops
//! (`arcTo`, `ellipse` 7/8-arg, `strokeRect`, `transform`) plus external-ref
//! registration helper so `canvas2d_fast_api.rs` stays under the 1,500-line cap.

use v8::Local;

use super::canvas2d_circle::try_fast_stroke_rect_native;
use super::canvas2d_clip::C2dClip;
use super::canvas2d_fast_api::{
    exec_fast_mat, exec_fast_path_cmd, read_color_prop_cached, read_f64_istr,
};
use super::canvas2d_gpu::{ensure_cpu_synced, try_gpu_stroke_rect};
use super::canvas2d_raster::{
    BlendStyle, c2d_ab_of, c2d_id_fast, c2d_id_of, c2d_state, js_round, mark_c2d_dirty_native,
    stamp_seg, tp_pt, with_c2d_native,
};
use super::path2d::C2dPathCmd;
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
    ccw: bool,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        fast_c2d_ellipse_inner(recv, x, y, rx, ry, rot, s, e, ccw, unsafe { &*options });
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

static INFO_7F64_BOOL: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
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
        v8::fast_api::Type::Bool.as_info(),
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
        &INFO_7F64_BOOL.0,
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
