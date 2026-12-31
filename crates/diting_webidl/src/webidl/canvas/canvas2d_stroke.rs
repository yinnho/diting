//! Fast painter-direct Canvas2D polyline & segment stroke rasterizer.
//!
//! Splits diagonal segments into top cap, branch-free interior parallelogram
//! band, and bottom cap, and dispatches axis-aligned segments (`dx == 0 || dy == 0`)
//! directly to hoisted width-specialized `CircleSpanPainter::paint_rect` with
//! `row_ptr += stride` stepping and exact IEEE-754 pixel parity.

use std::cell::Cell;
use v8::Local;

use super::canvas_api::PRIV_C2D_ATTR;
use super::canvas_font::PRIV_C2D_FONT;
use super::canvas2d_circle::blend::{CircleSpanPainter, OpaqueSpanPainter};
use super::canvas2d_circle::{pop_restore_native_style_snap, push_native_style_snap};
use super::canvas2d_clip::C2dClip;
use super::canvas2d_draw::clone_line_dash_arr;
use super::canvas2d_fast_api::{get_istr, set_istr};
use super::canvas2d_raster::{
    BlendStyleRef, C2D_PACKED_FIELD_COUNT, SubPath, c2d_invalidate_font, tp_pt, with_c2d_native_mut,
};
use crate::webidl::core::v8_util::{as_arr, priv_get, priv_get_obj, priv_set};

#[inline]
#[allow(clippy::too_many_arguments)]
fn write_span_fast(
    buf: &[Cell<u8>],
    cm: Option<&[u8]>,
    w: i32,
    h: i32,
    stride: usize,
    full_buf: bool,
    py: i32,
    sx0: i32,
    sx1_incl: i32,
    style: BlendStyleRef<'_>,
) {
    if let Some(mask) = cm {
        for px in sx0..=sx1_incl {
            style.set_pixel_mask(buf, mask, w, h, px, py);
        }
    } else if full_buf {
        let row = (py as usize) * stride;
        if let BlendStyleRef::Opaque(rgba) = style
            && ((buf.as_ptr() as usize) & 3) == 0
        {
            let n = (sx1_incl + 1 - sx0) as usize;
            if n > 0 {
                // SAFETY: 4-byte aligned full buffer, bounds verified by caller.
                unsafe {
                    OpaqueSpanPainter::new(rgba)
                        .paint_span((buf.as_ptr() as *mut u8).add(row + (sx0 as usize) * 4), n);
                }
            }
        } else {
            style.fill_slice_unchecked(
                &buf[row + (sx0 as usize) * 4..row + ((sx1_incl + 1) as usize) * 4],
            );
        }
    } else {
        style.fill_span_unclipped(buf, w, h, py, sx0, sx1_incl + 1);
    }
}

