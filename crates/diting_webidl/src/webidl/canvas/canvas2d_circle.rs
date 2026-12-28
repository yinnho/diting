//! Fast analytic full-circle path capture and exact span-based fill/stroke
//! rasterization for `CanvasRenderingContext2D`.
//!
//! Eliminates 64-vertex tessellation (`UNIT_CIRCLE_64`), scanline edge sorting,
//! and 64-pass `stamp_seg` loops on `beginPath(); arc(x, y, r, 0, 2π);
//! closePath(); fill(); stroke();` workloads (e.g. Chart.js scatter plots).

use std::cell::Cell;

use super::canvas2d_clip::{
    C2dClip, clear_polys_clipped, clear_rect_device_clipped, fill_polys_clipped,
    fill_rect_device_clipped, fill_subs_clipped_ref,
};
use super::canvas2d_gpu::materialize_deferred_p2d_native;
use super::canvas2d_raster::{
    BlendStyle, BlendStyleRef, NativeC2dState, SubPath, js_round, resolve_cached_blend, tp_pt,
    with_c2d_native_mut,
};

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

/// Exact horizontal-span rasterization of a filled circle under an axis-aligned
/// uniform-scale transform and `C2dClip::None` or `C2dClip::Rect`.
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
    if style.is_transparent() || matches!(clip, C2dClip::Mask(_)) {
        return false;
    }
    let Some((bx0, by0, bx1, by1)) = clip.rect_bounds(w, h) else {
        return false;
    };
    let tcx = m[0] * fc.cx + m[4];
    let tcy = m[3] * fc.cy + m[5];
    let tr = fc.r * m[0].abs();
    if !tcx.is_finite() || !tcy.is_finite() || !tr.is_finite() || tr <= 0.0 {
        return false;
    }
    let bx0_f = bx0 as f64;
    let bx1_f = bx1 as f64;
    let by0_f = by0 as f64;
    let by1_f = by1 as f64;
    if tcx + tr < bx0_f || tcx - tr > bx1_f || tcy + tr < by0_f || tcy - tr > by1_f {
        return false;
    }
    let py0 = (tcy - tr - 0.5).ceil().clamp(by0_f, by1_f) as i32;
    let py1 = (tcy + tr - 0.5).floor().clamp(by0_f - 1.0, by1_f - 1.0) as i32;
    if py0 > py1 {
        return false;
    }
    let stride = (w as usize).saturating_mul(4);
    let full_buf = stride > 0 && store.len() >= (h as usize).saturating_mul(stride);
    let r2 = tr * tr;
    let tcx_m = tcx - 0.5;
    let mut dy = (py0 as f64 + 0.5) - tcy;
    let mut touched = false;
    if full_buf
        && let BlendStyleRef::Opaque(rgba) = style
        && (store.as_ptr() as usize) & 3 == 0
    {
        let px32 = u32::from_ne_bytes(rgba);
        let mut row = (py0 as usize) * stride;
        for _ in py0..=py1 {
            let rem = r2 - dy * dy;
            dy += 1.0;
            if rem > 0.0 {
                let dx = rem.sqrt();
                let px0 = (tcx_m - dx).ceil().clamp(bx0_f, bx1_f) as i32;
                let px1 = (tcx_m + dx).ceil().clamp(bx0_f, bx1_f) as i32;
                if px0 < px1 {
                    let s = row + (px0 as usize) * 4;
                    let n = (px1 - px0) as usize;
                    // SAFETY: `store` is 4-byte aligned, `stride` is a multiple of 4,
                    // `full_buf` guarantees `s + n * 4 <= store.len()`, and `Cell<u32>`
                    // writes preserve single-threaded V8 isolate aliasing rules.
                    let cells32 = unsafe {
                        std::slice::from_raw_parts(store.as_ptr().add(s).cast::<Cell<u32>>(), n)
                    };
                    for c in cells32 {
                        c.set(px32);
                    }
                    touched = true;
                }
            }
            row += stride;
        }
        return touched;
    }
    for py in py0..=py1 {
        let rem = r2 - dy * dy;
        dy += 1.0;
        if rem <= 0.0 {
            continue;
        }
        let dx = rem.sqrt();
        let px0 = (tcx_m - dx).ceil().clamp(bx0_f, bx1_f) as i32;
        let px1 = (tcx_m + dx).ceil().clamp(bx0_f, bx1_f) as i32;
        if px0 < px1 {
            if full_buf {
                let row = (py as usize) * stride;
                style.fill_slice_unchecked(
                    &store[row + (px0 as usize) * 4..row + (px1 as usize) * 4],
                );
                touched = true;
            } else if style.fill_span_unclipped(store, w, h, py, px0, px1) {
                touched = true;
            }
        }
    }
    touched
}

