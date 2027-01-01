//! Fast analytic full-circle path capture and exact span-based fill/stroke
//! rasterization for `CanvasRenderingContext2D`.
//!
//! Eliminates 64-vertex tessellation (`UNIT_CIRCLE_64`), scanline edge sorting,
//! and 64-pass `stamp_seg` loops on `beginPath(); arc(x, y, r, 0, 2π);
//! closePath(); fill(); stroke();` workloads (e.g. Chart.js scatter plots).

#[path = "canvas2d_blend.rs"]
pub(super) mod blend;

use std::cell::Cell;

use self::blend::{
    BlendLutSpanPainter, CircleSpanPainter, FastBlend255SpanPainter, OpaqueSpanPainter,
};
use super::canvas2d_clip::{
    C2dClip, clear_polys_clipped, clear_rect_device_clipped, fill_polys_clipped,
    fill_rect_device_clipped, fill_subs_aligned_painter, fill_subs_clipped_ref,
};
pub(crate) use super::canvas2d_draw::NativeStyleSnap;
pub(super) use super::canvas2d_draw::{pop_restore_native_style_snap, push_native_style_snap};
use super::canvas2d_gpu::materialize_deferred_p2d_native;
use super::canvas2d_raster::{
    BlendStyle, BlendStyleRef, NativeC2dState, c2d_clear_rect_unclipped, js_round,
    resolve_cached_blend, resolve_cached_blend_entry, tp_pt, with_c2d_native_mut,
};
pub(crate) use super::canvas2d_stroke::stamp_seg_prepared;
pub(super) use super::canvas2d_stroke::{stamp_seg_painter, stroke_subs_painter, stroke_subs_ref};

/// Analytic representation of a standalone full-circle `arc(cx, cy, r, s, e, ccw)`
/// path prior to materialization into `NativePath2D`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FastCircle {
    pub(crate) cx: f64,
    pub(crate) cy: f64,
    pub(crate) r: f64,
    pub(crate) start: f64,
    pub(crate) end: f64,
    pub(crate) ccw: bool,
    pub(crate) closed: bool,
}

/// Returns `true` when `arc(x, y, r, start, end, ccw)` describes a full `2π` circle.
#[inline]
pub(crate) fn is_full_circle_arc(r: f64, start: f64, end: f64, ccw: bool) -> bool {
    if r < 0.0 {
        return false;
    }
    let sweep = if !ccw { end - start } else { start - end };
    sweep >= std::f64::consts::TAU - 1e-6
}

/// Returns `true` when `m` is axis-aligned with uniform scale (`|m[0]| == |m[3]|`).
#[inline]
pub(crate) fn is_uniform_axis_aligned(m: [f64; 6]) -> bool {
    m[1] == 0.0 && m[2] == 0.0 && (m[0].abs() - m[3].abs()).abs() <= 1e-6
}

#[inline(always)]
fn is_aligned_full_buf(store: &[Cell<u8>], w: i32, h: i32) -> bool {
    let stride = (w as usize).saturating_mul(4);
    stride > 0
        && store.len() >= (h as usize).saturating_mul(stride)
        && ((store.as_ptr() as usize) & 3) == 0
}

#[inline(always)]
fn clamp_x<const UNCLIPPED: bool>(x: f64, bx0_f: f64, bx1_f: f64) -> i32 {
    if UNCLIPPED {
        x.ceil() as i32
    } else {
        x.ceil().clamp(bx0_f, bx1_f) as i32
    }
}

struct CircleGeom {
    py0: i32,
    py1: i32,
    stride: usize,
    tcx_m: f64,
    tcy: f64,
    dy: f64,
    bx0_f: f64,
    bx1_f: f64,
    unclipped_x: bool,
    sym_sum: Option<i32>,
    tr: f64,
    r_outer: f64,
}

#[cfg_attr(not(debug_assertions), inline(always))]
#[allow(clippy::too_many_arguments)]
fn fill_circle_rows_band<const UNCLIPPED: bool, P: CircleSpanPainter>(
    base_ptr: *mut u8,
    g: &CircleGeom,
    py0: i32,
    py1: i32,
    dy0: f64,
    r2: f64,
    painter: &P,
) -> bool {
    let (stride, tcx_m, bx0_f, bx1_f) = (g.stride, g.tcx_m, g.bx0_f, g.bx1_f);
    // Exact vertical mirror symmetry when `2 * tcy` is an integer and `py0 + py1 == sym_sum`:
    // `dy(py_m) == -dy(py)` bit-for-bit, cutting `sqrt` work in half with zero overdraw.
    if let Some(sym_sum) = g.sym_sum
        && py0 < py1
        && py0 + py1 == sym_sum
    {
        let half_end = (py0 + py1 - 1) >> 1;
        let has_mid = ((py1 - py0) & 1) == 0;
        let mut row_top = unsafe { base_ptr.add((py0 as usize) * stride) };
        let mut row_bot = unsafe { base_ptr.add((py1 as usize) * stride) };
        let (mut touched, mut py, mut dy) = (false, py0, dy0);
        #[cfg(target_arch = "aarch64")]
        if py < half_end {
            unsafe {
                use std::arch::aarch64::*;
                let (v_r2, v_tcx_m, v_zero, v_two) = (
                    vdupq_n_f64(r2),
                    vdupq_n_f64(tcx_m),
                    vdupq_n_f64(0.0),
                    vdupq_n_f64(2.0),
                );
                let (v_bx0, v_bx1) = if !UNCLIPPED {
                    (vdupq_n_f64(bx0_f), vdupq_n_f64(bx1_f))
                } else {
                    (v_zero, v_zero)
                };
                let dy_pair = [dy, dy + 1.0];
                let mut v_dy = vld1q_f64(dy_pair.as_ptr());
                let mut v_dx =
                    vsqrtq_f64(vmaxq_f64(vsubq_f64(v_r2, vmulq_f64(v_dy, v_dy)), v_zero));
                let paint_pair =
                    |rt: *mut u8, rb: *mut u8, v_dx: float64x2_t, touched: &mut bool| {
                        let v_lo = vsubq_f64(v_tcx_m, v_dx);
                        let v_hi = vaddq_f64(v_tcx_m, v_dx);
                        let (i0, i1) = if UNCLIPPED {
                            (vcvtpq_s64_f64(v_lo), vcvtpq_s64_f64(v_hi))
                        } else {
                            let c0 = vminq_f64(vmaxq_f64(vrndpq_f64(v_lo), v_bx0), v_bx1);
                            let c1 = vminq_f64(vmaxq_f64(vrndpq_f64(v_hi), v_bx0), v_bx1);
                            (vcvtq_s64_f64(c0), vcvtq_s64_f64(c1))
                        };
                        let packed = vreinterpretq_u64_s32(vuzp1q_s32(
                            vreinterpretq_s32_s64(i0),
                            vreinterpretq_s32_s64(i1),
                        ));
                        let lo_pair = vgetq_lane_u64::<0>(packed);
                        let hi_pair = vgetq_lane_u64::<1>(packed);
                        let (px0a, px0b) = (lo_pair as i32, (lo_pair >> 32) as i32);
                        let (px1a, px1b) = (hi_pair as i32, (hi_pair >> 32) as i32);
                        if px0a < px1a {
                            let off = (px0a as usize) * 4;
                            let n = (px1a - px0a) as usize;
                            painter.paint_span(rt.add(off), n);
                            painter.paint_span(rb.add(off), n);
                            *touched = true;
                        }
                        if px0b < px1b {
                            let off = (px0b as usize) * 4;
                            let n = (px1b - px0b) as usize;
                            painter.paint_span(rt.add(stride + off), n);
                            painter.paint_span(rb.sub(stride).add(off), n);
                            *touched = true;
                        }
                    };
                while py + 2 < half_end {
                    v_dy = vaddq_f64(v_dy, v_two);
                    let next_dx =
                        vsqrtq_f64(vmaxq_f64(vsubq_f64(v_r2, vmulq_f64(v_dy, v_dy)), v_zero));
                    paint_pair(row_top, row_bot, v_dx, &mut touched);
                    row_top = row_top.add(stride * 2);
                    row_bot = row_bot.sub(stride * 2);
                    py += 2;
                    v_dx = next_dx;
                }
                paint_pair(row_top, row_bot, v_dx, &mut touched);
                row_top = row_top.add(stride * 2);
                row_bot = row_bot.sub(stride * 2);
                py += 2;
                dy = vgetq_lane_f64::<0>(v_dy) + 2.0;
            }
        }
        while py <= half_end {
            let rem = r2 - dy * dy;
            dy += 1.0;
            if rem > 0.0 {
                let dx = rem.sqrt();
                let px0 = clamp_x::<UNCLIPPED>(tcx_m - dx, bx0_f, bx1_f);
                let px1 = clamp_x::<UNCLIPPED>(tcx_m + dx, bx0_f, bx1_f);
                if px0 < px1 {
                    let off = (px0 as usize) * 4;
                    let n = (px1 - px0) as usize;
                    unsafe {
                        painter.paint_span(row_top.add(off), n);
                        painter.paint_span(row_bot.add(off), n);
                    }
                    touched = true;
                }
            }
            row_top = unsafe { row_top.add(stride) };
            row_bot = unsafe { row_bot.sub(stride) };
            py += 1;
        }
        if has_mid {
            let rem = r2 - dy * dy;
            if rem > 0.0 {
                let dx = rem.sqrt();
                let px0 = clamp_x::<UNCLIPPED>(tcx_m - dx, bx0_f, bx1_f);
                let px1 = clamp_x::<UNCLIPPED>(tcx_m + dx, bx0_f, bx1_f);
                if px0 < px1 {
                    unsafe {
                        painter.paint_span(row_top.add((px0 as usize) * 4), (px1 - px0) as usize);
                    }
                    touched = true;
                }
            }
        }
        return touched;
    }

    let mut row_ptr = unsafe { base_ptr.add((py0 as usize) * stride) };
    let (mut touched, mut py, mut dy) = (false, py0, dy0);
    #[cfg(target_arch = "aarch64")]
    if py < py1 {
        unsafe {
            use std::arch::aarch64::*;
            let (v_r2, v_tcx_m, v_zero, v_two) = (
                vdupq_n_f64(r2),
                vdupq_n_f64(tcx_m),
                vdupq_n_f64(0.0),
                vdupq_n_f64(2.0),
            );
            let (v_bx0, v_bx1) = if !UNCLIPPED {
                (vdupq_n_f64(bx0_f), vdupq_n_f64(bx1_f))
            } else {
                (v_zero, v_zero)
            };
            let dy_pair = [dy, dy + 1.0];
            let mut v_dy = vld1q_f64(dy_pair.as_ptr());
            let mut v_dx = vsqrtq_f64(vmaxq_f64(vsubq_f64(v_r2, vmulq_f64(v_dy, v_dy)), v_zero));
            let paint_pair = |rp: *mut u8, v_dx: float64x2_t, touched: &mut bool| {
                let v_lo = vsubq_f64(v_tcx_m, v_dx);
                let v_hi = vaddq_f64(v_tcx_m, v_dx);
                let (i0, i1) = if UNCLIPPED {
                    (vcvtpq_s64_f64(v_lo), vcvtpq_s64_f64(v_hi))
                } else {
                    let c0 = vminq_f64(vmaxq_f64(vrndpq_f64(v_lo), v_bx0), v_bx1);
                    let c1 = vminq_f64(vmaxq_f64(vrndpq_f64(v_hi), v_bx0), v_bx1);
                    (vcvtq_s64_f64(c0), vcvtq_s64_f64(c1))
                };
                let packed = vreinterpretq_u64_s32(vuzp1q_s32(
                    vreinterpretq_s32_s64(i0),
                    vreinterpretq_s32_s64(i1),
                ));
                let lo_pair = vgetq_lane_u64::<0>(packed);
                let hi_pair = vgetq_lane_u64::<1>(packed);
                let (px0a, px0b) = (lo_pair as i32, (lo_pair >> 32) as i32);
                let (px1a, px1b) = (hi_pair as i32, (hi_pair >> 32) as i32);
                if px0a < px1a {
                    painter.paint_span(rp.add((px0a as usize) * 4), (px1a - px0a) as usize);
                    *touched = true;
                }
                if px0b < px1b {
                    painter
                        .paint_span(rp.add(stride + (px0b as usize) * 4), (px1b - px0b) as usize);
                    *touched = true;
                }
            };
            while py + 2 < py1 {
                v_dy = vaddq_f64(v_dy, v_two);
                let next_dx = vsqrtq_f64(vmaxq_f64(vsubq_f64(v_r2, vmulq_f64(v_dy, v_dy)), v_zero));
                paint_pair(row_ptr, v_dx, &mut touched);
                row_ptr = row_ptr.add(stride * 2);
                py += 2;
                v_dx = next_dx;
            }
            paint_pair(row_ptr, v_dx, &mut touched);
            row_ptr = row_ptr.add(stride * 2);
            py += 2;
            dy = vgetq_lane_f64::<0>(v_dy) + 2.0;
        }
    }
    while py <= py1 {
        let rem = r2 - dy * dy;
        dy += 1.0;
        if rem > 0.0 {
            let dx = rem.sqrt();
            let px0 = clamp_x::<UNCLIPPED>(tcx_m - dx, bx0_f, bx1_f);
            let px1 = clamp_x::<UNCLIPPED>(tcx_m + dx, bx0_f, bx1_f);
            if px0 < px1 {
                unsafe {
                    painter.paint_span(row_ptr.add((px0 as usize) * 4), (px1 - px0) as usize);
                }
                touched = true;
            }
        }
        row_ptr = unsafe { row_ptr.add(stride) };
        py += 1;
    }
    touched
}