/// Core exact single-pass scanline segment rasterizer parameterized over a
/// painter directly writing aligned RGBA rows (`paint_rect` for axis-aligned
/// segments, `paint_ring_span` for diagonal spans) and tracking painted Y range.
#[cfg_attr(not(debug_assertions), inline(always))]
#[allow(clippy::too_many_arguments)]
pub(super) fn stamp_seg_painter<P: CircleSpanPainter>(
    base_ptr: *mut u8,
    stride: usize,
    cx0: i32,
    cy0: i32,
    cx1: i32,
    cy1: i32,
    p: [f64; 2],
    q: [f64; 2],
    rad: i32,
    painter: &P,
    dirty_y0: &mut i32,
    dirty_y1: &mut i32,
) {
    if !p[0].is_finite() || !p[1].is_finite() || !q[0].is_finite() || !q[1].is_finite() {
        return;
    }
    let rad_f = rad as f64;
    let (min_x, max_x) = (p[0].min(q[0]) - rad_f, p[0].max(q[0]) + rad_f);
    let (min_y, max_y) = (p[1].min(q[1]) - rad_f, p[1].max(q[1]) + rad_f);
    if max_x <= (cx0 - 1) as f64
        || min_x >= cx1 as f64
        || max_y <= (cy0 - 1) as f64
        || min_y >= cy1 as f64
    {
        return;
    }
    let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
    let reach = rad_f + 0.5;
    let (bx0, bx1) = (
        (min_x.floor() as i32).max(cx0),
        (max_x.ceil() as i32).min(cx1 - 1),
    );
    let (by0, by1) = (
        (min_y.floor() as i32).max(cy0),
        (max_y.ceil() as i32).min(cy1 - 1),
    );
    if bx0 > bx1 || by0 > by1 {
        return;
    }
    if dy == 0.0 || dx == 0.0 {
        let (x_lo_f, x_hi_f) = (p[0].min(q[0]), p[0].max(q[0]));
        let (y_lo_f, y_hi_f) = (p[1].min(q[1]), p[1].max(q[1]));
        let mut rx0 = ((x_lo_f - reach).ceil() as i32).max(bx0);
        let mut rx1 = ((x_hi_f + reach).floor() as i32).min(bx1);
        let mut ry0 = ((y_lo_f - reach).ceil() as i32).max(by0);
        let mut ry1 = ((y_hi_f + reach).floor() as i32).min(by1);
        while rx0 <= rx1 && (x_lo_f - rx0 as f64) > reach {
            rx0 += 1;
        }
        while rx1 >= rx0 && (rx1 as f64 - x_hi_f) > reach {
            rx1 -= 1;
        }
        while ry0 <= ry1 && (y_lo_f - ry0 as f64) > reach {
            ry0 += 1;
        }
        while ry1 >= ry0 && (ry1 as f64 - y_hi_f) > reach {
            ry1 -= 1;
        }
        if rx0 <= rx1 && ry0 <= ry1 {
            // SAFETY: `[rx0..=rx1, ry0..=ry1]` is clamped to `[cx0..cx1, cy0..cy1]`.
            unsafe { painter.paint_rect(base_ptr, stride, ry0, ry1, rx0, rx1) };
            if ry0 < *dirty_y0 {
                *dirty_y0 = ry0;
            }
            if ry1 + 1 > *dirty_y1 {
                *dirty_y1 = ry1 + 1;
            }
        }
        return;
    }
    let len2 = dx * dx + dy * dy;
    let (adx, ady) = (dx.abs(), dy.abs());
    if adx > 1e-3 && ady > 1e-3 && adx < 1e7 && ady < 1e7 {
        let (inv_dx, inv_dy) = (1.0 / dx, 1.0 / dy);
        let slope_x = dx * inv_dy;
        let half_w = reach * len2 / (ady * adx.max(ady));
        let perp_slope = -dy * inv_dx;
        let u1_const = len2 * inv_dx;
        let dx_pos = dx > 0.0;
        let eps = 1e-6 * (1.0 + p[0].abs().max(q[0].abs()).max(reach).max(half_w.min(1e9)));
        let (bx0_f, bx1_f) = (bx0 as f64, bx1 as f64);

        #[inline(always)]
        #[allow(clippy::too_many_arguments)]
        fn refine_and_paint<P: CircleSpanPainter>(
            row_ptr: *mut u8,
            py: i32,
            fy: f64,
            v: f64,
            p: [f64; 2],
            dx: f64,
            dy: f64,
            len2: f64,
            reach: f64,
            lo_f: f64,
            hi_f: f64,
            bx0: i32,
            bx1: i32,
            bx0_f: f64,
            bx1_f: f64,
            eps: f64,
            painter: &P,
            dirty_y0: &mut i32,
            dirty_y1: &mut i32,
        ) {
            if hi_f < bx0_f - eps || lo_f > bx1_f + eps {
                return;
            }
            let mut sx0 = (lo_f.ceil() as i32).max(bx0);
            let mut sx1 = (hi_f.floor() as i32).min(bx1);
            let need_l = lo_f < bx0_f + eps || {
                let frac = sx0 as f64 - lo_f;
                frac <= eps || frac >= 1.0 - eps
            };
            let need_r = hi_f > bx1_f - eps || {
                let frac = hi_f - sx1 as f64;
                frac <= eps || frac >= 1.0 - eps
            };
            if sx0 > sx1 || need_l || need_r {
                let dy_term = v * dy;
                let in_seg = |px: i32| -> bool {
                    let fx = px as f64;
                    let t = (((fx - p[0]) * dx + dy_term) / len2).clamp(0.0, 1.0);
                    (fx - (p[0] + dx * t)).abs() <= reach && (fy - (p[1] + dy * t)).abs() <= reach
                };
                if sx0 > sx1 {
                    if sx0 > bx0 && sx0 - 1 <= bx1 && in_seg(sx0 - 1) {
                        sx0 -= 1;
                        sx1 = sx0;
                    } else if sx1 + 1 >= bx0 && sx1 < bx1 && in_seg(sx1 + 1) {
                        sx1 += 1;
                        sx0 = sx1;
                    } else {
                        return;
                    }
                } else {
                    if need_l {
                        while sx0 > bx0 && in_seg(sx0 - 1) {
                            sx0 -= 1;
                        }
                        while sx0 <= sx1 && !in_seg(sx0) {
                            sx0 += 1;
                        }
                    }
                    if need_r {
                        while sx1 < bx1 && in_seg(sx1 + 1) {
                            sx1 += 1;
                        }
                        while sx1 >= sx0 && !in_seg(sx1) {
                            sx1 -= 1;
                        }
                    }
                    if sx0 > sx1 {
                        return;
                    }
                }
            }
            // SAFETY: `[sx0..=sx1]` is clamped to `[bx0..=bx1]` inside `[cx0..cx1)`.
            unsafe {
                painter.paint_ring_span(row_ptr.add((sx0 as usize) * 4), (sx1 - sx0 + 1) as usize);
            }
            if py < *dirty_y0 {
                *dirty_y0 = py;
            }
            if py + 1 > *dirty_y1 {
                *dirty_y1 = py + 1;
            }
        }

        // Strict interior Y band where neither endpoint cap is within `reach`
        // AND `[u_mid - half_w, u_mid + half_w]` sits strictly inside `[seg_lo, seg_hi]`.
        let (y_lo, y_hi) = (p[1].min(q[1]), p[1].max(q[1]));
        let int_y0 = (((y_lo + reach + 1e-6).floor() as i32) + 1).max(by0);
        let int_y1 = (((y_hi - reach - 1e-6).ceil() as i32) - 1).min(by1);
        let has_interior = int_y0 <= int_y1;

        let paint_cap_band = |band_y0: i32, band_y1: i32, dy0: &mut i32, dy1: &mut i32| {
            if band_y0 > band_y1 {
                return;
            }
            let mut row_ptr = unsafe { base_ptr.add((band_y0 as usize) * stride) };
            for py in band_y0..=band_y1 {
                let fy = py as f64;
                let v = fy - p[1];
                let u0 = v * perp_slope;
                let u1 = u1_const + u0;
                let (seg_lo, seg_hi) = if dx_pos { (u0, u1) } else { (u1, u0) };
                let u_mid = v * slope_x;
                let (m_lo, m_hi) = ((u_mid - half_w).max(seg_lo), (u_mid + half_w).min(seg_hi));
                let (mut u_lo, mut u_hi) = if m_lo <= m_hi + 1e-12 {
                    (m_lo, m_hi)
                } else {
                    (f64::INFINITY, f64::NEG_INFINITY)
                };
                if v.abs() <= reach {
                    let (a, b) = if dx_pos {
                        (-reach, reach.min(u0))
                    } else {
                        ((-reach).max(u0), reach)
                    };
                    if a <= b + 1e-12 {
                        u_lo = u_lo.min(a);
                        u_hi = u_hi.max(b);
                    }
                }
                if (fy - (p[1] + dy)).abs() <= reach {
                    let (a, b) = if dx_pos {
                        ((dx - reach).max(u1), dx + reach)
                    } else {
                        (dx - reach, (dx + reach).min(u1))
                    };
                    if a <= b + 1e-12 {
                        u_lo = u_lo.min(a);
                        u_hi = u_hi.max(b);
                    }
                }
                if u_lo <= u_hi + 1e-9 {
                    refine_and_paint(
                        row_ptr,
                        py,
                        fy,
                        v,
                        p,
                        dx,
                        dy,
                        len2,
                        reach,
                        p[0] + u_lo,
                        p[0] + u_hi,
                        bx0,
                        bx1,
                        bx0_f,
                        bx1_f,
                        eps,
                        painter,
                        dy0,
                        dy1,
                    );
                }
                row_ptr = unsafe { row_ptr.add(stride) };
            }
        };

        if !has_interior {
            paint_cap_band(by0, by1, dirty_y0, dirty_y1);
            return;
        }
        paint_cap_band(by0, int_y0 - 1, dirty_y0, dirty_y1);
        // Fast interior parallelogram band: no cap checks, no `u0`/`u1`/`seg_lo`/`seg_hi`.
        let mut row_ptr = unsafe { base_ptr.add((int_y0 as usize) * stride) };
        for py in int_y0..=int_y1 {
            let fy = py as f64;
            let v = fy - p[1];
            let mid_x = p[0] + v * slope_x;
            refine_and_paint(
                row_ptr,
                py,
                fy,
                v,
                p,
                dx,
                dy,
                len2,
                reach,
                mid_x - half_w,
                mid_x + half_w,
                bx0,
                bx1,
                bx0_f,
                bx1_f,
                eps,
                painter,
                dirty_y0,
                dirty_y1,
            );
            row_ptr = unsafe { row_ptr.add(stride) };
        }
        paint_cap_band(int_y1 + 1, by1, dirty_y0, dirty_y1);
        return;
    }

    let inv_len2 = if len2 > 0.0 { 1.0 / len2 } else { 0.0 };
    let mut row_ptr = unsafe { base_ptr.add((by0 as usize) * stride) };
    for py in by0..=by1 {
        let fy = py as f64;
        let (row_x0, row_x1) = if ady > 1e-9 && adx < 1e12 {
            let (ta, tb) = ((fy - reach - p[1]) / dy, (fy + reach - p[1]) / dy);
            let (t_min_raw, t_max_raw) = (ta.min(tb), ta.max(tb));
            if t_max_raw < -1e-6 || t_min_raw > 1.0 + 1e-6 {
                row_ptr = unsafe { row_ptr.add(stride) };
                continue;
            }
            let cx_a = p[0] + dx * t_min_raw.clamp(0.0, 1.0);
            let cx_b = p[0] + dx * t_max_raw.clamp(0.0, 1.0);
            let rx0 = ((cx_a.min(cx_b) - reach - 1.0).floor() as i32).max(bx0);
            let rx1 = ((cx_a.max(cx_b) + reach + 1.0).ceil() as i32).min(bx1);
            if rx0 > rx1 {
                row_ptr = unsafe { row_ptr.add(stride) };
                continue;
            }
            (rx0, rx1)
        } else {
            (bx0, bx1)
        };
        let dy_term = (fy - p[1]) * dy;
        let mut run_start: Option<i32> = None;
        for px in row_x0..=row_x1 {
            let fx = px as f64;
            let t = (((fx - p[0]) * dx + dy_term) * inv_len2).clamp(0.0, 1.0);
            if (fx - (p[0] + dx * t)).abs() <= reach && (fy - (p[1] + dy * t)).abs() <= reach {
                if run_start.is_none() {
                    run_start = Some(px);
                }
            } else if let Some(s) = run_start.take() {
                unsafe {
                    painter.paint_ring_span(row_ptr.add((s as usize) * 4), (px - s) as usize);
                }
                if py < *dirty_y0 {
                    *dirty_y0 = py;
                }
                if py + 1 > *dirty_y1 {
                    *dirty_y1 = py + 1;
                }
            }
        }
        if let Some(s) = run_start {
            unsafe {
                painter.paint_ring_span(row_ptr.add((s as usize) * 4), (row_x1 - s + 1) as usize);
            }
            if py < *dirty_y0 {
                *dirty_y0 = py;
            }
            if py + 1 > *dirty_y1 {
                *dirty_y1 = py + 1;
            }
        }
        row_ptr = unsafe { row_ptr.add(stride) };
    }
}