/// Exact horizontal-span rasterization of a stroked circular ring
/// (`r_inner <= dist <= r_outer`) under an axis-aligned uniform-scale transform
/// and `C2dClip::None` or `C2dClip::Rect`, visiting every pixel at most once.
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
    if style.is_transparent() || matches!(clip, C2dClip::Mask(_)) {
        return false;
    }
    let Some((bx0, by0, bx1, by1)) = clip.rect_bounds(w, h) else {
        return false;
    };
    let tcx = m[0] * fc.cx + m[4];
    let tcy = m[3] * fc.cy + m[5];
    let tr = fc.r * m[0].abs();
    let hw = lw.max(1.0) * 0.5;
    let r_outer = tr + hw;
    if !tcx.is_finite() || !tcy.is_finite() || !r_outer.is_finite() || r_outer <= 0.0 {
        return false;
    }
    let bx0_f = bx0 as f64;
    let bx1_f = bx1 as f64;
    let by0_f = by0 as f64;
    let by1_f = by1 as f64;
    if tcx + r_outer < bx0_f
        || tcx - r_outer > bx1_f
        || tcy + r_outer < by0_f
        || tcy - r_outer > by1_f
    {
        return false;
    }
    let py0 = (tcy - r_outer - 0.5).ceil().clamp(by0_f, by1_f) as i32;
    let py1 = (tcy + r_outer - 0.5)
        .floor()
        .clamp(by0_f - 1.0, by1_f - 1.0) as i32;
    if py0 > py1 {
        return false;
    }
    let r_inner = (tr - hw).max(0.0);
    let r_outer2 = r_outer * r_outer;
    let r_inner2 = r_inner * r_inner;
    let stride = (w as usize).saturating_mul(4);
    let full_buf = stride > 0 && store.len() >= (h as usize).saturating_mul(stride);
    let mut touched = false;

    let mut blit = |py: i32, px0: i32, px1: i32| {
        if px0 < px1 {
            if full_buf {
                let row = (py as usize) * stride;
                style.fill_slice_unchecked(
                    &store[row + (px0 as usize) * 4..row + (px1 as usize) * 4],
                );
                touched = true;
            } else if style.fill_span_unclipped(store, w, h, py, px0, px1) {
                touched = true;
            }
        }
    };

    for py in py0..=py1 {
        let dy = (py as f64 + 0.5) - tcy;
        let dy2 = dy * dy;
        let rem_out = r_outer2 - dy2;
        if rem_out <= 0.0 {
            continue;
        }
        let dx_out = rem_out.sqrt();
        let px_lo = (tcx - dx_out - 0.5).ceil().clamp(bx0_f, bx1_f) as i32;
        let px_ro = (tcx + dx_out - 0.5).ceil().clamp(bx0_f, bx1_f) as i32;
        if px_lo >= px_ro {
            continue;
        }
        let rem_in = r_inner2 - dy2;
        if rem_in <= 0.0 {
            blit(py, px_lo, px_ro);
        } else {
            let dx_in = rem_in.sqrt();
            let px_li = (tcx - dx_in - 0.5).ceil().clamp(bx0_f, bx1_f) as i32;
            let px_ri = (tcx + dx_in - 0.5).ceil().clamp(bx0_f, bx1_f) as i32;
            if px_li >= px_ri {
                blit(py, px_lo, px_ro);
            } else {
                blit(py, px_lo, px_li);
                blit(py, px_ri, px_ro);
            }
        }
    }
    touched
}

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
        style.fill_slice_unchecked(
            &buf[row + (sx0 as usize) * 4..row + ((sx1_incl + 1) as usize) * 4],
        );
    } else {
        style.fill_span_unclipped(buf, w, h, py, sx0, sx1_incl + 1);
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
    if !p[0].is_finite() || !p[1].is_finite() || !q[0].is_finite() || !q[1].is_finite() {
        return;
    }
    let rad_f = rad as f64;
    let min_x = p[0].min(q[0]) - rad_f;
    let max_x = p[0].max(q[0]) + rad_f;
    let min_y = p[1].min(q[1]) - rad_f;
    let max_y = p[1].max(q[1]) + rad_f;
    if max_x <= (cx0 - 1) as f64
        || min_x >= cx1 as f64
        || max_y <= (cy0 - 1) as f64
        || min_y >= cy1 as f64
    {
        return;
    }
    let dx = q[0] - p[0];
    let dy = q[1] - p[1];
    let reach = rad_f + 0.5;
    let bx0 = (min_x.floor() as i32).max(cx0);
    let bx1 = (max_x.ceil() as i32).min(cx1 - 1);
    let by0 = (min_y.floor() as i32).max(cy0);
    let by1 = (max_y.ceil() as i32).min(cy1 - 1);
    if bx0 > bx1 || by0 > by1 {
        return;
    }
    if dy == 0.0 || dx == 0.0 {
        let x_lo_f = p[0].min(q[0]);
        let x_hi_f = p[0].max(q[0]);
        let y_lo_f = p[1].min(q[1]);
        let y_hi_f = p[1].max(q[1]);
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
        if rx0 > rx1 || ry0 > ry1 {
            return;
        }
        for py in ry0..=ry1 {
            write_span_fast(buf, cm, w, h, stride, full_buf, py, rx0, rx1, style);
        }
        return;
    }

    let len2 = dx * dx + dy * dy;
    let inv_len2 = if len2 > 0.0 { 1.0 / len2 } else { 0.0 };
    let adx = dx.abs();
    let ady = dy.abs();

    // Closed-form exact horizontal span per row (zero divisions & zero inner
    // pixel-test loop for all normal non-degenerate diagonal segments).
    if adx > 1e-3 && ady > 1e-3 && adx < 1e7 && ady < 1e7 {
        let inv_dx = 1.0 / dx;
        let inv_dy = 1.0 / dy;
        let slope_x = dx * inv_dy;
        let half_w = reach * len2 / (ady * adx.max(ady));
        let perp_slope = -dy * inv_dx;
        let u1_const = len2 * inv_dx;
        let dx_pos = dx > 0.0;
        let eps = 1e-6 * (1.0 + p[0].abs().max(q[0].abs()).max(reach).max(half_w.min(1e9)));
        let bx0_f = bx0 as f64;
        let bx1_f = bx1 as f64;

        let opaque_u32 = if cm.is_none() && full_buf && (buf.as_ptr() as usize) & 3 == 0 {
            if let BlendStyleRef::Opaque(rgba) = style {
                Some(u32::from_ne_bytes(rgba))
            } else {
                None
            }
        } else {
            None
        };

        for py in by0..=by1 {
            let fy = py as f64;
            let v = fy - p[1];
            let u0 = v * perp_slope;
            let u1 = u1_const + u0;
            let (seg_lo, seg_hi) = if dx_pos { (u0, u1) } else { (u1, u0) };
            let u_mid = v * slope_x;
            let m_lo = (u_mid - half_w).max(seg_lo);
            let m_hi = (u_mid + half_w).min(seg_hi);

            let mut u_lo = f64::INFINITY;
            let mut u_hi = f64::NEG_INFINITY;
            if m_lo <= m_hi + 1e-12 {
                u_lo = m_lo;
                u_hi = m_hi;
            }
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
            let lo_f = p[0] + u_lo;
            let hi_f = p[0] + u_hi;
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
                    let cx = p[0] + dx * t;
                    let cy = p[1] + dy * t;
                    (fx - cx).abs() <= reach && (fy - cy).abs() <= reach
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
            if let Some(px32) = opaque_u32 {
                let s = (py as usize) * stride + (sx0 as usize) * 4;
                let n = (sx1 - sx0 + 1) as usize;
                // SAFETY: `buf` is 4-byte aligned, `stride` is a multiple of 4,
                // `full_buf` guarantees `s + n * 4 <= buf.len()`.
                let cells32 = unsafe {
                    std::slice::from_raw_parts(buf.as_ptr().add(s).cast::<Cell<u32>>(), n)
                };
                for c in cells32 {
                    c.set(px32);
                }
            } else {
                write_span_fast(buf, cm, w, h, stride, full_buf, py, sx0, sx1, style);
            }
        }
        return;
    }

    // Fallback for extreme / near-axis-aligned degenerate segments.
    for py in by0..=by1 {
        let fy = py as f64;
        let (row_x0, row_x1) = if ady > 1e-9 && adx < 1e12 {
            let ta = (fy - reach - p[1]) / dy;
            let tb = (fy + reach - p[1]) / dy;
            let t_min_raw = ta.min(tb);
            let t_max_raw = ta.max(tb);
            if t_max_raw < -1e-6 || t_min_raw > 1.0 + 1e-6 {
                continue;
            }
            let t_lo = t_min_raw.clamp(0.0, 1.0);
            let t_hi = t_max_raw.clamp(0.0, 1.0);
            let cx_a = p[0] + dx * t_lo;
            let cx_b = p[0] + dx * t_hi;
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
        if let Some(mask) = cm {
            for px in row_x0..=row_x1 {
                let fx = px as f64;
                let t = (((fx - p[0]) * dx + dy_term) * inv_len2).clamp(0.0, 1.0);
                let cx = p[0] + dx * t;
                let cy = p[1] + dy * t;
                if (fx - cx).abs() <= reach && (fy - cy).abs() <= reach {
                    style.set_pixel_mask(buf, mask, w, h, px, py);
                }
            }
        } else {
            let mut run_start: Option<i32> = None;
            for px in row_x0..=row_x1 {
                let fx = px as f64;
                let t = (((fx - p[0]) * dx + dy_term) * inv_len2).clamp(0.0, 1.0);
                let cx = p[0] + dx * t;
                let cy = p[1] + dy * t;
                if (fx - cx).abs() <= reach && (fy - cy).abs() <= reach {
                    if run_start.is_none() {
                        run_start = Some(px);
                    }
                } else if let Some(s) = run_start.take() {
                    write_span_fast(buf, None, w, h, stride, full_buf, py, s, px - 1, style);
                }
            }
            if let Some(s) = run_start {
                write_span_fast(buf, None, w, h, stride, full_buf, py, s, row_x1, style);
            }
        }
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
    let Some((cx0, cy0, cx1, cy1)) = clip.rect_bounds(w, h) else {
        return false;
    };
    let rad = rad.clamp(1, w.max(h).max(1));
    let stride = (w as usize).saturating_mul(4);
    let full_buf = stride > 0 && store.len() >= (h as usize).saturating_mul(stride);
    let cm = clip.mask_slice();
    let axis_aligned = m[1] == 0.0 && m[2] == 0.0;
    let mut touched = false;
    for s in subs {
        if s.pts.len() < 2 {
            continue;
        }
        touched = true;
        if axis_aligned {
            let (sx, sy, tx, ty) = (m[0], m[3], m[4], m[5]);
            let mut prev = [sx * s.pts[0][0] + tx, sy * s.pts[0][1] + ty];
            let first = prev;
            for p in &s.pts[1..] {
                let cur = [sx * p[0] + tx, sy * p[1] + ty];
                stamp_seg_prepared(
                    store, cm, w, h, stride, full_buf, cx0, cy0, cx1, cy1, prev, cur, rad, style,
                );
                prev = cur;
            }
            if s.closed {
                stamp_seg_prepared(
                    store, cm, w, h, stride, full_buf, cx0, cy0, cx1, cy1, prev, first, rad, style,
                );
            }
        } else {
            let mut prev = tp_pt(m, s.pts[0][0], s.pts[0][1]);
            let first = prev;
            for p in &s.pts[1..] {
                let cur = tp_pt(m, p[0], p[1]);
                stamp_seg_prepared(
                    store, cm, w, h, stride, full_buf, cx0, cy0, cx1, cy1, prev, cur, rad, style,
                );
                prev = cur;
            }
            if s.closed {
                stamp_seg_prepared(
                    store, cm, w, h, stride, full_buf, cx0, cy0, cx1, cy1, prev, first, rad, style,
                );
            }
        }
    }
    touched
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
    if ns.p2d_deferred {
        materialize_deferred_p2d_native(ns);
    }
    let use_fast = ns.fast_circle.is_some()
        && is_uniform_axis_aligned(m)
        && !matches!(ns.clip, C2dClip::Mask(_));
    if !use_fast && ns.fast_circle.is_some() {
        ns.materialize_fast_circle();
    }
    let style = resolve_cached_blend(&mut ns.cached_fill_lut, rgba, ga);
    if style.is_transparent() {
        return false;
    }
    if use_fast && let Some(fc) = ns.fast_circle {
        fill_fast_circle(store, &ns.clip, w, h, fc, m, style)
    } else {
        fill_subs_clipped_ref(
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
        )
    }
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
    let style = resolve_cached_blend(&mut ns.cached_stroke_lut, rgba, ga);
    if style.is_transparent() {
        return false;
    }
    if use_fast && let Some(fc) = ns.fast_circle {
        stroke_fast_circle(store, &ns.clip, w, h, fc, m, lw, style)
    } else {
        let rad = (js_round(lw.max(1.0) / 2.0) as i32).max(1);
        stroke_subs_ref(store, &ns.clip, w, h, m, &ns.path.subs, rad, style)
    }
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

/// Zero-`CallbackScope` fast path for 0-arg `ctx.fill()`.
#[inline]
pub(super) fn try_fast_fill_native(c2d_id: u64) -> bool {
    with_c2d_native_mut(c2d_id, |ns| {
        if ns.clip.is_empty() || ns.global_alpha <= 0.0 {
            return true;
        }
        if let Some(rgba) = ns.fill_rgba
            && rgba[3] == 0
        {
            return true;
        }
        if ns.gpu_active || ns.p2d_deferred || !ns.global_composite_default {
            return false;
        }
        let Some(rgba) = ns.fill_rgba else {
            return false;
        };
        if ns.backing_store.is_none() {
            return false;
        }
        let use_fast = ns.fast_circle.is_some()
            && is_uniform_axis_aligned(ns.mat)
            && !matches!(ns.clip, C2dClip::Mask(_));
        if !use_fast && ns.fast_circle.is_some() {
            ns.materialize_fast_circle();
        }
        let ga = ns.global_alpha;
        let touched = {
            let Some(store) = ns.backing_store.as_deref() else {
                return false;
            };
            let style = resolve_cached_blend(&mut ns.cached_fill_lut, rgba, ga);
            if style.is_transparent() {
                false
            } else if use_fast && let Some(fc) = ns.fast_circle {
                fill_fast_circle(store, &ns.clip, ns.w, ns.h, fc, ns.mat, style)
            } else {
                fill_subs_clipped_ref(
                    store,
                    &ns.clip,
                    ns.w,
                    ns.h,
                    &ns.path.subs,
                    ns.mat,
                    false,
                    rgba,
                    ga,
                    style,
                )
            }
        };
        if touched {
            ns.bump_dirty();
        }
        true
    })
    .unwrap_or(false)
}

/// Zero-`CallbackScope` fast path for 0-arg `ctx.stroke()`.
#[inline]
pub(super) fn try_fast_stroke_native(c2d_id: u64) -> bool {
    with_c2d_native_mut(c2d_id, |ns| {
        if ns.clip.is_empty() || ns.global_alpha <= 0.0 {
            return true;
        }
        if let Some(rgba) = ns.stroke_rgba
            && rgba[3] == 0
        {
            return true;
        }
        if ns.gpu_active || ns.p2d_deferred || !ns.global_composite_default {
            return false;
        }
        let Some(rgba) = ns.stroke_rgba else {
            return false;
        };
        if ns.backing_store.is_none() {
            return false;
        }
        let use_fast = ns.fast_circle.is_some()
            && !ns.has_line_dash
            && is_uniform_axis_aligned(ns.mat)
            && !matches!(ns.clip, C2dClip::Mask(_));
        if !use_fast && ns.fast_circle.is_some() {
            ns.materialize_fast_circle();
        }
        let ga = ns.global_alpha;
        let lw = ns.line_width;
        let touched = {
            let Some(store) = ns.backing_store.as_deref() else {
                return false;
            };
            let style = resolve_cached_blend(&mut ns.cached_stroke_lut, rgba, ga);
            if style.is_transparent() {
                false
            } else if use_fast && let Some(fc) = ns.fast_circle {
                stroke_fast_circle(store, &ns.clip, ns.w, ns.h, fc, ns.mat, lw, style)
            } else {
                let rad = (js_round(lw.max(1.0) / 2.0) as i32).max(1);
                stroke_subs_ref(
                    store,
                    &ns.clip,
                    ns.w,
                    ns.h,
                    ns.mat,
                    &ns.path.subs,
                    rad,
                    style,
                )
            }
        };
        if touched {
            ns.bump_dirty();
        }
        true
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webidl::canvas::canvas2d_clip::fill_subs_clipped;
    use crate::webidl::canvas::path2d::{C2dPathCmd, NativePath2D};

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
        });
    }
}