#[cfg_attr(not(debug_assertions), inline(always))]
fn stroke_circle_rows_32<const UNCLIPPED: bool, P: CircleSpanPainter>(
    base_ptr: *mut u8,
    g: &CircleGeom,
    r_outer2: f64,
    r_inner: f64,
    r_inner2: f64,
    painter: &P,
) -> bool {
    if r_inner2 <= 0.0 {
        return fill_circle_rows_band::<UNCLIPPED, P>(
            base_ptr, g, g.py0, g.py1, g.dy, r_outer2, painter,
        );
    }
    let tcy = g.tcy;
    let mut mid0 = ((tcy - r_inner - 0.5).ceil() as i32).max(g.py0);
    let mut mid1 = ((tcy + r_inner - 0.5).floor() as i32).min(g.py1);
    while mid0 <= mid1 {
        let d = g.dy + (mid0 - g.py0) as f64;
        if d * d < r_inner2 {
            break;
        }
        mid0 += 1;
    }
    while mid1 >= mid0 {
        let d = g.dy + (mid1 - g.py0) as f64;
        if d * d < r_inner2 {
            break;
        }
        mid1 -= 1;
    }
    if mid0 > mid1 {
        return fill_circle_rows_band::<UNCLIPPED, P>(
            base_ptr, g, g.py0, g.py1, g.dy, r_outer2, painter,
        );
    }
    let (stride, tcx_m, bx0_f, bx1_f) = (g.stride, g.tcx_m, g.bx0_f, g.bx1_f);
    let mut touched = false;

    // Exact vertical mirror symmetry when `2 * tcy` is an integer and both outer/inner
    // bands are symmetric: mirrors top cap -> bottom cap and top half of ring -> bottom half!
    if let Some(sym_sum) = g.sym_sum
        && g.py0 + g.py1 == sym_sum
        && mid0 + mid1 == sym_sum
    {
        // 1. Mirror top cap `[g.py0..mid0)` onto bottom cap `(mid1..=g.py1]` in one pass.
        if g.py0 < mid0 {
            let mut rt = unsafe { base_ptr.add((g.py0 as usize) * stride) };
            let mut rb = unsafe { base_ptr.add((g.py1 as usize) * stride) };
            let mut dy = g.dy;
            for _ in g.py0..mid0 {
                let rem = r_outer2 - dy * dy;
                dy += 1.0;
                if rem > 0.0 {
                    let dx = rem.sqrt();
                    let px0 = clamp_x::<UNCLIPPED>(tcx_m - dx, bx0_f, bx1_f);
                    let px1 = clamp_x::<UNCLIPPED>(tcx_m + dx, bx0_f, bx1_f);
                    if px0 < px1 {
                        let off = (px0 as usize) * 4;
                        let n = (px1 - px0) as usize;
                        unsafe {
                            painter.paint_span(rt.add(off), n);
                            painter.paint_span(rb.add(off), n);
                        }
                        touched = true;
                    }
                }
                rt = unsafe { rt.add(stride) };
                rb = unsafe { rb.sub(stride) };
            }
        }
        // 2. Mirror top half of ring `[mid0..=half_end]` onto bottom half.
        let half_end = (mid0 + mid1 - 1) >> 1;
        let has_mid = ((mid1 - mid0) & 1) == 0;
        let mut rt = unsafe { base_ptr.add((mid0 as usize) * stride) };
        let mut rb = unsafe { base_ptr.add((mid1 as usize) * stride) };
        let mut py = mid0;
        let mut dy = g.dy + (mid0 - g.py0) as f64;
        #[cfg(target_arch = "aarch64")]
        if py < half_end {
            unsafe {
                use std::arch::aarch64::*;
                let r2_pair = [r_outer2, r_inner2];
                let (v_r2, v_tcx_m, v_two) = (
                    vld1q_f64(r2_pair.as_ptr()),
                    vdupq_n_f64(tcx_m),
                    vdupq_n_f64(2.0),
                );
                let (v_bx0, v_bx1) = if !UNCLIPPED {
                    (vdupq_n_f64(bx0_f), vdupq_n_f64(bx1_f))
                } else {
                    (v_two, v_two)
                };
                let dy_init = [dy, dy + 1.0];
                let mut v_dy = vld1q_f64(dy_init.as_ptr());
                let v_dy2 = vmulq_f64(v_dy, v_dy);
                let mut v_dx0 = vsqrtq_f64(vsubq_f64(v_r2, vdupq_laneq_f64::<0>(v_dy2)));
                let mut v_dx1 = vsqrtq_f64(vsubq_f64(v_r2, vdupq_laneq_f64::<1>(v_dy2)));
                let to_i64 = |v: float64x2_t| -> int64x2_t {
                    if UNCLIPPED {
                        vcvtpq_s64_f64(v)
                    } else {
                        vcvtq_s64_f64(vminq_f64(vmaxq_f64(vrndpq_f64(v), v_bx0), v_bx1))
                    }
                };
                let paint_mirror =
                    |r_top: *mut u8, r_bot: *mut u8, v_dx: float64x2_t, touched: &mut bool| {
                        let il = to_i64(vsubq_f64(v_tcx_m, v_dx));
                        let ir = to_i64(vaddq_f64(v_tcx_m, v_dx));
                        let p = vreinterpretq_u64_s32(vuzp1q_s32(
                            vreinterpretq_s32_s64(il),
                            vreinterpretq_s32_s64(ir),
                        ));
                        let (lp, rp) = (vgetq_lane_u64::<0>(p), vgetq_lane_u64::<1>(p));
                        let (lo, li, ro, ri) =
                            (lp as i32, (lp >> 32) as i32, rp as i32, (rp >> 32) as i32);
                        if lo < li {
                            let off = (lo as usize) * 4;
                            let n = (li - lo) as usize;
                            painter.paint_ring_span(r_top.add(off), n);
                            painter.paint_ring_span(r_bot.add(off), n);
                            *touched = true;
                        }
                        if ri < ro {
                            let off = (ri as usize) * 4;
                            let n = (ro - ri) as usize;
                            painter.paint_ring_span(r_top.add(off), n);
                            painter.paint_ring_span(r_bot.add(off), n);
                            *touched = true;
                        }
                    };
                while py + 2 < half_end {
                    v_dy = vaddq_f64(v_dy, v_two);
                    let v_dy2 = vmulq_f64(v_dy, v_dy);
                    let next_dx0 = vsqrtq_f64(vsubq_f64(v_r2, vdupq_laneq_f64::<0>(v_dy2)));
                    let next_dx1 = vsqrtq_f64(vsubq_f64(v_r2, vdupq_laneq_f64::<1>(v_dy2)));
                    paint_mirror(rt, rb, v_dx0, &mut touched);
                    paint_mirror(rt.add(stride), rb.sub(stride), v_dx1, &mut touched);
                    rt = rt.add(stride * 2);
                    rb = rb.sub(stride * 2);
                    py += 2;
                    v_dx0 = next_dx0;
                    v_dx1 = next_dx1;
                }
                paint_mirror(rt, rb, v_dx0, &mut touched);
                paint_mirror(rt.add(stride), rb.sub(stride), v_dx1, &mut touched);
                rt = rt.add(stride * 2);
                rb = rb.sub(stride * 2);
                py += 2;
                dy = vgetq_lane_f64::<0>(v_dy) + 2.0;
            }
        }
        while py <= half_end {
            let dy2 = dy * dy;
            dy += 1.0;
            let dx_out = (r_outer2 - dy2).sqrt();
            let dx_in = (r_inner2 - dy2).sqrt();
            let lo = clamp_x::<UNCLIPPED>(tcx_m - dx_out, bx0_f, bx1_f);
            let li = clamp_x::<UNCLIPPED>(tcx_m - dx_in, bx0_f, bx1_f);
            let ri = clamp_x::<UNCLIPPED>(tcx_m + dx_in, bx0_f, bx1_f);
            let ro = clamp_x::<UNCLIPPED>(tcx_m + dx_out, bx0_f, bx1_f);
            if lo < li {
                let off = (lo as usize) * 4;
                let n = (li - lo) as usize;
                unsafe {
                    painter.paint_ring_span(rt.add(off), n);
                    painter.paint_ring_span(rb.add(off), n);
                }
                touched = true;
            }
            if ri < ro {
                let off = (ri as usize) * 4;
                let n = (ro - ri) as usize;
                unsafe {
                    painter.paint_ring_span(rt.add(off), n);
                    painter.paint_ring_span(rb.add(off), n);
                }
                touched = true;
            }
            rt = unsafe { rt.add(stride) };
            rb = unsafe { rb.sub(stride) };
            py += 1;
        }
        if has_mid {
            let dy2 = dy * dy;
            let dx_out = (r_outer2 - dy2).sqrt();
            let dx_in = (r_inner2 - dy2).sqrt();
            let lo = clamp_x::<UNCLIPPED>(tcx_m - dx_out, bx0_f, bx1_f);
            let li = clamp_x::<UNCLIPPED>(tcx_m - dx_in, bx0_f, bx1_f);
            let ri = clamp_x::<UNCLIPPED>(tcx_m + dx_in, bx0_f, bx1_f);
            let ro = clamp_x::<UNCLIPPED>(tcx_m + dx_out, bx0_f, bx1_f);
            if lo < li {
                unsafe { painter.paint_ring_span(rt.add((lo as usize) * 4), (li - lo) as usize) };
                touched = true;
            }
            if ri < ro {
                unsafe { painter.paint_ring_span(rt.add((ri as usize) * 4), (ro - ri) as usize) };
                touched = true;
            }
        }
        return touched;
    }

    if g.py0 < mid0 {
        touched |= fill_circle_rows_band::<UNCLIPPED, P>(
            base_ptr,
            g,
            g.py0,
            mid0 - 1,
            g.dy,
            r_outer2,
            painter,
        );
    }
    let mut row_ptr = unsafe { base_ptr.add((mid0 as usize) * stride) };
    let mut py = mid0;
    let mut dy = g.dy + (mid0 - g.py0) as f64;
    #[cfg(target_arch = "aarch64")]
    if py < mid1 {
        unsafe {
            use std::arch::aarch64::*;
            let r2_pair = [r_outer2, r_inner2];
            let (v_r2, v_tcx_m, v_two) = (
                vld1q_f64(r2_pair.as_ptr()),
                vdupq_n_f64(tcx_m),
                vdupq_n_f64(2.0),
            );
            let (v_bx0, v_bx1) = if !UNCLIPPED {
                (vdupq_n_f64(bx0_f), vdupq_n_f64(bx1_f))
            } else {
                (v_two, v_two)
            };
            let dy_init = [dy, dy + 1.0];
            let mut v_dy = vld1q_f64(dy_init.as_ptr());
            let v_dy2 = vmulq_f64(v_dy, v_dy);
            let mut v_dx0 = vsqrtq_f64(vsubq_f64(v_r2, vdupq_laneq_f64::<0>(v_dy2)));
            let mut v_dx1 = vsqrtq_f64(vsubq_f64(v_r2, vdupq_laneq_f64::<1>(v_dy2)));
            let to_i64 = |v: float64x2_t| -> int64x2_t {
                if UNCLIPPED {
                    vcvtpq_s64_f64(v)
                } else {
                    vcvtq_s64_f64(vminq_f64(vmaxq_f64(vrndpq_f64(v), v_bx0), v_bx1))
                }
            };
            let paint_row = |row: *mut u8, v_dx: float64x2_t, touched: &mut bool| {
                let il = to_i64(vsubq_f64(v_tcx_m, v_dx));
                let ir = to_i64(vaddq_f64(v_tcx_m, v_dx));
                let p = vreinterpretq_u64_s32(vuzp1q_s32(
                    vreinterpretq_s32_s64(il),
                    vreinterpretq_s32_s64(ir),
                ));
                let (lp, rp) = (vgetq_lane_u64::<0>(p), vgetq_lane_u64::<1>(p));
                let (lo, li, ro, ri) = (lp as i32, (lp >> 32) as i32, rp as i32, (rp >> 32) as i32);
                if lo < li {
                    painter.paint_ring_span(row.add((lo as usize) * 4), (li - lo) as usize);
                    *touched = true;
                }
                if ri < ro {
                    painter.paint_ring_span(row.add((ri as usize) * 4), (ro - ri) as usize);
                    *touched = true;
                }
            };
            while py + 2 < mid1 {
                v_dy = vaddq_f64(v_dy, v_two);
                let v_dy2 = vmulq_f64(v_dy, v_dy);
                let next_dx0 = vsqrtq_f64(vsubq_f64(v_r2, vdupq_laneq_f64::<0>(v_dy2)));
                let next_dx1 = vsqrtq_f64(vsubq_f64(v_r2, vdupq_laneq_f64::<1>(v_dy2)));
                paint_row(row_ptr, v_dx0, &mut touched);
                paint_row(row_ptr.add(stride), v_dx1, &mut touched);
                row_ptr = row_ptr.add(stride * 2);
                py += 2;
                v_dx0 = next_dx0;
                v_dx1 = next_dx1;
            }
            paint_row(row_ptr, v_dx0, &mut touched);
            paint_row(row_ptr.add(stride), v_dx1, &mut touched);
            row_ptr = row_ptr.add(stride * 2);
            py += 2;
            dy = vgetq_lane_f64::<0>(v_dy) + 2.0;
        }
    }
    while py <= mid1 {
        let dy2 = dy * dy;
        dy += 1.0;
        let dx_out = (r_outer2 - dy2).sqrt();
        let dx_in = (r_inner2 - dy2).sqrt();
        let lo = clamp_x::<UNCLIPPED>(tcx_m - dx_out, bx0_f, bx1_f);
        let li = clamp_x::<UNCLIPPED>(tcx_m - dx_in, bx0_f, bx1_f);
        let ri = clamp_x::<UNCLIPPED>(tcx_m + dx_in, bx0_f, bx1_f);
        let ro = clamp_x::<UNCLIPPED>(tcx_m + dx_out, bx0_f, bx1_f);
        if lo < li {
            unsafe { painter.paint_ring_span(row_ptr.add((lo as usize) * 4), (li - lo) as usize) };
            touched = true;
        }
        if ri < ro {
            unsafe { painter.paint_ring_span(row_ptr.add((ri as usize) * 4), (ro - ri) as usize) };
            touched = true;
        }
        row_ptr = unsafe { row_ptr.add(stride) };
        py += 1;
    }
    if mid1 < g.py1 {
        touched |= fill_circle_rows_band::<UNCLIPPED, P>(
            base_ptr,
            g,
            mid1 + 1,
            g.py1,
            g.dy + (mid1 + 1 - g.py0) as f64,
            r_outer2,
            painter,
        );
    }
    touched
}