/// Painter-direct subpath stroke rasterizer returning the painted Y band `(y0, y1)`
/// (or `None` when nothing was drawn).
#[cfg_attr(not(debug_assertions), inline(always))]
#[allow(clippy::too_many_arguments)]
pub(super) fn stroke_subs_painter<P: CircleSpanPainter>(
    base_ptr: *mut u8,
    stride: usize,
    clip: &C2dClip,
    w: i32,
    h: i32,
    m: [f64; 6],
    subs: &[SubPath],
    rad: i32,
    painter: &P,
) -> Option<(i32, i32)> {
    let (cx0, cy0, cx1, cy1) = clip.rect_bounds(w, h)?;
    let rad = rad.clamp(1, w.max(h).max(1));
    let is_identity =
        m[0] == 1.0 && m[1] == 0.0 && m[2] == 0.0 && m[3] == 1.0 && m[4] == 0.0 && m[5] == 0.0;
    let axis_aligned = m[1] == 0.0 && m[2] == 0.0;
    let (mut dirty_y0, mut dirty_y1) = (h, 0);
    let mut touched = false;
    for s in subs {
        if s.pts.len() < 2 {
            continue;
        }
        touched = true;
        if is_identity {
            let mut p = s.pts[0];
            let p0 = p;
            for &q in &s.pts[1..] {
                stamp_seg_painter(
                    base_ptr,
                    stride,
                    cx0,
                    cy0,
                    cx1,
                    cy1,
                    p,
                    q,
                    rad,
                    painter,
                    &mut dirty_y0,
                    &mut dirty_y1,
                );
                p = q;
            }
            if s.closed {
                stamp_seg_painter(
                    base_ptr,
                    stride,
                    cx0,
                    cy0,
                    cx1,
                    cy1,
                    p,
                    p0,
                    rad,
                    painter,
                    &mut dirty_y0,
                    &mut dirty_y1,
                );
            }
        } else if axis_aligned {
            let (sx, sy, tx, ty) = (m[0], m[3], m[4], m[5]);
            let mut p = [sx * s.pts[0][0] + tx, sy * s.pts[0][1] + ty];
            let p0 = p;
            for &pt in &s.pts[1..] {
                let q = [sx * pt[0] + tx, sy * pt[1] + ty];
                stamp_seg_painter(
                    base_ptr,
                    stride,
                    cx0,
                    cy0,
                    cx1,
                    cy1,
                    p,
                    q,
                    rad,
                    painter,
                    &mut dirty_y0,
                    &mut dirty_y1,
                );
                p = q;
            }
            if s.closed {
                stamp_seg_painter(
                    base_ptr,
                    stride,
                    cx0,
                    cy0,
                    cx1,
                    cy1,
                    p,
                    p0,
                    rad,
                    painter,
                    &mut dirty_y0,
                    &mut dirty_y1,
                );
            }
        } else {
            let mut p = tp_pt(m, s.pts[0][0], s.pts[0][1]);
            let p0 = p;
            for &pt in &s.pts[1..] {
                let q = tp_pt(m, pt[0], pt[1]);
                stamp_seg_painter(
                    base_ptr,
                    stride,
                    cx0,
                    cy0,
                    cx1,
                    cy1,
                    p,
                    q,
                    rad,
                    painter,
                    &mut dirty_y0,
                    &mut dirty_y1,
                );
                p = q;
            }
            if s.closed {
                stamp_seg_painter(
                    base_ptr,
                    stride,
                    cx0,
                    cy0,
                    cx1,
                    cy1,
                    p,
                    p0,
                    rad,
                    painter,
                    &mut dirty_y0,
                    &mut dirty_y1,
                );
            }
        }
    }
    if dirty_y0 < dirty_y1 {
        Some((dirty_y0, dirty_y1))
    } else if touched {
        Some((0, 0))
    } else {
        None
    }
}

/// Closure-based single-pass scanline segment rasterizer used for masked/unaligned
/// clip fallbacks (`stamp_seg_prepared`, `stroke_subs_ref`).
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn stamp_seg_spans(
    cx0: i32,
    cy0: i32,
    cx1: i32,
    cy1: i32,
    p: [f64; 2],
    q: [f64; 2],
    rad: i32,
    mut emit_span: impl FnMut(i32, i32, i32),
) {
    if !p[0].is_finite() || !p[1].is_finite() || !q[0].is_finite() || !q[1].is_finite() {
        return;
    }
    let rad_f = rad as f64;
    let (min_x, max_x) = (p[0].min(q[0]) - rad_f, p[0].max(q[0]) + rad_f);
    let (min_y, max_y) = (p[1].min(q[1]) - rad_f, p[1].max(q[1]) + rad_f);
    if max_x <= (cx0 - 1) as f64
        || min_x >= cx1 as f64
        || max_y <= (cy0 - 1) as f64
        || min_y >= cy1 as f64
    {
        return;
    }
    let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
    let reach = rad_f + 0.5;
    let (bx0, bx1) = (
        (min_x.floor() as i32).max(cx0),
        (max_x.ceil() as i32).min(cx1 - 1),
    );
    let (by0, by1) = (
        (min_y.floor() as i32).max(cy0),
        (max_y.ceil() as i32).min(cy1 - 1),
    );
    if bx0 > bx1 || by0 > by1 {
        return;
    }
    if dy == 0.0 || dx == 0.0 {
        let (x_lo_f, x_hi_f) = (p[0].min(q[0]), p[0].max(q[0]));
        let (y_lo_f, y_hi_f) = (p[1].min(q[1]), p[1].max(q[1]));
        let mut rx0 = ((x_lo_f - reach).ceil() as i32).max(bx0);
        let mut rx1 = ((x_hi_f + reach).floor() as i32).min(bx1);
        let mut ry0 = ((y_lo_f - reach).ceil() as i32).max(by0);
        let mut ry1 = ((y_hi_f + reach).floor() as i32).min(by1);
        while rx0 <= rx1 && (x_lo_f - rx0 as f64) > reach {
            rx0 += 1;
        }
        while rx1 >= rx0 && (rx1 as f64 - x_hi_f) > reach {
            rx1 -= 1;
        }
        while ry0 <= ry1 && (y_lo_f - ry0 as f64) > reach {
            ry0 += 1;
        }
        while ry1 >= ry0 && (ry1 as f64 - y_hi_f) > reach {
            ry1 -= 1;
        }
        if rx0 <= rx1 && ry0 <= ry1 {
            for py in ry0..=ry1 {
                emit_span(py, rx0, rx1);
            }
        }
        return;
    }
    let len2 = dx * dx + dy * dy;
    let inv_len2 = if len2 > 0.0 { 1.0 / len2 } else { 0.0 };
    let (adx, ady) = (dx.abs(), dy.abs());
    if adx > 1e-3 && ady > 1e-3 && adx < 1e7 && ady < 1e7 {
        let (inv_dx, inv_dy) = (1.0 / dx, 1.0 / dy);
        let slope_x = dx * inv_dy;
        let half_w = reach * len2 / (ady * adx.max(ady));
        let perp_slope = -dy * inv_dx;
        let u1_const = len2 * inv_dx;
        let dx_pos = dx > 0.0;
        let eps = 1e-6 * (1.0 + p[0].abs().max(q[0].abs()).max(reach).max(half_w.min(1e9)));
        let (bx0_f, bx1_f) = (bx0 as f64, bx1 as f64);
        for py in by0..=by1 {
            let fy = py as f64;
            let v = fy - p[1];
            let u0 = v * perp_slope;
            let u1 = u1_const + u0;
            let (seg_lo, seg_hi) = if dx_pos { (u0, u1) } else { (u1, u0) };
            let u_mid = v * slope_x;
            let (m_lo, m_hi) = ((u_mid - half_w).max(seg_lo), (u_mid + half_w).min(seg_hi));
            let (mut u_lo, mut u_hi) = if m_lo <= m_hi + 1e-12 {
                (m_lo, m_hi)
            } else {
                (f64::INFINITY, f64::NEG_INFINITY)
            };
            if v.abs() <= reach {
                let (a, b) = if dx_pos {
                    (-reach, reach.min(u0))
                } else {
                    ((-reach).max(u0), reach)
                };
                if a <= b + 1e-12 {
                    u_lo = u_lo.min(a);
                    u_hi = u_hi.max(b);
                }
            }
            if (fy - (p[1] + dy)).abs() <= reach {
                let (a, b) = if dx_pos {
                    ((dx - reach).max(u1), dx + reach)
                } else {
                    (dx - reach, (dx + reach).min(u1))
                };
                if a <= b + 1e-12 {
                    u_lo = u_lo.min(a);
                    u_hi = u_hi.max(b);
                }
            }
            if u_lo > u_hi + 1e-9 {
                continue;
            }
            let (lo_f, hi_f) = (p[0] + u_lo, p[0] + u_hi);
            if hi_f < bx0_f - eps || lo_f > bx1_f + eps {
                continue;
            }
            let mut sx0 = (lo_f.ceil() as i32).max(bx0);
            let mut sx1 = (hi_f.floor() as i32).min(bx1);
            let need_l = lo_f < bx0_f + eps || {
                let frac = sx0 as f64 - lo_f;
                frac <= eps || frac >= 1.0 - eps
            };
            let need_r = hi_f > bx1_f - eps || {
                let frac = hi_f - sx1 as f64;
                frac <= eps || frac >= 1.0 - eps
            };
            if sx0 > sx1 || need_l || need_r {
                let dy_term = v * dy;
                let in_seg = |px: i32| -> bool {
                    let fx = px as f64;
                    let t = (((fx - p[0]) * dx + dy_term) / len2).clamp(0.0, 1.0);
                    (fx - (p[0] + dx * t)).abs() <= reach && (fy - (p[1] + dy * t)).abs() <= reach
                };
                if sx0 > sx1 {
                    if sx0 > bx0 && sx0 - 1 <= bx1 && in_seg(sx0 - 1) {
                        sx0 -= 1;
                        sx1 = sx0;
                    } else if sx1 + 1 >= bx0 && sx1 < bx1 && in_seg(sx1 + 1) {
                        sx1 += 1;
                        sx0 = sx1;
                    } else {
                        continue;
                    }
                } else {
                    if need_l {
                        while sx0 > bx0 && in_seg(sx0 - 1) {
                            sx0 -= 1;
                        }
                        while sx0 <= sx1 && !in_seg(sx0) {
                            sx0 += 1;
                        }
                    }
                    if need_r {
                        while sx1 < bx1 && in_seg(sx1 + 1) {
                            sx1 += 1;
                        }
                        while sx1 >= sx0 && !in_seg(sx1) {
                            sx1 -= 1;
                        }
                    }
                    if sx0 > sx1 {
                        continue;
                    }
                }
            }
            emit_span(py, sx0, sx1);
        }
        return;
    }
    for py in by0..=by1 {
        let fy = py as f64;
        let (row_x0, row_x1) = if ady > 1e-9 && adx < 1e12 {
            let (ta, tb) = ((fy - reach - p[1]) / dy, (fy + reach - p[1]) / dy);
            let (t_min_raw, t_max_raw) = (ta.min(tb), ta.max(tb));
            if t_max_raw < -1e-6 || t_min_raw > 1.0 + 1e-6 {
                continue;
            }
            let cx_a = p[0] + dx * t_min_raw.clamp(0.0, 1.0);
            let cx_b = p[0] + dx * t_max_raw.clamp(0.0, 1.0);
            let rx0 = ((cx_a.min(cx_b) - reach - 1.0).floor() as i32).max(bx0);
            let rx1 = ((cx_a.max(cx_b) + reach + 1.0).ceil() as i32).min(bx1);
            if rx0 > rx1 {
                continue;
            }
            (rx0, rx1)
        } else {
            (bx0, bx1)
        };
        let dy_term = (fy - p[1]) * dy;
        let mut run_start: Option<i32> = None;
        for px in row_x0..=row_x1 {
            let fx = px as f64;
            let t = (((fx - p[0]) * dx + dy_term) * inv_len2).clamp(0.0, 1.0);
            if (fx - (p[0] + dx * t)).abs() <= reach && (fy - (p[1] + dy * t)).abs() <= reach {
                if run_start.is_none() {
                    run_start = Some(px);
                }
            } else if let Some(s) = run_start.take() {
                emit_span(py, s, px - 1);
            }
        }
        if let Some(s) = run_start {
            emit_span(py, s, row_x1);
        }
    }
}