#[inline(always)]
fn prep_circle_geom(
    clip: &C2dClip,
    w: i32,
    h: i32,
    fc: FastCircle,
    m: [f64; 6],
    extra_r: f64,
) -> Option<CircleGeom> {
    if matches!(clip, C2dClip::Mask(_)) {
        return None;
    }
    let (bx0, by0, bx1, by1) = clip.rect_bounds(w, h)?;
    let (tcx, tcy) = (m[0] * fc.cx + m[4], m[3] * fc.cy + m[5]);
    let tr = fc.r * m[0].abs();
    let r_outer = tr + extra_r;
    if !tcx.is_finite() || !tcy.is_finite() || !r_outer.is_finite() || r_outer <= 0.0 {
        return None;
    }
    let (bx0_f, bx1_f, by0_f, by1_f) = (bx0 as f64, bx1 as f64, by0 as f64, by1 as f64);
    if tcx + r_outer < bx0_f
        || tcx - r_outer > bx1_f
        || tcy + r_outer < by0_f
        || tcy - r_outer > by1_f
    {
        return None;
    }
    let py0 = (tcy - r_outer - 0.5).ceil().clamp(by0_f, by1_f) as i32;
    let py1 = (tcy + r_outer - 0.5)
        .floor()
        .clamp(by0_f - 1.0, by1_f - 1.0) as i32;
    if py0 > py1 {
        return None;
    }
    let two_tcy = 2.0 * tcy;
    let sym_sum = (two_tcy.abs() < 1e7 && two_tcy.fract() == 0.0).then_some((two_tcy as i32) - 1);
    Some(CircleGeom {
        py0,
        py1,
        stride: (w as usize).saturating_mul(4),
        tcx_m: tcx - 0.5,
        tcy,
        dy: (py0 as f64 + 0.5) - tcy,
        bx0_f,
        bx1_f,
        unclipped_x: tcx - r_outer >= bx0_f + 1.0 && tcx + r_outer <= bx1_f - 1.0,
        sym_sum,
        tr,
        r_outer,
    })
}

#[inline(always)]
fn run_circle_rows<P: CircleSpanPainter>(
    base_ptr: *mut u8,
    g: &CircleGeom,
    hw: Option<f64>,
    painter: &P,
) -> Option<(i32, i32)> {
    let touched = match hw {
        None => {
            let r2 = g.tr * g.tr;
            if g.unclipped_x {
                fill_circle_rows_band::<true, P>(base_ptr, g, g.py0, g.py1, g.dy, r2, painter)
            } else {
                fill_circle_rows_band::<false, P>(base_ptr, g, g.py0, g.py1, g.dy, r2, painter)
            }
        }
        Some(hw) => {
            let r_inner = (g.tr - hw).max(0.0);
            let (ro2, ri2) = (g.r_outer * g.r_outer, r_inner * r_inner);
            if g.unclipped_x {
                stroke_circle_rows_32::<true, P>(base_ptr, g, ro2, r_inner, ri2, painter)
            } else {
                stroke_circle_rows_32::<false, P>(base_ptr, g, ro2, r_inner, ri2, painter)
            }
        }
    };
    touched.then_some((g.py0, g.py1 + 1))
}

struct StyleUnalignedPainter<'a> {
    store: &'a [Cell<u8>],
    w: i32,
    h: i32,
    stride: usize,
    full_buf: bool,
    style: BlendStyleRef<'a>,
}