/// Exact single-pass scanline segment rasterizer using closed-form per-row span
/// bounds (with O(1) boundary verification for IEEE-754 ULP exactness), hoisting
/// clip bounds and buffer metadata across polyline segments.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stamp_seg_prepared(
    buf: &[Cell<u8>],
    cm: Option<&[u8]>,
    w: i32,
    h: i32,
    stride: usize,
    full_buf: bool,
    cx0: i32,
    cy0: i32,
    cx1: i32,
    cy1: i32,
    p: [f64; 2],
    q: [f64; 2],
    rad: i32,
    style: BlendStyleRef<'_>,
) {
    if cm.is_none()
        && full_buf
        && ((buf.as_ptr() as usize) & 3) == 0
        && let BlendStyleRef::Opaque(rgba) = style
    {
        let painter = OpaqueSpanPainter::new(rgba);
        let (mut dy0, mut dy1) = (h, 0);
        stamp_seg_painter(
            buf.as_ptr() as *mut u8,
            stride,
            cx0,
            cy0,
            cx1,
            cy1,
            p,
            q,
            rad,
            &painter,
            &mut dy0,
            &mut dy1,
        );
    } else {
        stamp_seg_spans(cx0, cy0, cx1, cy1, p, q, rad, |py, sx0, sx1| {
            write_span_fast(buf, cm, w, h, stride, full_buf, py, sx0, sx1, style);
        });
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn stroke_subs_ref(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    m: [f64; 6],
    subs: &[SubPath],
    rad: i32,
    style: BlendStyleRef<'_>,
) -> bool {
    if style.is_transparent() {
        return false;
    }
    let stride = (w as usize).saturating_mul(4);
    let full_buf = stride > 0 && store.len() >= (h as usize).saturating_mul(stride);
    let cm = clip.mask_slice();
    if cm.is_none()
        && full_buf
        && ((store.as_ptr() as usize) & 3) == 0
        && let BlendStyleRef::Opaque(rgba) = style
    {
        let painter = OpaqueSpanPainter::new(rgba);
        return stroke_subs_painter(
            store.as_ptr() as *mut u8,
            stride,
            clip,
            w,
            h,
            m,
            subs,
            rad,
            &painter,
        )
        .is_some();
    }
    let Some((cx0, cy0, cx1, cy1)) = clip.rect_bounds(w, h) else {
        return false;
    };
    let rad = rad.clamp(1, w.max(h).max(1));
    let axis_aligned = m[1] == 0.0 && m[2] == 0.0;
    let mut touched = false;
    let xform = |pt: [f64; 2]| {
        if axis_aligned {
            [m[0] * pt[0] + m[4], m[3] * pt[1] + m[5]]
        } else {
            tp_pt(m, pt[0], pt[1])
        }
    };
    for s in subs {
        if s.pts.len() < 2 {
            continue;
        }
        touched = true;
        let mut p = xform(s.pts[0]);
        let p0 = p;
        for &pt in &s.pts[1..] {
            let q = xform(pt);
            stamp_seg_spans(cx0, cy0, cx1, cy1, p, q, rad, |py, sx0, sx1| {
                write_span_fast(store, cm, w, h, stride, full_buf, py, sx0, sx1, style);
            });
            p = q;
        }
        if s.closed {
            stamp_seg_spans(cx0, cy0, cx1, cy1, p, p0, rad, |py, sx0, sx1| {
                write_span_fast(store, cm, w, h, stride, full_buf, py, sx0, sx1, style);
            });
        }
    }
    touched
}

const SAVE_PROP_BYTES: [&[u8]; 9] = [
    b"fillStyle",
    b"strokeStyle",
    b"globalAlpha",
    b"globalCompositeOperation",
    b"lineWidth",
    b"textAlign",
    b"textBaseline",
    b"lineCap",
    b"lineJoin",
];

/// Zero-`CallbackScope` pure-Rust `save()` fast path when `fillStyle`/`strokeStyle`
/// are plain strings (not CanvasGradient/CanvasPattern) and no slow `STATE_ATTRS`
/// (`attr_ver == 0`) have been mutated.
#[inline]
pub(crate) fn try_fast_save_native(c2d_id: u64) -> bool {
    with_c2d_native_mut(c2d_id, |ns| {
        if ns.fill_is_obj || ns.stroke_is_obj || ns.attr_ver != 0 {
            return false;
        }
        ns.mat_stack.push(ns.mat);
        ns.clip_stack.push(ns.clip.clone());
        ns.attr_ver_stack.push(0);
        ns.has_line_dash_stack.push(ns.has_line_dash);
        ns.font_stack.push(ns.font.clone());
        ns.cold_attrs_stack.push(ns.cold_attrs.clone());
        let depth = ns.mat_stack.len();
        push_native_style_snap(ns, depth);
        true
    })
    .unwrap_or(false)
}

/// Zero-`CallbackScope` pure-Rust `restore()` fast path when the saved state has
/// no object paint styles and no legacy V8 `STATE_ATTRS` changes (`attr_ver == saved_ver == 0`).
/// Returns `Some((fill_changed, stroke_changed))` if handled natively (including empty stack),
/// or `None` when the full V8 path (`c2d_restore_impl`) is required.
#[inline]
pub(crate) fn try_fast_restore_native(c2d_id: u64) -> Option<(bool, bool)> {
    with_c2d_native_mut(c2d_id, |ns| {
        let expected_depth = ns.mat_stack.len();
        if expected_depth == 0 {
            return Some((false, false));
        }
        let saved_ver = *ns.attr_ver_stack.last()?;
        if saved_ver != 0 || saved_ver != ns.attr_ver {
            return None;
        }
        let ss = ns
            .style_stack
            .last()
            .filter(|e| e.depth == expected_depth)?;
        if ss.fill_is_obj || ss.stroke_is_obj {
            return None;
        }
        if let Some(saved_m) = ns.mat_stack.pop() {
            ns.mat = saved_m;
        }
        if let Some(saved_clip) = ns.clip_stack.pop() {
            ns.clip = saved_clip;
        }
        if let Some(saved_dash) = ns.has_line_dash_stack.pop() {
            ns.has_line_dash = saved_dash;
        }
        let _ = ns.attr_ver_stack.pop();
        if let Some(saved_font) = ns.font_stack.pop() {
            ns.font = saved_font;
        }
        if let Some(saved_cold) = ns.cold_attrs_stack.pop() {
            ns.cold_attrs = saved_cold;
        }
        let (_, _, fill_ch, stroke_ch) =
            pop_restore_native_style_snap(ns, expected_depth).unwrap_or((false, false, true, true));
        Some((fill_ch, stroke_ch))
    })
    .flatten()
}

#[inline]
fn c2d_stack_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    if this.internal_field_count() == C2D_PACKED_FIELD_COUNT
        && let Some(raw) = this.get_internal_field(scope, 5)
        && let Ok(val) = Local::<v8::Value>::try_from(raw)
        && let Ok(arr) = Local::<v8::Array>::try_from(val)
    {
        return Some(arr);
    }
    get_istr(scope, st, b"stack").and_then(as_arr)
}

pub(crate) fn c2d_save_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    c2d_id: u64,
) {
    let Some(stack) = c2d_stack_arr(scope, this, st) else {
        return;
    };
    let native_info = with_c2d_native_mut(c2d_id, |ns| {
        ns.mat_stack.push(ns.mat);
        ns.clip_stack.push(ns.clip.clone());
        ns.attr_ver_stack.push(ns.attr_ver);
        ns.has_line_dash_stack.push(ns.has_line_dash);
        ns.font_stack.push(ns.font.clone());
        ns.cold_attrs_stack.push(ns.cold_attrs.clone());
        let depth = ns.mat_stack.len();
        push_native_style_snap(ns, depth);
        (
            depth,
            ns.attr_ver,
            ns.cached_attr_snap_ver,
            ns.fill_is_obj,
            ns.stroke_is_obj,
        )
    });
    if let Some((depth, attr_ver, cached_ver, fill_is_obj, stroke_is_obj)) = native_info {
        let base = ((depth - 1) * 4) as u32;
        if fill_is_obj && let Some(v) = get_istr(scope, this, b"fillStyle") {
            stack.set_index(scope, base, v);
        }
        if stroke_is_obj && let Some(v) = get_istr(scope, this, b"strokeStyle") {
            stack.set_index(scope, base + 1, v);
        }
        if attr_ver != 0 {
            let attr_v: Local<v8::Value> = if attr_ver == cached_ver
                && let Some(cached) = get_istr(scope, st, b"attrSnap")
            {
                cached
            } else if let Some(attr_st) = {
                let holder = super::canvas_api::c2d_slot_holder(scope, this);
                priv_get_obj(scope, holder, PRIV_C2D_ATTR)
            } {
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
                let av: Local<v8::Value> = attr_arr.into();
                set_istr(scope, st, b"attrSnap", av);
                let _ = with_c2d_native_mut(c2d_id, |ns| ns.cached_attr_snap_ver = attr_ver);
                av
            } else {
                let null_v: Local<v8::Value> = v8::null(scope).into();
                set_istr(scope, st, b"attrSnap", null_v);
                let _ = with_c2d_native_mut(c2d_id, |ns| ns.cached_attr_snap_ver = attr_ver);
                null_v
            };
            stack.set_index(scope, base + 3, attr_v);
        }
        return;
    }
    let snap = v8::Array::new(scope, 11);
    for (i, prop) in SAVE_PROP_BYTES.iter().enumerate() {
        if let Some(v) = get_istr(scope, this, prop) {
            snap.set_index(scope, i as u32, v);
        }
    }
    let fs = priv_get(scope, this, PRIV_C2D_FONT).unwrap_or_else(|| v8::null(scope).into());
    snap.set_index(scope, 9, fs);
    let attr_v: Local<v8::Value> = if let Some(attr_st) = {
        let holder = super::canvas_api::c2d_slot_holder(scope, this);
        priv_get_obj(scope, holder, PRIV_C2D_ATTR)
    } {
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
        attr_arr.into()
    } else {
        v8::null(scope).into()
    };
    snap.set_index(scope, 10, attr_v);
    let l = stack.length();
    stack.set_index(scope, l, snap.into());
}

pub(crate) fn c2d_restore_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    c2d_id: u64,
) {
    let native_pop = with_c2d_native_mut(c2d_id, |ns| {
        let expected_depth = ns.mat_stack.len();
        if expected_depth == 0 {
            return None;
        }
        if let Some(saved_m) = ns.mat_stack.pop() {
            ns.mat = saved_m;
        }
        if let Some(saved_clip) = ns.clip_stack.pop() {
            ns.clip = saved_clip;
        }
        if let Some(saved_dash) = ns.has_line_dash_stack.pop() {
            ns.has_line_dash = saved_dash;
        }
        if let Some(saved_font) = ns.font_stack.pop() {
            ns.font = saved_font;
        }
        if let Some(saved_cold) = ns.cold_attrs_stack.pop() {
            ns.cold_attrs = saved_cold;
        }
        let saved_ver = ns.attr_ver_stack.pop();
        let attrs_ok = saved_ver.is_some_and(|v| v == ns.attr_ver);
        let saved_ver_nz = saved_ver.is_some_and(|v| v != 0);
        let (fo, so, fc, sc) =
            pop_restore_native_style_snap(ns, expected_depth).unwrap_or((false, false, true, true));
        Some((ns.mat_stack.len(), attrs_ok, saved_ver_nz, fo, so, fc, sc))
    });
    if let Some(pop_opt) = native_pop {
        let Some((
            new_depth,
            attrs_unchanged,
            saved_ver_nz,
            fill_was_obj,
            stroke_was_obj,
            fill_ch,
            stroke_ch,
        )) = pop_opt
        else {
            return;
        };
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        if this.internal_field_count() == C2D_PACKED_FIELD_COUNT {
            if fill_ch || fill_was_obj {
                this.set_internal_field(3, undef.into());
            }
            if stroke_ch || stroke_was_obj {
                this.set_internal_field(4, undef.into());
            }
        }
        let Some(stack) = c2d_stack_arr(scope, this, st) else {
            return;
        };
        let base = (new_depth * 4) as u32;
        if fill_was_obj {
            if let Some(v) = stack.get_index(scope, base)
                && !v.is_undefined()
                && !get_istr(scope, this, b"fillStyle").is_some_and(|cur| cur.strict_equals(v))
            {
                set_istr(scope, this, b"fillStyle", v);
            }
            stack.set_index(scope, base, undef);
        }
        if stroke_was_obj {
            if let Some(v) = stack.get_index(scope, base + 1)
                && !v.is_undefined()
                && !get_istr(scope, this, b"strokeStyle").is_some_and(|cur| cur.strict_equals(v))
            {
                set_istr(scope, this, b"strokeStyle", v);
            }
            stack.set_index(scope, base + 1, undef);
        }
        if !attrs_unchanged {
            if saved_ver_nz {
                if let Some(saved_attrs) = stack.get_index(scope, base + 3) {
                    restore_attr_snap(scope, this, st, c2d_id, saved_attrs);
                }
                stack.set_index(scope, base + 3, undef);
            } else {
                restore_attr_snap(scope, this, st, c2d_id, undef);
            }
        } else if saved_ver_nz {
            stack.set_index(scope, base + 3, undef);
        }
        return;
    }
    let Some(stack) = c2d_stack_arr(scope, this, st) else {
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
    for (i, prop) in SAVE_PROP_BYTES.iter().enumerate() {
        if let Some(v) = snap.get_index(scope, i as u32)
            && !v.is_undefined()
            && !get_istr(scope, this, prop).is_some_and(|cur| cur.strict_equals(v))
        {
            set_istr(scope, this, prop, v);
        }
    }
    if let Some(fs) = snap.get_index(scope, 9) {
        let cur_fs = priv_get(scope, this, PRIV_C2D_FONT);
        let unchanged = if fs.is_null_or_undefined() {
            cur_fs.is_none_or(|c| c.is_null_or_undefined())
        } else {
            cur_fs.is_some_and(|c| c.strict_equals(fs))
        };
        if !unchanged {
            let undef = v8::undefined(scope);
            priv_set(
                scope,
                this,
                PRIV_C2D_FONT,
                if fs.is_null_or_undefined() {
                    undef.into()
                } else {
                    fs
                },
            );
            c2d_invalidate_font(scope, this);
        }
    }
    if let Some(saved_attrs) = snap.get_index(scope, 10) {
        restore_attr_snap(scope, this, st, c2d_id, saved_attrs);
    }
}

fn restore_attr_snap(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    c2d_id: u64,
    saved_attrs: Local<'_, v8::Value>,
) {
    if saved_attrs.is_null_or_undefined() {
        let holder = super::canvas_api::c2d_slot_holder(scope, this);
        if let Some(cur_st) = priv_get_obj(scope, holder, PRIV_C2D_ATTR) {
            super::canvas_api::fill_state_defaults(scope, cur_st);
        }
        let _ = with_c2d_native_mut(c2d_id, |ns| {
            ns.attr_ver = ns.attr_ver.wrapping_add(1);
            ns.cached_attr_snap_ver = u64::MAX;
        });
    } else if let Ok(attr_arr) = Local::<v8::Array>::try_from(saved_attrs) {
        let holder = super::canvas_api::c2d_slot_holder(scope, this);
        let target_st = match priv_get_obj(scope, holder, PRIV_C2D_ATTR) {
            Some(o) => o,
            None => {
                let o = v8::Object::new(scope);
                priv_set(scope, holder, PRIV_C2D_ATTR, o.into());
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