impl CircleSpanPainter for StyleUnalignedPainter<'_> {
    #[inline(always)]
    unsafe fn paint_span(&self, ptr: *mut u8, n: usize) {
        let off = unsafe { ptr.offset_from(self.store.as_ptr() as *mut u8) } as usize;
        if self.full_buf {
            self.style
                .fill_slice_unchecked(&self.store[off..off + n * 4]);
        } else if let Some(py_u) = off.checked_div(self.stride) {
            let py = py_u as i32;
            let px0 = ((off - py_u * self.stride) / 4) as i32;
            self.style
                .fill_span_unclipped(self.store, self.w, self.h, py, px0, px0 + n as i32);
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn circle_style_rows(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    fc: FastCircle,
    m: [f64; 6],
    hw: Option<f64>,
    style: BlendStyleRef<'_>,
) -> Option<(i32, i32)> {
    if style.is_transparent() {
        return None;
    }
    let g = prep_circle_geom(clip, w, h, fc, m, hw.unwrap_or(0.0))?;
    let base_ptr = store.as_ptr() as *mut u8;
    let full_buf = g.stride > 0 && store.len() >= (h as usize).saturating_mul(g.stride);
    if full_buf
        && let BlendStyleRef::Opaque(rgba) = style
        && (store.as_ptr() as usize) & 3 == 0
    {
        let painter = OpaqueSpanPainter::new(rgba);
        return run_circle_rows(base_ptr, &g, hw, &painter);
    }
    let painter = StyleUnalignedPainter {
        store,
        w,
        h,
        stride: g.stride,
        full_buf,
        style,
    };
    run_circle_rows(base_ptr, &g, hw, &painter)
}

/// Exact horizontal-span rasterization of a filled circle under an axis-aligned
/// uniform-scale transform and `C2dClip::None` or `C2dClip::Rect`.
#[cfg(test)]
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_fast_circle(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    fc: FastCircle,
    m: [f64; 6],
    style: BlendStyleRef<'_>,
) -> bool {
    circle_style_rows(store, clip, w, h, fc, m, None, style).is_some()
}

/// Exact horizontal-span rasterization of a stroked circular ring
/// (`r_inner <= dist <= r_outer`) under an axis-aligned uniform-scale transform
/// and `C2dClip::None` or `C2dClip::Rect`, visiting every pixel at most once.
#[cfg(test)]
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn stroke_fast_circle(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    fc: FastCircle,
    m: [f64; 6],
    lw: f64,
    style: BlendStyleRef<'_>,
) -> bool {
    circle_style_rows(store, clip, w, h, fc, m, Some(lw.max(1.0) * 0.5), style).is_some()
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn dispatch_fast_circle_rows(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    fc: FastCircle,
    m: [f64; 6],
    hw: Option<f64>,
    rgba: [u8; 4],
    ga: f64,
    cache: &mut Option<Box<super::canvas2d_raster::CachedBlendLut>>,
) -> Option<(i32, i32)> {
    if rgba[3] == 255 && ga >= 1.0 {
        return circle_style_rows(store, clip, w, h, fc, m, hw, BlendStyleRef::Opaque(rgba));
    }
    if !is_aligned_full_buf(store, w, h) {
        let style = resolve_cached_blend(cache, rgba, ga);
        return circle_style_rows(store, clip, w, h, fc, m, hw, style);
    }
    let g = prep_circle_geom(clip, w, h, fc, m, hw.unwrap_or(0.0))?;
    let base_ptr = store.as_ptr() as *mut u8;
    if ga >= 1.0 {
        let painter = FastBlend255SpanPainter::from_rgba_opaque_ga(rgba);
        run_circle_rows(base_ptr, &g, hw, &painter)
    } else {
        let entry = resolve_cached_blend_entry(cache, rgba, ga);
        if let Some(fb) = &entry.fast255 {
            let painter = FastBlend255SpanPainter::from_fb(fb);
            run_circle_rows(base_ptr, &g, hw, &painter)
        } else {
            let painter = BlendLutSpanPainter(&entry.lut);
            run_circle_rows(base_ptr, &g, hw, &painter)
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn fill_native_path_into(
    ns: &mut NativeC2dState,
    store: &[Cell<u8>],
    w: i32,
    h: i32,
    m: [f64; 6],
    rgba: [u8; 4],
    ga: f64,
    evenodd: bool,
) -> bool {
    if rgba[3] == 0 || ga <= 0.0 {
        return false;
    }
    if ns.p2d_deferred {
        materialize_deferred_p2d_native(ns);
    }
    let use_fast = ns.fast_circle.is_some()
        && is_uniform_axis_aligned(m)
        && !matches!(ns.clip, C2dClip::Mask(_));
    if !use_fast && ns.fast_circle.is_some() {
        ns.materialize_fast_circle();
    }
    if use_fast && let Some(fc) = ns.fast_circle {
        if let Some((y0, y1)) = dispatch_fast_circle_rows(
            store,
            &ns.clip,
            w,
            h,
            fc,
            m,
            None,
            rgba,
            ga,
            &mut ns.cached_fill_lut,
        ) {
            ns.bump_dirty_rows(y0, y1);
            return true;
        }
        return false;
    }
    if !matches!(ns.clip, C2dClip::Mask(_)) && is_aligned_full_buf(store, w, h) {
        let rows = if rgba[3] == 255 && ga >= 1.0 {
            let painter = OpaqueSpanPainter::new(rgba);
            fill_subs_aligned_painter(store, &ns.clip, w, h, &ns.path.subs, m, evenodd, &painter)
        } else if ga >= 1.0 {
            let painter = FastBlend255SpanPainter::from_rgba_opaque_ga(rgba);
            fill_subs_aligned_painter(store, &ns.clip, w, h, &ns.path.subs, m, evenodd, &painter)
        } else {
            let entry = resolve_cached_blend_entry(&mut ns.cached_fill_lut, rgba, ga);
            if let Some(fb) = &entry.fast255 {
                let painter = FastBlend255SpanPainter::from_fb(fb);
                fill_subs_aligned_painter(
                    store,
                    &ns.clip,
                    w,
                    h,
                    &ns.path.subs,
                    m,
                    evenodd,
                    &painter,
                )
            } else {
                let painter = BlendLutSpanPainter(&entry.lut);
                fill_subs_aligned_painter(
                    store,
                    &ns.clip,
                    w,
                    h,
                    &ns.path.subs,
                    m,
                    evenodd,
                    &painter,
                )
            }
        };
        if let Some((y0, y1)) = rows {
            ns.bump_dirty_rows(y0, y1);
            return true;
        }
        return false;
    }
    let style = resolve_cached_blend(&mut ns.cached_fill_lut, rgba, ga);
    if style.is_transparent() {
        return false;
    }
    let hit = fill_subs_clipped_ref(
        store,
        &ns.clip,
        w,
        h,
        &ns.path.subs,
        m,
        evenodd,
        rgba,
        ga,
        style,
    );
    if hit {
        ns.bump_dirty();
    }
    hit
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn stroke_native_path_into(
    ns: &mut NativeC2dState,
    store: &[Cell<u8>],
    w: i32,
    h: i32,
    m: [f64; 6],
    rgba: [u8; 4],
    ga: f64,
    lw: f64,
) -> bool {
    if rgba[3] == 0 || ga <= 0.0 {
        return false;
    }
    if ns.p2d_deferred {
        materialize_deferred_p2d_native(ns);
    }
    let use_fast = ns.fast_circle.is_some()
        && !ns.has_line_dash
        && is_uniform_axis_aligned(m)
        && !matches!(ns.clip, C2dClip::Mask(_));
    if !use_fast && ns.fast_circle.is_some() {
        ns.materialize_fast_circle();
    }
    if use_fast && let Some(fc) = ns.fast_circle {
        if let Some((y0, y1)) = dispatch_fast_circle_rows(
            store,
            &ns.clip,
            w,
            h,
            fc,
            m,
            Some(lw.max(1.0) * 0.5),
            rgba,
            ga,
            &mut ns.cached_stroke_lut,
        ) {
            ns.bump_dirty_rows(y0, y1);
            return true;
        }
        return false;
    }
    let rad = (js_round(lw.max(1.0) / 2.0) as i32).max(1);
    if !matches!(ns.clip, C2dClip::Mask(_)) && is_aligned_full_buf(store, w, h) {
        let base_ptr = store.as_ptr() as *mut u8;
        let stride = (w as usize).saturating_mul(4);
        let rows = if rgba[3] == 255 && ga >= 1.0 {
            let painter = OpaqueSpanPainter::new(rgba);
            stroke_subs_painter(
                base_ptr,
                stride,
                &ns.clip,
                w,
                h,
                m,
                &ns.path.subs,
                rad,
                &painter,
            )
        } else if ga >= 1.0 {
            let painter = FastBlend255SpanPainter::from_rgba_opaque_ga(rgba);
            stroke_subs_painter(
                base_ptr,
                stride,
                &ns.clip,
                w,
                h,
                m,
                &ns.path.subs,
                rad,
                &painter,
            )
        } else {
            let entry = resolve_cached_blend_entry(&mut ns.cached_stroke_lut, rgba, ga);
            if let Some(fb) = &entry.fast255 {
                let painter = FastBlend255SpanPainter::from_fb(fb);
                stroke_subs_painter(
                    base_ptr,
                    stride,
                    &ns.clip,
                    w,
                    h,
                    m,
                    &ns.path.subs,
                    rad,
                    &painter,
                )
            } else {
                let painter = BlendLutSpanPainter(&entry.lut);
                stroke_subs_painter(
                    base_ptr,
                    stride,
                    &ns.clip,
                    w,
                    h,
                    m,
                    &ns.path.subs,
                    rad,
                    &painter,
                )
            }
        };
        if let Some((y0, y1)) = rows {
            if y0 < y1 {
                ns.bump_dirty_rows(y0, y1);
                return true;
            }
            return false;
        }
        return false;
    }
    let style = resolve_cached_blend(&mut ns.cached_stroke_lut, rgba, ga);
    let hit = !style.is_transparent()
        && stroke_subs_ref(store, &ns.clip, w, h, m, &ns.path.subs, rad, style);
    if hit {
        ns.bump_dirty();
    }
    hit
}

#[inline(always)]
fn axis_aligned_rect_bounds(
    m: [f64; 6],
    w: i32,
    h: i32,
    x: f64,
    y: f64,
    rw: f64,
    rh: f64,
) -> (i32, i32, i32, i32) {
    let (x0, x1) = (m[0] * x + m[4], m[0] * (x + rw) + m[4]);
    let (y0, y1) = (m[3] * y + m[5], m[3] * (y + rh) + m[5]);
    let (rx, ry) = (js_round(x0.min(x1)) as i32, js_round(y0.min(y1)) as i32);
    let (rwi, rhi) = (
        js_round((x1 - x0).abs()) as i32,
        js_round((y1 - y0).abs()) as i32,
    );
    (
        rx.max(0),
        ry.max(0),
        w.min(rx.saturating_add(rwi)),
        h.min(ry.saturating_add(rhi)),
    )
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn fill_rect_into(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    m: [f64; 6],
    x: f64,
    y: f64,
    rw: f64,
    rh: f64,
    rgba: [u8; 4],
    ga: f64,
) -> bool {
    if m[1] == 0.0 && m[2] == 0.0 {
        let (px0, py0, px1, py1) = axis_aligned_rect_bounds(m, w, h, x, y, rw, rh);
        if rgba[3] > 0
            && rgba[3] < 255
            && ga >= 1.0
            && !matches!(clip, C2dClip::Mask(_))
            && is_aligned_full_buf(store, w, h)
        {
            return clip.rect_bounds(w, h).is_some_and(|(cx0, cy0, cx1, cy1)| {
                blend::fill_rect_aligned_fast255(
                    store,
                    w,
                    px0.max(cx0),
                    py0.max(cy0),
                    px1.min(cx1),
                    py1.min(cy1),
                    rgba,
                )
            });
        }
        fill_rect_device_clipped(store, clip, w, h, px0, py0, px1, py1, ga, rgba)
    } else {
        let poly = vec![
            tp_pt(m, x, y),
            tp_pt(m, x + rw, y),
            tp_pt(m, x + rw, y + rh),
            tp_pt(m, x, y + rh),
        ];
        let style = BlendStyle::new(rgba, ga);
        fill_polys_clipped(
            store,
            clip,
            w,
            h,
            std::slice::from_ref(&poly),
            false,
            &style,
        )
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn clear_rect_into(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    m: [f64; 6],
    x: f64,
    y: f64,
    rw: f64,
    rh: f64,
) -> bool {
    if m[1] == 0.0 && m[2] == 0.0 {
        let (px0, py0, px1, py1) = axis_aligned_rect_bounds(m, w, h, x, y, rw, rh);
        clear_rect_device_clipped(store, clip, w, h, px0, py0, px1, py1)
    } else {
        let poly = vec![
            tp_pt(m, x, y),
            tp_pt(m, x + rw, y),
            tp_pt(m, x + rw, y + rh),
            tp_pt(m, x, y + rh),
        ];
        clear_polys_clipped(store, clip, w, h, std::slice::from_ref(&poly))
    }
}

/// Zero-`CallbackScope` single-borrow fast path for `ctx.fill(rule?)`.
#[inline]
pub(super) fn try_fast_fill_native_rule(c2d_id: u64, evenodd: bool) -> bool {
    with_c2d_native_mut(c2d_id, |ns| {
        if ns.clip.is_empty()
            || ns.global_alpha <= 0.0
            || ns.fill_rgba.is_some_and(|c| c[3] == 0)
            || (ns.fast_circle.is_none() && ns.path.subs.is_empty() && !ns.p2d_deferred)
        {
            return true;
        }
        if ns.gpu_active || ns.p2d_deferred || !ns.global_composite_default {
            return false;
        }
        let (Some(rgba), Some(store)) = (ns.fill_rgba, ns.backing_store.take()) else {
            return false;
        };
        let (w, h, m, ga) = (ns.w, ns.h, ns.mat, ns.global_alpha);
        let _ = fill_native_path_into(ns, &store, w, h, m, rgba, ga, evenodd);
        ns.backing_store = Some(store);
        true
    })
    .unwrap_or(false)
}

/// Zero-`CallbackScope` fast path for 0-arg `ctx.fill()`.
#[inline]
pub(super) fn try_fast_fill_native(c2d_id: u64) -> bool {
    try_fast_fill_native_rule(c2d_id, false)
}

/// Zero-`CallbackScope` fast path for 0-arg `ctx.stroke()`.
#[inline]
pub(super) fn try_fast_stroke_native(c2d_id: u64) -> bool {
    with_c2d_native_mut(c2d_id, |ns| {
        if ns.clip.is_empty()
            || ns.global_alpha <= 0.0
            || ns.stroke_rgba.is_some_and(|c| c[3] == 0)
            || (ns.fast_circle.is_none() && ns.path.subs.is_empty() && !ns.p2d_deferred)
        {
            return true;
        }
        if ns.gpu_active || ns.p2d_deferred || !ns.global_composite_default {
            return false;
        }
        let (Some(rgba), Some(store)) = (ns.stroke_rgba, ns.backing_store.take()) else {
            return false;
        };
        let (w, h, m, ga, lw) = (ns.w, ns.h, ns.mat, ns.global_alpha, ns.line_width);
        let _ = stroke_native_path_into(ns, &store, w, h, m, rgba, ga, lw);
        ns.backing_store = Some(store);
        true
    })
    .unwrap_or(false)
}

/// Zero-`CallbackScope` single-borrow fast path for `ctx.fillRect(x, y, rw, rh)`.
#[inline]
pub(super) fn try_fast_fill_rect_native(c2d_id: u64, x: f64, y: f64, rw: f64, rh: f64) -> bool {
    with_c2d_native_mut(c2d_id, |ns| {
        if ns.clip.is_empty() || ns.global_alpha <= 0.0 {
            return true;
        }
        if let Some(rgba) = ns.fill_rgba
            && rgba[3] == 0
        {
            return true;
        }
        if ns.gpu_active || !ns.global_composite_default {
            return false;
        }
        let Some(rgba) = ns.fill_rgba else {
            return false;
        };
        let Some(store) = ns.backing_store.as_deref() else {
            return false;
        };
        let touched = fill_rect_into(
            store,
            &ns.clip,
            ns.w,
            ns.h,
            ns.mat,
            x,
            y,
            rw,
            rh,
            rgba,
            ns.global_alpha,
        );
        if touched {
            let m = ns.mat;
            if m[1] == 0.0 && m[2] == 0.0 {
                let (_, py0, _, py1) = axis_aligned_rect_bounds(m, ns.w, ns.h, x, y, rw, rh);
                let (dy0, dy1) = ns
                    .clip
                    .rect_bounds(ns.w, ns.h)
                    .map_or((py0, py1), |(_, cy0, _, cy1)| (py0.max(cy0), py1.min(cy1)));
                ns.bump_dirty_rows(dy0, dy1);
            } else {
                ns.bump_dirty();
            }
        }
        true
    })
    .unwrap_or(false)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn stamp_rect_edges_painter<P: CircleSpanPainter>(
    base_ptr: *mut u8,
    stride: usize,
    cx0: i32,
    cy0: i32,
    cx1: i32,
    cy1: i32,
    pts: [[f64; 2]; 4],
    rad: i32,
    painter: &P,
    dirty_y0: &mut i32,
    dirty_y1: &mut i32,
) {
    for i in 0..4 {
        stamp_seg_painter(
            base_ptr,
            stride,
            cx0,
            cy0,
            cx1,
            cy1,
            pts[i],
            pts[(i + 1) & 3],
            rad,
            painter,
            dirty_y0,
            dirty_y1,
        );
    }
}

/// Zero-`CallbackScope` single-borrow fast path for `ctx.strokeRect(x, y, rw, rh)`.
#[inline]
pub(super) fn try_fast_stroke_rect_native(c2d_id: u64, x: f64, y: f64, rw: f64, rh: f64) -> bool {
    with_c2d_native_mut(c2d_id, |ns| {
        if ns.clip.is_empty() || ns.global_alpha <= 0.0 || ns.stroke_rgba.is_some_and(|c| c[3] == 0)
        {
            return true;
        }
        if ns.gpu_active || !ns.global_composite_default {
            return false;
        }
        let (Some(rgba), Some(store)) = (ns.stroke_rgba, ns.backing_store.take()) else {
            return false;
        };
        let Some((cx0, cy0, cx1, cy1)) = ns.clip.rect_bounds(ns.w, ns.h) else {
            ns.backing_store = Some(store);
            return true;
        };
        let (w, h, m, ga, lw) = (ns.w, ns.h, ns.mat, ns.global_alpha, ns.line_width);
        let rad = (js_round(lw.max(1.0) / 2.0) as i32)
            .max(1)
            .clamp(1, w.max(h).max(1));
        let pts = [
            tp_pt(m, x, y),
            tp_pt(m, x + rw, y),
            tp_pt(m, x + rw, y + rh),
            tp_pt(m, x, y + rh),
        ];
        let stride = (w as usize).saturating_mul(4);
        let (mut dy0, mut dy1) = (h, 0);
        if !matches!(ns.clip, C2dClip::Mask(_)) && is_aligned_full_buf(&store, w, h) {
            let base_ptr = store.as_ptr() as *mut u8;
            if rgba[3] == 255 && ga >= 1.0 {
                let painter = OpaqueSpanPainter::new(rgba);
                stamp_rect_edges_painter(
                    base_ptr, stride, cx0, cy0, cx1, cy1, pts, rad, &painter, &mut dy0, &mut dy1,
                );
            } else if ga >= 1.0 {
                let painter = FastBlend255SpanPainter::from_rgba_opaque_ga(rgba);
                stamp_rect_edges_painter(
                    base_ptr, stride, cx0, cy0, cx1, cy1, pts, rad, &painter, &mut dy0, &mut dy1,
                );
            } else {
                let entry = resolve_cached_blend_entry(&mut ns.cached_stroke_lut, rgba, ga);
                if let Some(fb) = &entry.fast255 {
                    let painter = FastBlend255SpanPainter::from_fb(fb);
                    stamp_rect_edges_painter(
                        base_ptr, stride, cx0, cy0, cx1, cy1, pts, rad, &painter, &mut dy0,
                        &mut dy1,
                    );
                } else {
                    let painter = BlendLutSpanPainter(&entry.lut);
                    stamp_rect_edges_painter(
                        base_ptr, stride, cx0, cy0, cx1, cy1, pts, rad, &painter, &mut dy0,
                        &mut dy1,
                    );
                }
            }
        } else {
            let full_buf = stride > 0 && store.len() >= (h as usize).saturating_mul(stride);
            let style = resolve_cached_blend(&mut ns.cached_stroke_lut, rgba, ga);
            let cm = ns.clip.mask_slice();
            for i in 0..4 {
                stamp_seg_prepared(
                    &store,
                    cm,
                    w,
                    h,
                    stride,
                    full_buf,
                    cx0,
                    cy0,
                    cx1,
                    cy1,
                    pts[i],
                    pts[(i + 1) & 3],
                    rad,
                    style,
                );
            }
            dy0 = 0;
            dy1 = h;
        }
        ns.backing_store = Some(store);
        if dy0 < dy1 {
            ns.bump_dirty_rows(dy0, dy1);
        }
        true
    })
    .unwrap_or(false)
}

/// Zero-`CallbackScope` single-borrow fast path for `ctx.clearRect(x, y, rw, rh)`.
#[inline]
pub(super) fn try_fast_clear_rect_native(c2d_id: u64, x: f64, y: f64, rw: f64, rh: f64) -> bool {
    with_c2d_native_mut(c2d_id, |ns| {
        if ns.clip.is_empty() {
            return true;
        }
        if ns.gpu_active {
            return false;
        }
        let track_dirty = ns.gpu_id.is_none() && !ns.buf_exposed;
        if track_dirty && ns.dirty_y0 >= ns.dirty_y1 {
            return true;
        }
        let Some(store) = ns.backing_store.as_deref() else {
            return false;
        };
        let m = ns.mat;
        if track_dirty && m[1] == 0.0 && m[2] == 0.0 && !matches!(ns.clip, C2dClip::Mask(_)) {
            let Some((cx0, cy0, cx1, cy1)) = ns.clip.rect_bounds(ns.w, ns.h) else {
                return true;
            };
            let (px0, py0, px1, py1) = axis_aligned_rect_bounds(m, ns.w, ns.h, x, y, rw, rh);
            let (bx0, bx1, by0, by1) = (px0.max(cx0), px1.min(cx1), py0.max(cy0), py1.min(cy1));
            let (zy0, zy1) = (by0.max(ns.dirty_y0), by1.min(ns.dirty_y1));
            if bx0 >= bx1 || zy0 >= zy1 {
                return true;
            }
            if c2d_clear_rect_unclipped(store, ns.w, ns.h, bx0, zy0, bx1, zy1) {
                if bx0 <= 0 && bx1 >= ns.w {
                    if by0 <= ns.dirty_y0 && by1 >= ns.dirty_y1 {
                        ns.dirty_y0 = ns.h;
                        ns.dirty_y1 = 0;
                    } else if by0 <= ns.dirty_y0 && by1 > ns.dirty_y0 {
                        ns.dirty_y0 = by1;
                    } else if by1 >= ns.dirty_y1 && by0 < ns.dirty_y1 {
                        ns.dirty_y1 = by0;
                    }
                }
                let next = ns.dirty_gen.wrapping_add(1);
                ns.dirty_gen = if next == 0 { 1 } else { next };
            }
            return true;
        }
        let touched = clear_rect_into(store, &ns.clip, ns.w, ns.h, m, x, y, rw, rh);
        if touched {
            let next = ns.dirty_gen.wrapping_add(1);
            ns.dirty_gen = if next == 0 { 1 } else { next };
        }
        true
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::blend::{FastBlend255, blend_cells32_fast255};
    use super::*;
    use crate::webidl::canvas::canvas2d_clip::fill_subs_clipped;
    use crate::webidl::canvas::path2d::{C2dPathCmd, NativePath2D};

    #[allow(clippy::too_many_arguments)]
    fn circle_fast255_rows(
        store: &[Cell<u8>],
        clip: &C2dClip,
        w: i32,
        h: i32,
        fc: FastCircle,
        m: [f64; 6],
        hw: Option<f64>,
        fb: &FastBlend255,
    ) -> Option<(i32, i32)> {
        let g = prep_circle_geom(clip, w, h, fc, m, hw.unwrap_or(0.0))?;
        let painter = FastBlend255SpanPainter::from_fb(fb);
        run_circle_rows(store.as_ptr() as *mut u8, &g, hw, &painter)
    }

    #[allow(clippy::too_many_arguments)]
    fn circle_blend_lut_rows(
        store: &[Cell<u8>],
        clip: &C2dClip,
        w: i32,
        h: i32,
        fc: FastCircle,
        m: [f64; 6],
        hw: Option<f64>,
        lut: &super::blend::BlendLut,
    ) -> Option<(i32, i32)> {
        let g = prep_circle_geom(clip, w, h, fc, m, hw.unwrap_or(0.0))?;
        let painter = BlendLutSpanPainter(lut);
        run_circle_rows(store.as_ptr() as *mut u8, &g, hw, &painter)
    }

    fn mk_buf(w: i32, h: i32, fill: [u8; 4]) -> Vec<Cell<u8>> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            for b in fill {
                out.push(Cell::new(b));
            }
        }
        out
    }

    fn snap(buf: &[Cell<u8>]) -> Vec<u8> {
        buf.iter().map(Cell::get).collect()
    }

    #[test]
    fn analytic_fill_circle_matches_polygon_rasterizer() {
        let (w, h) = (64, 64);
        let init = [20u8, 40, 60, 255];
        let clips = [
            C2dClip::None,
            C2dClip::Rect {
                x0: 12,
                y0: 10,
                x1: 48,
                y1: 50,
            },
        ];
        let mats: [[f64; 6]; 3] = [
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            [2.0, 0.0, 0.0, 2.0, -4.5, 3.25],
            [-1.5, 0.0, 0.0, 1.5, 50.0, 2.0],
        ];
        let cases: [(f64, f64, f64); 7] = [
            (20.0, 20.0, 0.0),
            (20.5, 20.5, 1.5),
            (24.0, 24.0, 3.0),
            (24.3, 24.7, 3.0),
            (18.0, 18.0, 8.5),
            (32.0, 32.0, 20.0),
            (-5.0, 20.0, 10.0),
        ];
        let cos_half_step = (std::f64::consts::PI / 64.0).cos();
        for clip in &clips {
            for &m in &mats {
                for &(cx, cy, r) in &cases {
                    let tcx = m[0] * cx + m[4];
                    let tcy = m[3] * cy + m[5];
                    let tr = r * m[0].abs();
                    for (rgba, ga) in [([230, 50, 80, 255], 1.0), ([40, 180, 220, 140], 0.65)] {
                        let fc = FastCircle {
                            cx,
                            cy,
                            r,
                            start: 0.0,
                            end: std::f64::consts::TAU,
                            ccw: false,
                            closed: true,
                        };
                        let style = BlendStyle::new(rgba, ga);
                        let fast = mk_buf(w, h, init);
                        let poly = mk_buf(w, h, init);
                        fill_fast_circle(&fast, clip, w, h, fc, m, style.as_ref());

                        let mut np = NativePath2D::default();
                        np.ellipse(cx, cy, r, r, 0.0, 0.0, std::f64::consts::TAU, false);
                        np.close_path();
                        fill_subs_clipped(&poly, clip, w, h, &np.subs, m, false, rgba, ga, &style);

                        let s_fast = snap(&fast);
                        let s_poly = snap(&poly);
                        let (bx0, by0, bx1, by1) = clip.rect_bounds(w, h).unwrap();
                        let expected_px = mk_buf(1, 1, init);
                        style.fill_span_unclipped(&expected_px, 1, 1, 0, 0, 1);
                        let lit = snap(&expected_px);
                        // Every pixel matches exact circle equation; any difference vs
                        // 64-gon must sit strictly inside the inscribed chord-sagitta band.
                        let inner_band = tr * cos_half_step - 1e-7;
                        let outer_band = tr + 1e-7;
                        for py in 0..h {
                            for px in 0..w {
                                let idx = ((py * w + px) * 4) as usize;
                                let fp = &s_fast[idx..idx + 4];
                                let pp = &s_poly[idx..idx + 4];
                                let dx = (px as f64 + 0.5) - tcx;
                                let dy = (py as f64 + 0.5) - tcy;
                                let d = dx.hypot(dy);
                                let in_clip = (bx0..bx1).contains(&px) && (by0..by1).contains(&py);
                                if !in_clip {
                                    assert_eq!(fp, &init, "wrote outside clip at ({px},{py})");
                                } else if d < tr - 1e-9 {
                                    assert_eq!(fp, lit.as_slice(), "missed interior ({px},{py})");
                                } else if d > tr + 1e-9 {
                                    assert_eq!(fp, &init, "lit exterior ({px},{py})");
                                }
                                if fp != pp {
                                    assert!(
                                        d >= inner_band && d <= outer_band,
                                        "non-perimeter diff vs 64-gon at ({px},{py}) d={d} tr={tr} band=[{inner_band},{outer_band}]"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn cached_blend_lut_matches_blend_style_across_switches() {
        let (w, h) = (32, 4);
        let mk_grad = || -> Vec<Cell<u8>> {
            (0..(w * h * 4) as usize)
                .map(|i| Cell::new(((i * 19 + 7) % 256) as u8))
                .collect()
        };
        let mut cache = None;
        for (rgba, ga) in [
            ([255, 99, 132, 128], 1.0),
            ([255, 99, 132, 128], 1.0), // cache hit
            ([255, 99, 132, 128], 0.5), // alpha change miss
            ([255, 99, 132, 128], 0.5), // cache hit
            ([54, 162, 235, 255], 1.0), // opaque bypass
            ([0, 0, 0, 0], 1.0),        // transparent bypass
            ([54, 162, 235, 200], 0.8), // color change miss
        ] {
            let b_cached = mk_grad();
            let b_direct = mk_grad();
            let s_ref = resolve_cached_blend(&mut cache, rgba, ga);
            let s_own = BlendStyle::new(rgba, ga);
            for py in 0..h {
                s_ref.fill_span_unclipped(&b_cached, w, h, py, 0, w);
                s_own.fill_span_unclipped(&b_direct, w, h, py, 0, w);
            }
            assert_eq!(snap(&b_cached), snap(&b_direct), "rgba={rgba:?} ga={ga}");
        }
    }

    #[test]
    fn analytic_stroke_circle_ring_solid_disk_clip_and_no_overdraw() {
        let (w, h) = (48, 48);
        let init = [255u8, 255, 255, 255];
        let rgba = [20u8, 80, 200, 128]; // translucent: catches any pixel blended twice
        let style = BlendStyle::new(rgba, 0.5);
        let expected_px = mk_buf(1, 1, init);
        style.fill_span_unclipped(&expected_px, 1, 1, 0, 0, 1);
        let expected = snap(&expected_px);

        // 1. Standard ring: interior hollow, exterior untouched, every ring pixel blended ONCE
        let buf = mk_buf(w, h, init);
        let fc = FastCircle {
            cx: 24.0,
            cy: 24.0,
            r: 10.0,
            start: 0.0,
            end: std::f64::consts::TAU,
            ccw: false,
            closed: true,
        };
        let id = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        assert!(stroke_fast_circle(
            &buf,
            &C2dClip::None,
            w,
            h,
            fc,
            id,
            2.0,
            style.as_ref()
        ));
        let pixels = snap(&buf);
        let mut ring_count = 0usize;
        for py in 0..h {
            for px in 0..w {
                let idx = ((py * w + px) * 4) as usize;
                let got = &pixels[idx..idx + 4];
                let d = ((px as f64 + 0.5) - 24.0).hypot((py as f64 + 0.5) - 24.0);
                if d < 8.5 || d > 11.5 {
                    assert_eq!(got, init, "pixel ({px},{py}) dist={d} should be untouched");
                } else if got != init {
                    assert_eq!(
                        got,
                        expected.as_slice(),
                        "ring pixel ({px},{py}) was overdrawn"
                    );
                    ring_count += 1;
                }
            }
        }
        assert!(
            ring_count > 50,
            "expected full ring coverage, got {ring_count}"
        );

        // 2. Tiny / zero radius (tr <= hw) fills solid disk cleanly with zero overdraw
        for (r, lw) in [(0.0, 2.0), (0.3, 1.0), (1.0, 4.0)] {
            let buf = mk_buf(w, h, init);
            let tiny = FastCircle {
                cx: 24.5,
                cy: 24.5,
                r,
                start: 0.0,
                end: std::f64::consts::TAU,
                ccw: false,
                closed: true,
            };
            assert!(stroke_fast_circle(
                &buf,
                &C2dClip::None,
                w,
                h,
                tiny,
                id,
                lw,
                style.as_ref()
            ));
            let s = snap(&buf);
            let center_idx = ((24 * w + 24) * 4) as usize;
            assert_eq!(
                &s[center_idx..center_idx + 4],
                expected.as_slice(),
                "center pixel must be filled for r={r} lw={lw}"
            );
            for chunk in s.as_chunks::<4>().0 {
                assert!(
                    *chunk == init || chunk.as_slice() == expected.as_slice(),
                    "tiny-circle stroke pixel overdrawn for r={r} lw={lw}"
                );
            }
        }

        // 3. Rect clip strictly clamps all written pixels
        let clip = C2dClip::Rect {
            x0: 20,
            y0: 18,
            x1: 30,
            y1: 28,
        };
        let buf_clipped = mk_buf(w, h, init);
        stroke_fast_circle(&buf_clipped, &clip, w, h, fc, id, 2.0, style.as_ref());
        let sc = snap(&buf_clipped);
        for py in 0..h {
            for px in 0..w {
                let idx = ((py * w + px) * 4) as usize;
                let in_clip = (20..30).contains(&px) && (18..28).contains(&py);
                if in_clip {
                    assert_eq!(&sc[idx..idx + 4], &pixels[idx..idx + 4]);
                } else {
                    assert_eq!(&sc[idx..idx + 4], &init);
                }
            }
        }
    }

    #[test]
    fn fast_circle_capture_close_and_materialize_parity() {
        let mut ns = NativeC2dState::new_for_test(64, 64);
        ns.exec_path_cmd(C2dPathCmd::Clear);
        ns.exec_path_cmd(C2dPathCmd::Arc(
            10.0,
            12.0,
            4.0,
            0.0,
            std::f64::consts::TAU,
            false,
        ));
        assert!(ns.fast_circle.is_some());
        assert!(ns.path.subs.is_empty());

        ns.exec_path_cmd(C2dPathCmd::ClosePath);
        assert!(ns.fast_circle.is_some_and(|fc| fc.closed));
        assert!(ns.path.subs.is_empty());

        // Subsequent path command materializes fast_circle first
        ns.exec_path_cmd(C2dPathCmd::LineTo(30.0, 40.0));
        assert!(ns.fast_circle.is_none());

        // Must match direct NativePath2D execution point-for-point
        let mut direct = NativePath2D::default();
        direct.exec_cmd(C2dPathCmd::Clear);
        direct.exec_cmd(C2dPathCmd::Arc(
            10.0,
            12.0,
            4.0,
            0.0,
            std::f64::consts::TAU,
            false,
        ));
        direct.exec_cmd(C2dPathCmd::ClosePath);
        direct.exec_cmd(C2dPathCmd::LineTo(30.0, 40.0));
        assert_eq!(ns.path.subs.len(), direct.subs.len());
        for (a, b) in ns.path.subs.iter().zip(direct.subs.iter()) {
            assert_eq!(a.closed, b.closed);
            assert_eq!(a.pts, b.pts);
        }

        // Half-arc must NOT capture fast_circle
        ns.exec_path_cmd(C2dPathCmd::Clear);
        ns.exec_path_cmd(C2dPathCmd::Arc(
            10.0,
            12.0,
            4.0,
            0.0,
            std::f64::consts::PI,
            false,
        ));
        assert!(ns.fast_circle.is_none());
        assert_eq!(ns.path.subs.len(), 1);
    }

    #[test]
    fn v8_save_restore_state_sync_and_fast_circle_draw_loop() {
        use crate::webidl::canvas::canvas_api::install_canvas_api;
        use crate::webidl::canvas::canvas2d_elem::install_canvas2d;
        use crate::webidl::canvas::canvas2d_raster::{c2d_id_of, with_c2d_native};
        use crate::webidl::core::v8_util::priv_get_fn;
        use diting_runtime::vm::Vm;

        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            install_canvas2d(scope, global);
            install_canvas_api(scope, global);

            // Mint a packed 6-field CanvasRenderingContext2D via `__canvasGetContext`
            let get_ctx = priv_get_fn(scope, global, b"diting#g:canvasGetContext")
                .expect("canvasGetContext installed");
            let canvas = v8::Object::new(scope);
            let wk = v8::String::new(scope, "width").unwrap();
            let hk = v8::String::new(scope, "height").unwrap();
            let _ = canvas.set(scope, wk.into(), v8::Integer::new(scope, 64).into());
            let _ = canvas.set(scope, hk.into(), v8::Integer::new(scope, 64).into());
            let mode = v8::String::new(scope, "2d").unwrap();
            let ctx_val = get_ctx
                .call(scope, canvas.into(), &[mode.into()])
                .expect("getContext('2d') returned context");
            let ctx_obj = v8::Local::<v8::Object>::try_from(ctx_val).unwrap();
            let k_ctx = v8::String::new(scope, "__ctx").unwrap();
            let _ = global.set(scope, k_ctx.into(), ctx_obj.into());

            let c2d_id = c2d_id_of(scope, ctx_obj).expect("packed c2d_id");

            fn run<'s>(sc: &mut v8::PinScope<'s, '_>, code: &str) -> v8::Local<'s, v8::Value> {
                let src = v8::String::new(sc, code).unwrap();
                let script = v8::Script::compile(sc, src, None).unwrap();
                script.run(sc).unwrap()
            }

            // 1. Hot style setters mirror into NativeC2dState and save/restore stays 100% synced
            run(
                scope,
                r#"
                __ctx.fillStyle = '#ff0000';
                __ctx.strokeStyle = 'rgba(0, 128, 255, 0.5)';
                __ctx.globalAlpha = 0.75;
                __ctx.lineWidth = 3;
                __ctx.globalCompositeOperation = 'source-over';
                __ctx.save();
                __ctx.fillStyle = '#00ff00';
                __ctx.strokeStyle = '#0000ff';
                __ctx.globalAlpha = 0.25;
                __ctx.lineWidth = 6;
                __ctx.globalCompositeOperation = 'multiply';
                __ctx.setLineDash([4, 2]);
                "#,
            );
            let inner = with_c2d_native(c2d_id, |ns| {
                (
                    ns.fill_rgba,
                    ns.stroke_rgba,
                    ns.global_alpha,
                    ns.line_width,
                    ns.global_composite_op,
                    ns.global_composite_default,
                    ns.has_line_dash,
                    ns.backing_store.is_some(),
                )
            })
            .unwrap();
            assert_eq!(inner.0, Some([0, 255, 0, 255]));
            assert_eq!(inner.1, Some([0, 0, 255, 255]));
            assert_eq!(inner.2, 0.25);
            assert_eq!(inner.3, 6.0);
            assert_eq!(inner.4, "multiply");
            assert!(!inner.5);
            assert!(inner.6);
            assert!(inner.7);

            // Restore must synchronize EVERY native mirror back to outer state
            run(scope, "__ctx.restore();");
            let restored = with_c2d_native(c2d_id, |ns| {
                (
                    ns.fill_rgba,
                    ns.stroke_rgba,
                    ns.global_alpha,
                    ns.line_width,
                    ns.global_composite_op,
                    ns.global_composite_default,
                    ns.has_line_dash,
                )
            })
            .unwrap();
            assert_eq!(restored.0, Some([255, 0, 0, 255]));
            assert_eq!(restored.1, Some([0, 128, 255, 128]));
            assert_eq!(restored.2, 0.75);
            assert_eq!(restored.3, 3.0);
            assert_eq!(restored.4, "source-over");
            assert!(restored.5);
            assert!(!restored.6);

            // Gradient round-trip identity & clearing fill_rgba -> restored back to color
            let grad_ok = run(
                scope,
                r#"
                __ctx.save();
                const g = __ctx.createLinearGradient(0, 0, 10, 10);
                __ctx.fillStyle = g;
                const same = (__ctx.fillStyle === g);
                same;
                "#,
            )
            .boolean_value(scope);
            assert!(grad_ok);
            assert_eq!(
                with_c2d_native(c2d_id, |ns| (ns.fill_is_obj, ns.fill_rgba)),
                Some((true, None))
            );
            run(scope, "__ctx.restore();");
            assert_eq!(
                with_c2d_native(c2d_id, |ns| (ns.fill_is_obj, ns.fill_rgba)),
                Some((false, Some([255, 0, 0, 255])))
            );

            // 2. Hot Chart.js-style scatter loop (exercises Fast API + analytic circle fill & stroke)
            let px_ok = run(
                scope,
                r#"
                __ctx.reset();
                __ctx.fillStyle = 'rgb(200, 40, 20)';
                __ctx.strokeStyle = 'rgb(10, 20, 220)';
                __ctx.lineWidth = 2;
                const PI2 = Math.PI * 2;
                for (let i = 0; i < 600; i++) {
                    __ctx.beginPath();
                    __ctx.arc(32, 32, 8, 0, PI2);
                    __ctx.closePath();
                    __ctx.fill();
                    __ctx.stroke();
                }
                const center = __ctx.getImageData(32, 32, 1, 1).data;
                const rim = __ctx.getImageData(40, 32, 1, 1).data;
                const out = __ctx.getImageData(2, 2, 1, 1).data;
                const hitIn = __ctx.isPointInPath(32, 32);
                const hitOut = __ctx.isPointInPath(2, 2);
                const hitStroke = __ctx.isPointInStroke(40, 32);
                // 6-arg CCW arc overload
                __ctx.beginPath();
                __ctx.arc(16, 16, 5, PI2, 0, true);
                __ctx.closePath();
                __ctx.fill();
                const ccwCenter = __ctx.getImageData(16, 16, 1, 1).data;
                center[0] === 200 && center[1] === 40 && center[2] === 20 && center[3] === 255
                    && rim[0] === 10 && rim[1] === 20 && rim[2] === 220 && rim[3] === 255
                    && out[3] === 0
                    && hitIn && !hitOut && hitStroke
                    && ccwCenter[0] === 200 && ccwCenter[3] === 255;
                "#,
            )
            .boolean_value(scope);
            assert!(
                px_ok,
                "hot scatter loop + hit-tests + 6-arg CCW arc must match"
            );

            // 3. setTransform Fast API, empty-path lineTo spec compliance,
            //    bulk clearRect, empty-clip no-ops, and repeated measureText cache.
            let extra_ok = run(
                scope,
                r#"
                __ctx.reset();
                // Hot setTransform(a,b,c,d,e,f) Fast API loop
                for (let i = 0; i < 600; i++) {
                    __ctx.setTransform(2, 0, 0, 2, 4, 6);
                }
                const m = __ctx.getTransform();
                const xfOk = m.a === 2 && m.b === 0 && m.c === 0 && m.d === 2 && m.e === 4 && m.f === 6;

                // WHATWG spec: lineTo on empty path acts as moveTo (no bogus (0,0) stroke)
                __ctx.setTransform(1, 0, 0, 1, 0, 0);
                __ctx.strokeStyle = 'rgb(255, 0, 0)';
                __ctx.lineWidth = 2;
                __ctx.beginPath();
                __ctx.lineTo(20, 20);
                __ctx.lineTo(50, 20);
                __ctx.stroke();
                const originPx = __ctx.getImageData(2, 2, 1, 1).data;
                const midPx = __ctx.getImageData(35, 20, 1, 1).data;
                const lineToOk = originPx[3] === 0 && midPx[0] === 255 && midPx[3] === 255;

                // Bulk clearRect wipes filled region cleanly
                __ctx.fillStyle = 'rgb(10, 20, 30)';
                __ctx.fillRect(0, 0, 64, 64);
                __ctx.clearRect(10, 10, 20, 20);
                const clearedPx = __ctx.getImageData(15, 15, 1, 1).data;
                const keptPx = __ctx.getImageData(5, 5, 1, 1).data;
                const clearOk = clearedPx[3] === 0 && keptPx[0] === 10 && keptPx[3] === 255;

                // Empty clip must leave backing store untouched on fill/stroke/fillRect/clearRect
                __ctx.save();
                __ctx.beginPath();
                __ctx.rect(0, 0, 0, 0);
                __ctx.clip();
                __ctx.fillStyle = 'rgb(255, 255, 0)';
                __ctx.fillRect(0, 0, 64, 64);
                __ctx.clearRect(0, 0, 64, 64);
                __ctx.beginPath();
                __ctx.arc(5, 5, 4, 0, Math.PI * 2);
                __ctx.fill();
                __ctx.stroke();
                __ctx.restore();
                const afterEmptyClip = __ctx.getImageData(5, 5, 1, 1).data;
                const emptyClipOk = afterEmptyClip[0] === 10 && afterEmptyClip[1] === 20 && afterEmptyClip[3] === 255;

                // Repeated measureText hits cache cleanly with consistent width & baseline metrics
                __ctx.font = '12px sans-serif';
                __ctx.textBaseline = 'middle';
                __ctx.textAlign = 'center';
                const tm0 = __ctx.measureText('123.4 ms');
                const tm1 = __ctx.measureText('123.4 ms');
                const tmOk = tm0.width > 0 && tm0.width === tm1.width
                    && tm0.actualBoundingBoxLeft === tm1.actualBoundingBoxLeft
                    && tm0.actualBoundingBoxRight === tm1.actualBoundingBoxRight;

                xfOk && lineToOk && clearOk && emptyClipOk && tmOk;
                "#,
            )
            .boolean_value(scope);
            assert!(
                extra_ok,
                "setTransform Fast API, empty lineTo spec, bulk clearRect, empty clip, and measureText cache must match"
            );

            // 4. Translucent scatter loop + hot Fast API style setters + color parse cache +
            //    native save/restore stack round-trip (gradient <-> color + nested).
            let style_ok = run(
                scope,
                r#"
                __ctx.reset();
                const colors = [
                    'rgba(255, 99, 132, 0.5)',
                    'rgba(54, 162, 235, 0.5)',
                    'rgba(255, 206, 86, 0.5)',
                    'rgba(75, 192, 192, 0.5)',
                    'rgba(153, 102, 255, 0.5)',
                ];
                for (let i = 0; i < 600; i++) {
                    __ctx.fillStyle = colors[i % colors.length];
                    __ctx.strokeStyle = colors[(i + 1) % colors.length];
                    __ctx.lineWidth = (i % 3) + 1;
                    __ctx.globalAlpha = 0.8;
                    __ctx.beginPath();
                    __ctx.arc(32, 32, 6, 0, Math.PI * 2);
                    __ctx.closePath();
                    __ctx.fill();
                    __ctx.stroke();
                }
                const blended = __ctx.getImageData(32, 32, 1, 1).data;
                // Nested save/restore with gradient -> different gradient -> color -> restore -> restore
                __ctx.fillStyle = '#112233';
                __ctx.strokeStyle = '#445566';
                __ctx.globalAlpha = 0.6;
                __ctx.lineWidth = 4;
                __ctx.save();
                const g1 = __ctx.createLinearGradient(0, 0, 10, 10);
                const g2 = __ctx.createLinearGradient(1, 1, 20, 20);
                __ctx.fillStyle = g1;
                __ctx.save();
                __ctx.fillStyle = g2;
                __ctx.fillStyle = '#aabbcc';
                __ctx.lineWidth = 9;
                __ctx.restore();
                const gradRestored = (__ctx.fillStyle === g1 && __ctx.lineWidth === 4);
                __ctx.restore();
                const outerRestored = (__ctx.fillStyle === '#112233'
                    && __ctx.strokeStyle === '#445566'
                    && __ctx.globalAlpha === 0.6
                    && __ctx.lineWidth === 4);
                `${blended[3]},${gradRestored},${outerRestored}`;
                "#,
            )
            .to_rust_string_lossy(scope);
            assert_eq!(
                style_ok, "127,true,true",
                "Fast API style setters, translucent Lut32 circles, and native save/restore must match"
            );
        });
    }

    #[test]
    fn lut32_fill_and_stroke_circles_match_blend_style_bit_for_bit() {
        let (w, h) = (64, 64);
        let init_grad = || -> Vec<Cell<u8>> {
            (0..(w * h * 4) as usize)
                .map(|i| Cell::new(((i * 37 + 11) % 256) as u8))
                .collect()
        };
        let clips = [
            C2dClip::None,
            C2dClip::Rect {
                x0: 8,
                y0: 10,
                x1: 52,
                y1: 54,
            },
        ];
        let cases = [
            (20.0, 20.0, 3.0, 1.0, [255, 99, 132, 128], 1.0),
            (32.4, 28.7, 7.5, 2.0, [54, 162, 235, 200], 0.5),
            (10.0, 12.0, 6.0, 1.5, [255, 206, 86, 90], 0.75), // clipped left
            (50.0, 50.0, 5.0, 3.0, [75, 192, 192, 180], 0.6), // clipped right/bottom
            (24.5, 24.5, 0.5, 2.0, [153, 102, 255, 110], 0.8), // solid-disk stroke + 5th color (evicts 4-slot LRU)
        ];
        let id = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        for clip in &clips {
            for &(cx, cy, r, lw, rgba, ga) in &cases {
                let lw: f64 = lw;
                let fc = FastCircle {
                    cx,
                    cy,
                    r,
                    start: 0.0,
                    end: std::f64::consts::TAU,
                    ccw: false,
                    closed: true,
                };
                let style = BlendStyle::new(rgba, ga);

                let mut fill_cache = None;
                let mut stroke_cache = None;
                let b_lut_fill = init_grad();
                let b_ref_fill = init_grad();
                let t1 = if ga >= 1.0 {
                    let fb = FastBlend255::from_rgba_opaque_ga(rgba);
                    circle_fast255_rows(&b_lut_fill, clip, w, h, fc, id, None, &fb).is_some()
                } else {
                    let e = resolve_cached_blend_entry(&mut fill_cache, rgba, ga);
                    if let Some(fb) = &e.fast255 {
                        circle_fast255_rows(&b_lut_fill, clip, w, h, fc, id, None, fb).is_some()
                    } else {
                        circle_blend_lut_rows(&b_lut_fill, clip, w, h, fc, id, None, &e.lut)
                            .is_some()
                    }
                };
                let t2 = fill_fast_circle(&b_ref_fill, clip, w, h, fc, id, style.as_ref());
                assert_eq!(t1, t2);
                assert_eq!(
                    snap(&b_lut_fill),
                    snap(&b_ref_fill),
                    "fill fast255/lut mismatch"
                );

                let b_lut_stroke = init_grad();
                let b_ref_stroke = init_grad();
                let hw = Some(lw.max(1.0) * 0.5);
                let s1 = if ga >= 1.0 {
                    let fb = FastBlend255::from_rgba_opaque_ga(rgba);
                    circle_fast255_rows(&b_lut_stroke, clip, w, h, fc, id, hw, &fb).is_some()
                } else {
                    let e = resolve_cached_blend_entry(&mut stroke_cache, rgba, ga);
                    if let Some(fb) = &e.fast255 {
                        circle_fast255_rows(&b_lut_stroke, clip, w, h, fc, id, hw, fb).is_some()
                    } else {
                        circle_blend_lut_rows(&b_lut_stroke, clip, w, h, fc, id, hw, &e.lut)
                            .is_some()
                    }
                };
                let s2 = stroke_fast_circle(&b_ref_stroke, clip, w, h, fc, id, lw, style.as_ref());
                assert_eq!(s1, s2);
                assert_eq!(
                    snap(&b_lut_stroke),
                    snap(&b_ref_stroke),
                    "stroke fast255/lut mismatch"
                );
            }
        }
    }

    #[test]
    fn p1_16_remove_c2d_native_batch_reclaims_unpaired_save_style_stacks() {
        use crate::webidl::canvas::canvas_api::install_canvas_api;
        use crate::webidl::canvas::canvas2d_elem::install_canvas2d;
        use crate::webidl::canvas::canvas2d_raster::{
            c2d_id_of, remove_c2d_native_batch, reset_c2d_native, with_c2d_native,
        };
        use crate::webidl::core::v8_util::priv_get_fn;
        use diting_runtime::vm::Vm;

        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            install_canvas2d(scope, global);
            install_canvas_api(scope, global);

            let get_ctx = priv_get_fn(scope, global, b"diting#g:canvasGetContext")
                .expect("canvasGetContext installed");
            let mk_ctx = |sc: &mut v8::PinScope<'_, '_>, name: &str| {
                let canvas = v8::Object::new(sc);
                let wk = v8::String::new(sc, "width").unwrap();
                let hk = v8::String::new(sc, "height").unwrap();
                let _ = canvas.set(sc, wk.into(), v8::Integer::new(sc, 32).into());
                let _ = canvas.set(sc, hk.into(), v8::Integer::new(sc, 32).into());
                let mode = v8::String::new(sc, "2d").unwrap();
                let ctx = v8::Local::<v8::Object>::try_from(
                    get_ctx.call(sc, canvas.into(), &[mode.into()]).unwrap(),
                )
                .unwrap();
                let k = v8::String::new(sc, name).unwrap();
                let _ = global.set(sc, k.into(), ctx.into());
                c2d_id_of(sc, ctx).expect("packed c2d_id")
            };
            let id1 = mk_ctx(scope, "__c1");
            let id2 = mk_ctx(scope, "__c2");

            let src = v8::String::new(
                scope,
                r#"
                __c1.fillStyle = '#112233';
                __c1.save();
                __c1.fillStyle = '#445566';
                __c1.save();
                __c1.fillStyle = '#778899';
                __c1.save();

                __c2.fillStyle = '#aa0000';
                __c2.save();
                __c2.fillStyle = '#00aa00';
                "#,
            )
            .unwrap();
            let script = v8::Script::compile(scope, src, None).unwrap();
            script.run(scope).unwrap();

            assert_eq!(with_c2d_native(id1, |ns| ns.style_stack.len()), Some(3));
            assert_eq!(with_c2d_native(id2, |ns| ns.style_stack.len()), Some(1));

            // Batch removal drops id1's NativeC2dState + its inline style_stack
            // with zero orphaned thread-local HashMap entries left behind.
            remove_c2d_native_batch(&[id1]);
            assert!(
                with_c2d_native(id1, |ns| ns.style_stack.len()).is_none(),
                "id1 state and style_stack must be reclaimed by remove_c2d_native_batch"
            );

            // Sibling id2 keeps its saved style stack and restores cleanly.
            assert_eq!(with_c2d_native(id2, |ns| ns.style_stack.len()), Some(1));
            let restore_src = v8::String::new(scope, "__c2.restore(); __c2.fillStyle;").unwrap();
            let restore_script = v8::Script::compile(scope, restore_src, None).unwrap();
            let restored = restore_script
                .run(scope)
                .unwrap()
                .to_rust_string_lossy(scope);
            assert_eq!(restored, "#aa0000");
            assert_eq!(with_c2d_native(id2, |ns| ns.style_stack.len()), Some(0));

            // Reset clears unpaired save stacks, and batch removal drops id2 cleanly.
            let save_again = v8::String::new(scope, "__c2.save(); __c2.save();").unwrap();
            v8::Script::compile(scope, save_again, None)
                .unwrap()
                .run(scope)
                .unwrap();
            assert_eq!(with_c2d_native(id2, |ns| ns.style_stack.len()), Some(2));
            reset_c2d_native(id2);
            assert_eq!(with_c2d_native(id2, |ns| ns.style_stack.len()), Some(0));
            remove_c2d_native_batch(&[id2]);
            assert!(with_c2d_native(id2, |_| ()).is_none());
        });
    }

    #[test]
    fn fast_blend255_neon_and_swar_match_blend_style_all_span_lengths() {
        let cases: [([u8; 4], f64); 7] = [
            ([255, 99, 132, 128], 1.0),
            ([54, 162, 235, 1], 1.0),
            ([17, 240, 88, 254], 1.0),
            ([200, 100, 50, 180], 0.5),
            ([255, 99, 132, 255], 0.65),
            ([12, 34, 56, 200], 0.35),
            ([250, 125, 0, 170], 0.75),
        ];
        let mut cache = None;
        for (rgba, ga) in cases {
            let style = BlendStyle::new(rgba, ga);
            let entry = resolve_cached_blend_entry(&mut cache, rgba, ga);
            if ga >= 1.0 && (1..=254).contains(&rgba[3]) {
                let fb = FastBlend255::from_rgba_opaque_ga(rgba);
                for seed in 0..256u32 {
                    let px = [
                        seed as u8,
                        seed.wrapping_mul(3) as u8,
                        seed.wrapping_mul(7).wrapping_add(11) as u8,
                        255u8.wrapping_sub(seed as u8),
                    ];
                    let got_swar = fb.blend_u32_swar(u32::from_ne_bytes(px)).to_ne_bytes();
                    let ref_cell: Vec<Cell<u8>> = px.iter().map(|&b| Cell::new(b)).collect();
                    style.as_ref().fill_slice_unchecked(&ref_cell);
                    assert_eq!(got_swar, snap(&ref_cell).as_slice(), "swar rgba={rgba:?}");
                }
            }
            for span_len in [0i32, 1, 2, 3, 4, 5, 7, 8, 9, 16, 17] {
                let w = 24;
                let mk = || -> Vec<Cell<u8>> {
                    (0..(w * 4) as usize)
                        .map(|i| Cell::new(((i * 37 + 13) & 255) as u8))
                        .collect()
                };
                let b_fast = mk();
                let b_ref = mk();
                let x0 = 3;
                let x1 = x0 + span_len;
                if ga >= 1.0 && (1..=254).contains(&rgba[3]) {
                    let fb = FastBlend255::from_rgba_opaque_ga(rgba);
                    blend_cells32_fast255(&b_fast, 0, x0, x1, &fb);
                } else if let Some(fb) = &entry.fast255 {
                    blend_cells32_fast255(&b_fast, 0, x0, x1, fb);
                } else {
                    blend::blend_cells32_blend_lut(&b_fast, 0, x0, x1, &entry.lut);
                }
                style.fill_span_unclipped(&b_ref, w, 1, 0, x0, x1);
                assert_eq!(
                    snap(&b_fast),
                    snap(&b_ref),
                    "span_len={span_len} rgba={rgba:?} ga={ga}"
                );
            }
            if ga >= 1.0 && (1..=254).contains(&rgba[3]) {
                let (w, h) = (19, 7);
                let mk = || -> Vec<Cell<u8>> {
                    (0..(w * h * 4) as usize)
                        .map(|i| Cell::new(((i * 29 + 5) & 255) as u8))
                        .collect()
                };
                let b_rect = mk();
                let b_ref = mk();
                blend::fill_rect_aligned_fast255(&b_rect, w, 2, 1, 15, 6, rgba);
                for py in 1..6 {
                    style.fill_span_unclipped(&b_ref, w, h, py, 2, 15);
                }
                assert_eq!(
                    snap(&b_rect),
                    snap(&b_ref),
                    "fillRect fast255 rgba={rgba:?}"
                );
            }
        }
    }

    #[test]
    fn v8_hot_style_cache_text_align_baseline_and_flat_stack() {
        use crate::webidl::canvas::canvas_api::install_canvas_api;
        use crate::webidl::canvas::canvas2d_elem::install_canvas2d;
        use crate::webidl::core::v8_util::priv_get_fn;
        use diting_runtime::vm::Vm;

        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            install_canvas2d(scope, global);
            install_canvas_api(scope, global);
            let get_ctx = priv_get_fn(scope, global, b"diting#g:canvasGetContext")
                .expect("canvasGetContext installed");
            let canvas = v8::Object::new(scope);
            let wk = v8::String::new(scope, "width").unwrap();
            let hk = v8::String::new(scope, "height").unwrap();
            let _ = canvas.set(scope, wk.into(), v8::Integer::new(scope, 32).into());
            let _ = canvas.set(scope, hk.into(), v8::Integer::new(scope, 32).into());
            let mode = v8::String::new(scope, "2d").unwrap();
            let ctx = get_ctx.call(scope, canvas.into(), &[mode.into()]).unwrap();
            let ck = v8::String::new(scope, "__ctx").unwrap();
            let _ = global.set(scope, ck.into(), ctx);

            let src = v8::String::new(
                scope,
                r#"
                (() => {
                    const c = __ctx;
                    // Repeat identical string sets hit slot-3/4 zero-TLS cache.
                    const col = 'rgba(255, 99, 132, 0.5)';
                    for (let i = 0; i < 8; i++) {
                        c.fillStyle = col;
                        c.strokeStyle = '#112233';
                    }
                    if (c.fillStyle !== col || c.strokeStyle !== '#112233') throw new Error('repeat');
                    if (c.textAlign !== 'start' || c.textBaseline !== 'alphabetic') throw new Error('defaults');
                    c.textAlign = 'center';
                    c.textBaseline = 'middle';
                    c.textAlign = 'bogus';
                    c.textBaseline = 'bogus';
                    if (c.textAlign !== 'center' || c.textBaseline !== 'middle') throw new Error('invalid ignored');

                    // Nested flat-stack save/restore across color, gradient, lineCap, and text alignment.
                    c.save();
                    c.fillStyle = '#00ff00';
                    c.strokeStyle = '#ff0000';
                    c.textAlign = 'right';
                    c.textBaseline = 'top';
                    c.lineCap = 'round';
                    c.save();
                    const g = c.createLinearGradient(0, 0, 10, 10);
                    c.fillStyle = g;
                    if (c.fillStyle !== g) throw new Error('grad get');
                    c.restore();
                    if (c.fillStyle !== '#00ff00') throw new Error('inner restore fill');
                    if (c.strokeStyle !== '#ff0000') throw new Error('inner restore stroke');
                    if (c.textAlign !== 'right' || c.textBaseline !== 'top') throw new Error('inner restore text');
                    if (c.lineCap !== 'round') throw new Error('inner restore lineCap');
                    c.restore();
                    if (c.fillStyle !== col) throw new Error('outer restore fill: ' + c.fillStyle);
                    if (c.strokeStyle !== '#112233') throw new Error('outer restore stroke');
                    if (c.textAlign !== 'center' || c.textBaseline !== 'middle') throw new Error('outer restore text');
                    if (c.lineCap !== 'butt') throw new Error('outer restore lineCap default: ' + c.lineCap);

                    // Reset must clear slot-3/4 cache and restore defaults.
                    c.reset();
                    if (c.fillStyle !== '#000000' || c.strokeStyle !== '#000000') throw new Error('reset paint');
                    if (c.textAlign !== 'start' || c.textBaseline !== 'alphabetic') throw new Error('reset text');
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
    fn wave17b_neon_circle_fast255_and_opaque_exact_parity_and_bench() {
        let (w, h) = (128, 128);
        let init = [18u8, 37, 91, 200];
        let clips = [
            C2dClip::None,
            C2dClip::Rect {
                x0: 15,
                y0: 12,
                x1: 103,
                y1: 111,
            },
        ];
        let m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        let radii = [0.75, 1.5, 2.5, 3.0, 5.25, 8.0, 14.5, 33.0];
        let centers = [(64.0, 64.0), (63.3, 64.7), (16.2, 13.8), (102.6, 110.4)];
        for clip in &clips {
            for &r in &radii {
                for &(cx, cy) in &centers {
                    let fc = FastCircle {
                        cx,
                        cy,
                        r,
                        start: 0.0,
                        end: std::f64::consts::TAU,
                        ccw: false,
                        closed: true,
                    };
                    // 1. Translucent fill parity: HoistedFastBlend255 + NEON f64x2 vs BlendLut scalar
                    let rgba = [255, 99, 132, 128];
                    let fb = FastBlend255::from_rgba_opaque_ga(rgba);
                    let style = BlendStyle::new(rgba, 1.0);
                    let b_neon = mk_buf(w, h, init);
                    let b_ref = mk_buf(w, h, init);
                    circle_fast255_rows(&b_neon, clip, w, h, fc, m, None, &fb);
                    fill_fast_circle(&b_ref, clip, w, h, fc, m, style.as_ref());
                    assert_eq!(
                        snap(&b_neon),
                        snap(&b_ref),
                        "fill255 parity r={r} c=({cx},{cy})"
                    );

                    // 2. Translucent stroke parity across thin & thick line widths
                    for lw in [1.0f64, 1.5, 2.0, 4.0] {
                        let s_neon = mk_buf(w, h, init);
                        let s_ref = mk_buf(w, h, init);
                        circle_fast255_rows(
                            &s_neon,
                            clip,
                            w,
                            h,
                            fc,
                            m,
                            Some(lw.max(1.0) * 0.5),
                            &fb,
                        );
                        stroke_fast_circle(&s_ref, clip, w, h, fc, m, lw, style.as_ref());
                        assert_eq!(
                            snap(&s_neon),
                            snap(&s_ref),
                            "stroke255 parity r={r} lw={lw} c=({cx},{cy})"
                        );
                    }

                    // 3. Opaque fill & stroke parity vs scalar equation
                    let op_rgba = [54, 162, 235, 255];
                    let o_neon = mk_buf(w, h, init);
                    fill_fast_circle(&o_neon, clip, w, h, fc, m, BlendStyleRef::Opaque(op_rgba));
                    let o_ref = mk_buf(w, h, init);
                    let g = prep_circle_geom(clip, w, h, fc, m, 0.0);
                    if let Some(g) = g {
                        let r2 = g.tr * g.tr;
                        for py in g.py0..=g.py1 {
                            let dy = (py as f64 + 0.5) - cy;
                            let rem = r2 - dy * dy;
                            if rem > 0.0 {
                                let dx = rem.sqrt();
                                let x0 = (cx - 0.5 - dx).ceil().clamp(g.bx0_f, g.bx1_f) as i32;
                                let x1 = (cx - 0.5 + dx).ceil().clamp(g.bx0_f, g.bx1_f) as i32;
                                for px in x0..x1 {
                                    let idx = ((py * w + px) * 4) as usize;
                                    for c in 0..4 {
                                        o_ref[idx + c].set(op_rgba[c]);
                                    }
                                }
                            }
                        }
                    }
                    assert_eq!(
                        snap(&o_neon),
                        snap(&o_ref),
                        "opaque parity r={r} c=({cx},{cy})"
                    );
                }
            }
        }

        // Microbenchmark: 10,000 Chart.js scatter circles (fill255 + stroke255 + opaque)
        let (bw, bh) = (800, 400);
        let buf = mk_buf(bw, bh, [0, 0, 0, 0]);
        let fb_fill = FastBlend255::from_rgba_opaque_ga([255, 99, 132, 128]);
        let fb_stroke = FastBlend255::from_rgba_opaque_ga([255, 99, 132, 200]);
        let op = BlendStyleRef::Opaque([54, 162, 235, 255]);
        let t0 = std::time::Instant::now();
        for i in 0..10_000usize {
            let cx = 20.0 + ((i * 37) % 760) as f64 + 0.37;
            let cy = 20.0 + ((i * 53) % 360) as f64 + 0.61;
            let r = 3.0 + (i % 7) as f64;
            let fc = FastCircle {
                cx,
                cy,
                r,
                start: 0.0,
                end: std::f64::consts::TAU,
                ccw: false,
                closed: true,
            };
            circle_fast255_rows(&buf, &C2dClip::None, bw, bh, fc, m, None, &fb_fill);
            circle_fast255_rows(&buf, &C2dClip::None, bw, bh, fc, m, Some(0.75), &fb_stroke);
            fill_fast_circle(&buf, &C2dClip::None, bw, bh, fc, m, op);
        }
        eprintln!(
            "wave17b_circle_10k_fill255_stroke255_opaque: elapsed={:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn wave17b_dirty_rows_clear_rect_and_same_size_resize_reuse() {
        use crate::webidl::canvas::canvas_api::install_canvas_api;
        use crate::webidl::canvas::canvas2d_elem::install_canvas2d;
        use crate::webidl::canvas::canvas2d_raster::{
            c2d_ab_of, c2d_id_of, c2d_state, init_c2d_state, with_c2d_native, with_c2d_native_mut,
        };
        use crate::webidl::core::v8_util::priv_get_fn;

        let mut vm = diting_runtime::vm::Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            install_canvas2d(scope, global);
            install_canvas_api(scope, global);
            let get_ctx = priv_get_fn(scope, global, b"diting#g:canvasGetContext")
                .expect("canvasGetContext installed");
            let canvas = v8::Object::new(scope);
            let wk = v8::String::new(scope, "width").unwrap();
            let hk = v8::String::new(scope, "height").unwrap();
            let _ = canvas.set(scope, wk.into(), v8::Integer::new(scope, 200).into());
            let _ = canvas.set(scope, hk.into(), v8::Integer::new(scope, 100).into());
            let mode = v8::String::new(scope, "2d").unwrap();
            let ctx = v8::Local::<v8::Object>::try_from(
                get_ctx.call(scope, canvas.into(), &[mode.into()]).unwrap(),
            )
            .unwrap();
            let id = c2d_id_of(scope, ctx).expect("packed c2d_id");

            // Fresh canvas starts clean (`dirty_y0 >= dirty_y1`).
            let (d0, d1) = with_c2d_native(id, |ns| (ns.dirty_y0, ns.dirty_y1)).unwrap();
            assert!(d0 >= d1, "fresh canvas must start clean");

            // Paint a small circle around y=40..50 -> dirty_y0..dirty_y1 stays tight.
            with_c2d_native_mut(id, |ns| {
                ns.fill_rgba = Some([255, 0, 0, 255]);
                ns.exec_path_cmd(C2dPathCmd::Arc(
                    50.0,
                    45.0,
                    5.0,
                    0.0,
                    std::f64::consts::TAU,
                    false,
                ));
            });
            assert!(try_fast_fill_native(id));
            let (d0, d1) = with_c2d_native(id, |ns| (ns.dirty_y0, ns.dirty_y1)).unwrap();
            assert!(
                d0 >= 38 && d1 <= 52 && d0 < d1,
                "tight dirty rows: {d0}..{d1}"
            );

            // Partial clearRect from top shrinks dirty_y0; full clearRect marks clean.
            assert!(try_fast_clear_rect_native(id, 0.0, 0.0, 200.0, 45.0));
            let (d0, d1) = with_c2d_native(id, |ns| (ns.dirty_y0, ns.dirty_y1)).unwrap();
            assert_eq!(d0, 45);
            assert!(d1 <= 52);
            assert!(try_fast_clear_rect_native(id, 0.0, 0.0, 200.0, 100.0));
            let (d0, d1, all_zero) = with_c2d_native(id, |ns| {
                let z = ns
                    .backing_store
                    .as_deref()
                    .unwrap()
                    .iter()
                    .all(|c| c.get() == 0);
                (ns.dirty_y0, ns.dirty_y1, z)
            })
            .unwrap();
            assert!(
                d0 >= d1 && all_zero,
                "full clear must zero and reset dirty band"
            );

            // Paint again, then same-size resize reuses ArrayBuffer and zeroes dirty rows.
            let st_before = c2d_state(scope, global, ctx).unwrap();
            let ab_before = c2d_ab_of(scope, ctx, st_before).unwrap();
            assert!(try_fast_fill_rect_native(id, 10.0, 20.0, 30.0, 15.0));
            init_c2d_state(scope, global, ctx, 200, 100, false);
            let st_after = c2d_state(scope, global, ctx).unwrap();
            let ab_after = c2d_ab_of(scope, ctx, st_after).unwrap();
            assert!(
                ab_before.strict_equals(ab_after.into()),
                "same-size resize must reuse ArrayBuffer"
            );
            let all_zero = with_c2d_native(id, |ns| {
                ns.dirty_y0 >= ns.dirty_y1
                    && ns
                        .backing_store
                        .as_deref()
                        .unwrap()
                        .iter()
                        .all(|c| c.get() == 0)
            })
            .unwrap();
            assert!(all_zero, "reused backing store must be fully zeroed");
        });
    }

    #[test]
    fn wave21c_fast_canvas_color_parser_exact_parity() {
        use super::super::canvas2d_elem::parse_css_color;
        let samples = [
            "",
            "   ",
            "none",
            "NONE",
            "black",
            "WHITE",
            "transparent",
            "#000",
            "#fff",
            "#f0a",
            "#f0a8",
            "#123456",
            "#abcdef",
            "#ABCDEF",
            "#12345678",
            "rgb(0, 0, 0)",
            "rgb(255, 99, 132)",
            "RGB( 10 , 200 , 300 )",
            "rgba(54, 162, 235, 0)",
            "rgba(54, 162, 235, 1)",
            "rgba(54, 162, 235, 0.5)",
            "rgba(54, 162, 235, .25)",
            "rgba(54, 162, 235, 0.1234567890123456)",
            "rgba(255, 159, 64, 0.431298743912874934)",
            "rgba(0,0,0,0.1)",
            "rgba(12, 34, 56, 1.5)",
        ];
        for s in samples {
            let fast = blend::try_parse_fast_canvas_color(s)
                .unwrap_or_else(|| panic!("expected fast parse hit for {s:?}"));
            let slow = parse_css_color(s);
            assert_eq!(fast, slow, "mismatch for {s:?}");
        }
        for i in 0..=1000 {
            let s = format!("rgba(123, 45, 67, {:.3})", f64::from(i) / 1000.0);
            let fast = blend::try_parse_fast_canvas_color(&s).unwrap();
            let slow = parse_css_color(&s);
            assert_eq!(fast, slow, "alpha step mismatch for {s}");
        }
        // Exotic forms must decline fast path and fall back to full CSS parser.
        for exotic in [
            "hsl(120, 50%, 50%)",
            "rgb(50%, 50%, 50%)",
            "rgba(10, 20, 30, 50%)",
            "rgb(10 20 30 / 0.5)",
            "rgb(-5, 10, 20)",
            "rgb(12.5, 10, 20)",
            "rgb(10,,20,30)",
            "rgba(10, 20, 30, )",
            "#12345",
            "rebeccapurple",
        ] {
            assert!(
                blend::try_parse_fast_canvas_color(exotic).is_none(),
                "expected fallback for {exotic:?}"
            );
        }
    }

    #[test]
    fn wave21c_painter_fill_stroke_and_scan_stack_exact_parity() {
        use super::super::canvas2d_clip::fill_subs_aligned_painter;
        use super::super::canvas2d_raster::each_span;
        use super::super::canvas2d_stroke::{stroke_subs_painter, stroke_subs_ref};
        use super::super::path2d::SubPath;
        let (w, h) = (96, 80);
        let snap = |b: &[Cell<u8>]| -> Vec<u8> { b.iter().map(Cell::get).collect() };
        let mk = || -> Vec<Cell<u8>> {
            (0..(w * h * 4) as usize)
                .map(|i| Cell::new(((i * 53 + 17) & 255) as u8))
                .collect()
        };
        let mk_sub = |pts: Vec<[f64; 2]>, closed: bool| SubPath { pts, closed };
        let id_mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        let scale_mat = [1.5, 0.0, 0.0, 1.25, 3.0, 2.0];
        let clip_none = C2dClip::None;
        let mut star = Vec::new();
        for i in 0..40 {
            let ang = f64::from(i) * std::f64::consts::TAU / 40.0;
            let rad = if i % 2 == 0 { 30.0 } else { 14.0 };
            star.push([48.0 + rad * ang.cos(), 40.0 + rad * ang.sin()]);
        }
        let shapes: Vec<Vec<SubPath>> = vec![
            vec![mk_sub(
                vec![[10.0, 12.0], [50.0, 12.0], [50.0, 44.0], [10.0, 44.0]],
                true,
            )],
            vec![mk_sub(vec![[12.0, 10.0], [74.0, 28.0], [26.0, 68.0]], true)],
            vec![mk_sub(
                vec![[14.2, 8.3], [70.7, 15.1], [62.4, 66.9], [18.9, 54.6]],
                true,
            )],
            vec![mk_sub(star, true)],
        ];
        for (rgba, ga) in [
            ([210u8, 60, 40, 255], 1.0f64),
            ([54, 162, 235, 128], 1.0),
            ([255, 159, 64, 180], 0.55),
        ] {
            let style = BlendStyle::new(rgba, ga);
            let mut lut_slot = None;
            let entry = resolve_cached_blend(&mut lut_slot, rgba, ga);
            for mat in [id_mat, scale_mat] {
                for subs in &shapes {
                    let b_fast = mk();
                    let b_ref = mk();
                    let _ = if ga >= 1.0 && rgba[3] == 255 {
                        let p = blend::OpaqueSpanPainter::new(rgba);
                        fill_subs_aligned_painter(&b_fast, &clip_none, w, h, subs, mat, false, &p)
                    } else if ga >= 1.0 && (1..=254).contains(&rgba[3]) {
                        let p = blend::FastBlend255SpanPainter::from_rgba_opaque_ga(rgba);
                        fill_subs_aligned_painter(&b_fast, &clip_none, w, h, subs, mat, false, &p)
                    } else if let blend::BlendStyleRef::Lut(lut) = entry {
                        let p = blend::BlendLutSpanPainter(lut);
                        fill_subs_aligned_painter(&b_fast, &clip_none, w, h, subs, mat, false, &p)
                    } else {
                        None
                    };
                    let polys: Vec<Vec<[f64; 2]>> = subs
                        .iter()
                        .map(|sub| {
                            sub.pts
                                .iter()
                                .map(|&[x, y]| [mat[0] * x + mat[4], mat[3] * y + mat[5]])
                                .collect()
                        })
                        .collect();
                    each_span(&polys, false, w, h, |py, x0, x1| {
                        style.fill_span_unclipped(&b_ref, w, h, py, x0, x1);
                    });
                    assert_eq!(
                        snap(&b_fast),
                        snap(&b_ref),
                        "fill parity rgba={rgba:?} ga={ga}"
                    );
                }
            }
        }

        // Stroke painter parity: axis-aligned + all 4 diagonal quadrants + steep/shallow slopes.
        let stroke_shapes: Vec<Vec<SubPath>> = vec![
            vec![mk_sub(
                vec![[8.0, 10.0], [82.0, 10.0], [82.0, 62.0], [8.0, 62.0]],
                true,
            )],
            vec![mk_sub(
                vec![[10.0, 12.0], [78.0, 64.0], [16.0, 60.0], [70.0, 14.0]],
                false,
            )],
            vec![mk_sub(
                vec![[5.5, 18.25], [88.5, 21.75], [30.25, 75.5], [27.0, 4.5]],
                false,
            )],
        ];
        let stride = (w as usize) * 4;
        for rad in [1i32, 2, 4] {
            for (rgba, ga) in [([30u8, 120, 220, 255], 1.0f64), ([220, 40, 90, 160], 1.0)] {
                let style = BlendStyle::new(rgba, ga);
                for subs in &stroke_shapes {
                    let b_fast = mk();
                    let b_ref = mk();
                    let base_ptr = b_fast.as_ptr() as *mut u8;
                    if rgba[3] == 255 {
                        let p = blend::OpaqueSpanPainter::new(rgba);
                        stroke_subs_painter(
                            base_ptr, stride, &clip_none, w, h, id_mat, subs, rad, &p,
                        );
                    } else {
                        let p = blend::FastBlend255SpanPainter::from_rgba_opaque_ga(rgba);
                        stroke_subs_painter(
                            base_ptr, stride, &clip_none, w, h, id_mat, subs, rad, &p,
                        );
                    }
                    stroke_subs_ref(&b_ref, &clip_none, w, h, id_mat, subs, rad, style.as_ref());
                    assert_eq!(
                        snap(&b_fast),
                        snap(&b_ref),
                        "stroke parity rad={rad} rgba={rgba:?}"
                    );
                }
            }
        }
    }
}
