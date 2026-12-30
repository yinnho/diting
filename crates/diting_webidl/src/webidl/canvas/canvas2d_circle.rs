//! Fast analytic full-circle path capture and exact span-based fill/stroke
//! rasterization for `CanvasRenderingContext2D`.
//!
//! Eliminates 64-vertex tessellation (`UNIT_CIRCLE_64`), scanline edge sorting,
//! and 64-pass `stamp_seg` loops on `beginPath(); arc(x, y, r, 0, 2π);
//! closePath(); fill(); stroke();` workloads (e.g. Chart.js scatter plots).

#[path = "canvas2d_blend.rs"]
pub(super) mod blend;

use std::cell::Cell;

use self::blend::{ColorStr, FastBlend255, blend_cells32_blend_lut, blend_cells32_fast255};
use super::canvas2d_clip::{
    C2dClip, clear_polys_clipped, clear_rect_device_clipped, fill_polys_clipped,
    fill_rect_device_clipped, fill_subs_clipped_ref,
};
use super::canvas2d_gpu::materialize_deferred_p2d_native;
use super::canvas2d_raster::{
    BlendLut, BlendStyle, BlendStyleRef, NativeC2dState, SubPath, js_round, resolve_cached_blend,
    resolve_cached_blend_entry, tp_pt, with_c2d_native_mut,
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

#[inline(always)]
fn is_aligned_full_buf(store: &[Cell<u8>], w: i32, h: i32) -> bool {
    let stride = (w as usize).saturating_mul(4);
    stride > 0
        && store.len() >= (h as usize).saturating_mul(stride)
        && ((store.as_ptr() as usize) & 3) == 0
}

#[inline(always)]
fn fill_cells32_opaque(store: &[Cell<u8>], row: usize, px0: i32, px1: i32, px32: u32) {
    let n = (px1 - px0) as usize;
    if n == 0 {
        return;
    }
    // SAFETY: Caller verified `store` is 4-byte aligned, `row` is a multiple of 4,
    // and `row + px1 * 4 <= store.len()`. Single-threaded V8 isolate preserves `Cell` rules.
    let mut ptr = unsafe {
        store
            .as_ptr()
            .add(row + (px0 as usize) * 4)
            .cast::<Cell<u32>>()
    };
    let mut rem = n;
    if ((ptr as usize) & 4) != 0 {
        unsafe {
            (*ptr).set(px32);
            ptr = ptr.add(1);
        }
        rem -= 1;
    }
    let pairs = rem >> 1;
    if pairs > 0 {
        let px64 = u64::from(px32) | (u64::from(px32) << 32);
        let cells64 = unsafe { std::slice::from_raw_parts(ptr.cast::<Cell<u64>>(), pairs) };
        for c in cells64 {
            c.set(px64);
        }
        ptr = unsafe { ptr.add(pairs * 2) };
    }
    if (rem & 1) != 0 {
        unsafe { (*ptr).set(px32) };
    }
}

#[inline(always)]
fn clamp_x<const UNCLIPPED: bool>(x: f64, bx0_f: f64, bx1_f: f64) -> i32 {
    if UNCLIPPED {
        x.ceil() as i32
    } else {
        x.ceil().clamp(bx0_f, bx1_f) as i32
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn fill_circle_rows_32<const UNCLIPPED: bool>(
    store: &[Cell<u8>],
    py0: i32,
    py1: i32,
    stride: usize,
    r2: f64,
    tcx_m: f64,
    mut dy: f64,
    bx0_f: f64,
    bx1_f: f64,
    mut fill_span: impl FnMut(&[Cell<u8>], usize, i32, i32),
) -> bool {
    let mut row = (py0 as usize) * stride;
    let mut touched = false;
    for _ in py0..=py1 {
        let rem = r2 - dy * dy;
        dy += 1.0;
        if rem > 0.0 {
            let dx = rem.sqrt();
            let px0 = clamp_x::<UNCLIPPED>(tcx_m - dx, bx0_f, bx1_f);
            let px1 = clamp_x::<UNCLIPPED>(tcx_m + dx, bx0_f, bx1_f);
            if px0 < px1 {
                fill_span(store, row, px0, px1);
                touched = true;
            }
        }
        row += stride;
    }
    touched
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn stroke_circle_rows_32<const UNCLIPPED: bool>(
    store: &[Cell<u8>],
    py0: i32,
    py1: i32,
    stride: usize,
    r_outer2: f64,
    r_inner2: f64,
    tcx_m: f64,
    mut dy: f64,
    bx0_f: f64,
    bx1_f: f64,
    mut fill_span: impl FnMut(&[Cell<u8>], usize, i32, i32),
) -> bool {
    if r_inner2 <= 0.0 {
        return fill_circle_rows_32::<UNCLIPPED>(
            store, py0, py1, stride, r_outer2, tcx_m, dy, bx0_f, bx1_f, fill_span,
        );
    }
    let mut row = (py0 as usize) * stride;
    let mut touched = false;
    for _ in py0..=py1 {
        let dy2 = dy * dy;
        dy += 1.0;
        let rem_out = r_outer2 - dy2;
        if rem_out > 0.0 {
            let dx_out = rem_out.sqrt();
            let px_lo = clamp_x::<UNCLIPPED>(tcx_m - dx_out, bx0_f, bx1_f);
            let px_ro = clamp_x::<UNCLIPPED>(tcx_m + dx_out, bx0_f, bx1_f);
            if px_lo < px_ro {
                let rem_in = r_inner2 - dy2;
                if rem_in <= 0.0 {
                    fill_span(store, row, px_lo, px_ro);
                    touched = true;
                } else {
                    let dx_in = rem_in.sqrt();
                    let px_li = clamp_x::<UNCLIPPED>(tcx_m - dx_in, bx0_f, bx1_f);
                    let px_ri = clamp_x::<UNCLIPPED>(tcx_m + dx_in, bx0_f, bx1_f);
                    if px_li >= px_ri {
                        fill_span(store, row, px_lo, px_ro);
                        touched = true;
                    } else {
                        if px_lo < px_li {
                            fill_span(store, row, px_lo, px_li);
                            touched = true;
                        }
                        if px_ri < px_ro {
                            fill_span(store, row, px_ri, px_ro);
                            touched = true;
                        }
                    }
                }
            }
        }
        row += stride;
    }
    touched
}

struct CircleGeom {
    py0: i32,
    py1: i32,
    stride: usize,
    tcx_m: f64,
    dy: f64,
    bx0_f: f64,
    bx1_f: f64,
    unclipped_x: bool,
    tr: f64,
    r_outer: f64,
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
    Some(CircleGeom {
        py0,
        py1,
        stride: (w as usize).saturating_mul(4),
        tcx_m: tcx - 0.5,
        dy: (py0 as f64 + 0.5) - tcy,
        bx0_f,
        bx1_f,
        unclipped_x: tcx - r_outer >= bx0_f + 1.0 && tcx + r_outer <= bx1_f - 1.0,
        tr,
        r_outer,
    })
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
    if style.is_transparent() {
        return false;
    }
    let Some(g) = prep_circle_geom(clip, w, h, fc, m, 0.0) else {
        return false;
    };
    let full_buf = g.stride > 0 && store.len() >= (h as usize).saturating_mul(g.stride);
    let r2 = g.tr * g.tr;
    if full_buf
        && let BlendStyleRef::Opaque(rgba) = style
        && (store.as_ptr() as usize) & 3 == 0
    {
        let px32 = u32::from_ne_bytes(rgba);
        let span =
            |s: &[Cell<u8>], r: usize, x0: i32, x1: i32| fill_cells32_opaque(s, r, x0, x1, px32);
        return if g.unclipped_x {
            fill_circle_rows_32::<true>(
                store, g.py0, g.py1, g.stride, r2, g.tcx_m, g.dy, g.bx0_f, g.bx1_f, span,
            )
        } else {
            fill_circle_rows_32::<false>(
                store, g.py0, g.py1, g.stride, r2, g.tcx_m, g.dy, g.bx0_f, g.bx1_f, span,
            )
        };
    }
    let mut touched = false;
    let mut row = (g.py0 as usize) * g.stride;
    let mut dy = g.dy;
    for py in g.py0..=g.py1 {
        let rem = r2 - dy * dy;
        dy += 1.0;
        if rem > 0.0 {
            let dx = rem.sqrt();
            let px0 = (g.tcx_m - dx).ceil().clamp(g.bx0_f, g.bx1_f) as i32;
            let px1 = (g.tcx_m + dx).ceil().clamp(g.bx0_f, g.bx1_f) as i32;
            if px0 < px1 {
                if full_buf {
                    style.fill_slice_unchecked(
                        &store[row + (px0 as usize) * 4..row + (px1 as usize) * 4],
                    );
                    touched = true;
                } else if style.fill_span_unclipped(store, w, h, py, px0, px1) {
                    touched = true;
                }
            }
        }
        row += g.stride;
    }
    touched
}

/// Aligned 32-bit translucent circle fill using zero-TLS `FastBlend255` (NEON / SWAR).
#[inline]
#[allow(clippy::too_many_arguments)]
fn fill_fast_circle_fast255(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    fc: FastCircle,
    m: [f64; 6],
    fb: &FastBlend255,
) -> bool {
    let Some(g) = prep_circle_geom(clip, w, h, fc, m, 0.0) else {
        return false;
    };
    let r2 = g.tr * g.tr;
    let span = |s: &[Cell<u8>], r: usize, x0: i32, x1: i32| blend_cells32_fast255(s, r, x0, x1, fb);
    if g.unclipped_x {
        fill_circle_rows_32::<true>(
            store, g.py0, g.py1, g.stride, r2, g.tcx_m, g.dy, g.bx0_f, g.bx1_f, span,
        )
    } else {
        fill_circle_rows_32::<false>(
            store, g.py0, g.py1, g.stride, r2, g.tcx_m, g.dy, g.bx0_f, g.bx1_f, span,
        )
    }
}

/// Aligned 32-bit translucent circle fill using the 1 KB `BlendLut` on `NativeC2dState`.
#[inline]
#[allow(clippy::too_many_arguments)]
fn fill_fast_circle_blend_lut(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    fc: FastCircle,
    m: [f64; 6],
    lut: &BlendLut,
) -> bool {
    let Some(g) = prep_circle_geom(clip, w, h, fc, m, 0.0) else {
        return false;
    };
    let r2 = g.tr * g.tr;
    let span =
        |s: &[Cell<u8>], r: usize, x0: i32, x1: i32| blend_cells32_blend_lut(s, r, x0, x1, lut);
    if g.unclipped_x {
        fill_circle_rows_32::<true>(
            store, g.py0, g.py1, g.stride, r2, g.tcx_m, g.dy, g.bx0_f, g.bx1_f, span,
        )
    } else {
        fill_circle_rows_32::<false>(
            store, g.py0, g.py1, g.stride, r2, g.tcx_m, g.dy, g.bx0_f, g.bx1_f, span,
        )
    }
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
    if style.is_transparent() {
        return false;
    }
    let hw = lw.max(1.0) * 0.5;
    let Some(g) = prep_circle_geom(clip, w, h, fc, m, hw) else {
        return false;
    };
    let r_inner = (g.tr - hw).max(0.0);
    let (r_outer2, r_inner2) = (g.r_outer * g.r_outer, r_inner * r_inner);
    let full_buf = g.stride > 0 && store.len() >= (h as usize).saturating_mul(g.stride);
    if full_buf
        && let BlendStyleRef::Opaque(rgba) = style
        && (store.as_ptr() as usize) & 3 == 0
    {
        let px32 = u32::from_ne_bytes(rgba);
        let span =
            |s: &[Cell<u8>], r: usize, x0: i32, x1: i32| fill_cells32_opaque(s, r, x0, x1, px32);
        return if g.unclipped_x {
            stroke_circle_rows_32::<true>(
                store, g.py0, g.py1, g.stride, r_outer2, r_inner2, g.tcx_m, g.dy, g.bx0_f, g.bx1_f,
                span,
            )
        } else {
            stroke_circle_rows_32::<false>(
                store, g.py0, g.py1, g.stride, r_outer2, r_inner2, g.tcx_m, g.dy, g.bx0_f, g.bx1_f,
                span,
            )
        };
    }
    let mut row = (g.py0 as usize) * g.stride;
    let mut dy = g.dy;
    let mut touched = false;
    let mut blit = |py: i32, row_off: usize, px0: i32, px1: i32| {
        if px0 < px1 {
            if full_buf {
                style.fill_slice_unchecked(
                    &store[row_off + (px0 as usize) * 4..row_off + (px1 as usize) * 4],
                );
                touched = true;
            } else if style.fill_span_unclipped(store, w, h, py, px0, px1) {
                touched = true;
            }
        }
    };
    for py in g.py0..=g.py1 {
        let dy2 = dy * dy;
        dy += 1.0;
        let rem_out = r_outer2 - dy2;
        if rem_out > 0.0 {
            let dx_out = rem_out.sqrt();
            let px_lo = (g.tcx_m - dx_out).ceil().clamp(g.bx0_f, g.bx1_f) as i32;
            let px_ro = (g.tcx_m + dx_out).ceil().clamp(g.bx0_f, g.bx1_f) as i32;
            if px_lo < px_ro {
                let rem_in = r_inner2 - dy2;
                if rem_in <= 0.0 {
                    blit(py, row, px_lo, px_ro);
                } else {
                    let dx_in = rem_in.sqrt();
                    let px_li = (g.tcx_m - dx_in).ceil().clamp(g.bx0_f, g.bx1_f) as i32;
                    let px_ri = (g.tcx_m + dx_in).ceil().clamp(g.bx0_f, g.bx1_f) as i32;
                    if px_li >= px_ri {
                        blit(py, row, px_lo, px_ro);
                    } else {
                        blit(py, row, px_lo, px_li);
                        blit(py, row, px_ri, px_ro);
                    }
                }
            }
        }
        row += g.stride;
    }
    touched
}

/// Aligned 32-bit translucent circular ring stroke using zero-TLS `FastBlend255` (NEON / SWAR).
#[inline]
#[allow(clippy::too_many_arguments)]
fn stroke_fast_circle_fast255(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    fc: FastCircle,
    m: [f64; 6],
    lw: f64,
    fb: &FastBlend255,
) -> bool {
    let hw = lw.max(1.0) * 0.5;
    let Some(g) = prep_circle_geom(clip, w, h, fc, m, hw) else {
        return false;
    };
    let r_inner = (g.tr - hw).max(0.0);
    let (r_outer2, r_inner2) = (g.r_outer * g.r_outer, r_inner * r_inner);
    let span = |s: &[Cell<u8>], r: usize, x0: i32, x1: i32| blend_cells32_fast255(s, r, x0, x1, fb);
    if g.unclipped_x {
        stroke_circle_rows_32::<true>(
            store, g.py0, g.py1, g.stride, r_outer2, r_inner2, g.tcx_m, g.dy, g.bx0_f, g.bx1_f,
            span,
        )
    } else {
        stroke_circle_rows_32::<false>(
            store, g.py0, g.py1, g.stride, r_outer2, r_inner2, g.tcx_m, g.dy, g.bx0_f, g.bx1_f,
            span,
        )
    }
}

/// Aligned 32-bit translucent circular ring stroke using the 1 KB `BlendLut` on `NativeC2dState`.
#[inline]
#[allow(clippy::too_many_arguments)]
fn stroke_fast_circle_blend_lut(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    fc: FastCircle,
    m: [f64; 6],
    lw: f64,
    lut: &BlendLut,
) -> bool {
    let hw = lw.max(1.0) * 0.5;
    let Some(g) = prep_circle_geom(clip, w, h, fc, m, hw) else {
        return false;
    };
    let r_inner = (g.tr - hw).max(0.0);
    let (r_outer2, r_inner2) = (g.r_outer * g.r_outer, r_inner * r_inner);
    let span =
        |s: &[Cell<u8>], r: usize, x0: i32, x1: i32| blend_cells32_blend_lut(s, r, x0, x1, lut);
    if g.unclipped_x {
        stroke_circle_rows_32::<true>(
            store, g.py0, g.py1, g.stride, r_outer2, r_inner2, g.tcx_m, g.dy, g.bx0_f, g.bx1_f,
            span,
        )
    } else {
        stroke_circle_rows_32::<false>(
            store, g.py0, g.py1, g.stride, r_outer2, r_inner2, g.tcx_m, g.dy, g.bx0_f, g.bx1_f,
            span,
        )
    }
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
        if let BlendStyleRef::Opaque(rgba) = style
            && ((buf.as_ptr() as usize) & 3) == 0
        {
            fill_cells32_opaque(buf, row, sx0, sx1_incl + 1, u32::from_ne_bytes(rgba));
        } else {
            style.fill_slice_unchecked(
                &buf[row + (sx0 as usize) * 4..row + ((sx1_incl + 1) as usize) * 4],
            );
        }
    } else {
        style.fill_span_unclipped(buf, w, h, py, sx0, sx1_incl + 1);
    }
}

/// Core exact single-pass scanline segment rasterizer parameterized over span
/// emission so opaque 64-bit, translucent `Lut32`, and masked/unaligned styles
/// share one closed-form geometry implementation.
#[inline]
#[allow(clippy::too_many_arguments)]
fn stamp_seg_spans(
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
        let px32 = u32::from_ne_bytes(rgba);
        stamp_seg_spans(cx0, cy0, cx1, cy1, p, q, rad, |py, sx0, sx1| {
            fill_cells32_opaque(buf, (py as usize) * stride, sx0, sx1 + 1, px32);
        });
    } else {
        stamp_seg_spans(cx0, cy0, cx1, cy1, p, q, rad, |py, sx0, sx1| {
            write_span_fast(buf, cm, w, h, stride, full_buf, py, sx0, sx1, style);
        });
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn stroke_subs_with(
    clip: &C2dClip,
    w: i32,
    h: i32,
    m: [f64; 6],
    subs: &[SubPath],
    rad: i32,
    mut emit_span: impl FnMut(i32, i32, i32),
) -> bool {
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
            stamp_seg_spans(cx0, cy0, cx1, cy1, p, q, rad, &mut emit_span);
            p = q;
        }
        if s.closed {
            stamp_seg_spans(cx0, cy0, cx1, cy1, p, p0, rad, &mut emit_span);
        }
    }
    touched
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
        let px32 = u32::from_ne_bytes(rgba);
        stroke_subs_with(clip, w, h, m, subs, rad, |py, sx0, sx1| {
            fill_cells32_opaque(store, (py as usize) * stride, sx0, sx1 + 1, px32);
        })
    } else {
        stroke_subs_with(clip, w, h, m, subs, rad, |py, sx0, sx1| {
            write_span_fast(store, cm, w, h, stride, full_buf, py, sx0, sx1, style);
        })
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
        if rgba[3] == 255 && ga >= 1.0 {
            return fill_fast_circle(store, &ns.clip, w, h, fc, m, BlendStyleRef::Opaque(rgba));
        }
        if is_aligned_full_buf(store, w, h) {
            if ga >= 1.0 {
                let fb = FastBlend255::from_rgba_opaque_ga(rgba);
                return fill_fast_circle_fast255(store, &ns.clip, w, h, fc, m, &fb);
            }
            let entry = resolve_cached_blend_entry(&mut ns.cached_fill_lut, rgba, ga);
            return if let Some(fb) = &entry.fast255 {
                fill_fast_circle_fast255(store, &ns.clip, w, h, fc, m, fb)
            } else {
                fill_fast_circle_blend_lut(store, &ns.clip, w, h, fc, m, &entry.lut)
            };
        }
        let style = resolve_cached_blend(&mut ns.cached_fill_lut, rgba, ga);
        return fill_fast_circle(store, &ns.clip, w, h, fc, m, style);
    }
    let style = resolve_cached_blend(&mut ns.cached_fill_lut, rgba, ga);
    if style.is_transparent() {
        return false;
    }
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
        if rgba[3] == 255 && ga >= 1.0 {
            return stroke_fast_circle(
                store,
                &ns.clip,
                w,
                h,
                fc,
                m,
                lw,
                BlendStyleRef::Opaque(rgba),
            );
        }
        if is_aligned_full_buf(store, w, h) {
            if ga >= 1.0 {
                let fb = FastBlend255::from_rgba_opaque_ga(rgba);
                return stroke_fast_circle_fast255(store, &ns.clip, w, h, fc, m, lw, &fb);
            }
            let entry = resolve_cached_blend_entry(&mut ns.cached_stroke_lut, rgba, ga);
            return if let Some(fb) = &entry.fast255 {
                stroke_fast_circle_fast255(store, &ns.clip, w, h, fc, m, lw, fb)
            } else {
                stroke_fast_circle_blend_lut(store, &ns.clip, w, h, fc, m, lw, &entry.lut)
            };
        }
        let style = resolve_cached_blend(&mut ns.cached_stroke_lut, rgba, ga);
        return stroke_fast_circle(store, &ns.clip, w, h, fc, m, lw, style);
    }
    let rad = (js_round(lw.max(1.0) / 2.0) as i32).max(1);
    if !(rgba[3] == 255 && ga >= 1.0)
        && !matches!(ns.clip, C2dClip::Mask(_))
        && is_aligned_full_buf(store, w, h)
    {
        let stride = (w as usize).saturating_mul(4);
        if ga >= 1.0 {
            let fb = FastBlend255::from_rgba_opaque_ga(rgba);
            return stroke_subs_with(&ns.clip, w, h, m, &ns.path.subs, rad, |py, sx0, sx1| {
                blend_cells32_fast255(store, (py as usize) * stride, sx0, sx1 + 1, &fb);
            });
        }
        let entry = resolve_cached_blend_entry(&mut ns.cached_stroke_lut, rgba, ga);
        return if let Some(fb) = &entry.fast255 {
            stroke_subs_with(&ns.clip, w, h, m, &ns.path.subs, rad, |py, sx0, sx1| {
                blend_cells32_fast255(store, (py as usize) * stride, sx0, sx1 + 1, fb);
            })
        } else {
            let lut = &entry.lut;
            stroke_subs_with(&ns.clip, w, h, m, &ns.path.subs, rad, |py, sx0, sx1| {
                blend_cells32_blend_lut(store, (py as usize) * stride, sx0, sx1 + 1, lut);
            })
        };
    }
    let style = resolve_cached_blend(&mut ns.cached_stroke_lut, rgba, ga);
    if style.is_transparent() {
        return false;
    }
    stroke_subs_ref(store, &ns.clip, w, h, m, &ns.path.subs, rad, style)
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
        let touched = fill_native_path_into(ns, &store, w, h, m, rgba, ga, evenodd);
        ns.backing_store = Some(store);
        if touched {
            ns.bump_dirty();
        }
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
        let touched = stroke_native_path_into(ns, &store, w, h, m, rgba, ga, lw);
        ns.backing_store = Some(store);
        if touched {
            ns.bump_dirty();
        }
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
            ns.bump_dirty();
        }
        true
    })
    .unwrap_or(false)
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
        if !matches!(ns.clip, C2dClip::Mask(_)) && is_aligned_full_buf(&store, w, h) {
            if rgba[3] == 255 && ga >= 1.0 {
                let px32 = u32::from_ne_bytes(rgba);
                let mut emit = |py: i32, sx0: i32, sx1: i32| {
                    fill_cells32_opaque(&store, (py as usize) * stride, sx0, sx1 + 1, px32)
                };
                for i in 0..4 {
                    stamp_seg_spans(cx0, cy0, cx1, cy1, pts[i], pts[(i + 1) & 3], rad, &mut emit);
                }
            } else if ga >= 1.0 {
                let fb = FastBlend255::from_rgba_opaque_ga(rgba);
                let mut emit = |py: i32, sx0: i32, sx1: i32| {
                    blend_cells32_fast255(&store, (py as usize) * stride, sx0, sx1 + 1, &fb)
                };
                for i in 0..4 {
                    stamp_seg_spans(cx0, cy0, cx1, cy1, pts[i], pts[(i + 1) & 3], rad, &mut emit);
                }
            } else {
                let entry = resolve_cached_blend_entry(&mut ns.cached_stroke_lut, rgba, ga);
                if let Some(fb) = &entry.fast255 {
                    let mut emit = |py: i32, sx0: i32, sx1: i32| {
                        blend_cells32_fast255(&store, (py as usize) * stride, sx0, sx1 + 1, fb)
                    };
                    for i in 0..4 {
                        stamp_seg_spans(
                            cx0,
                            cy0,
                            cx1,
                            cy1,
                            pts[i],
                            pts[(i + 1) & 3],
                            rad,
                            &mut emit,
                        );
                    }
                } else {
                    let lut = &entry.lut;
                    let mut emit = |py: i32, sx0: i32, sx1: i32| {
                        blend_cells32_blend_lut(&store, (py as usize) * stride, sx0, sx1 + 1, lut)
                    };
                    for i in 0..4 {
                        stamp_seg_spans(
                            cx0,
                            cy0,
                            cx1,
                            cy1,
                            pts[i],
                            pts[(i + 1) & 3],
                            rad,
                            &mut emit,
                        );
                    }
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
        }
        ns.backing_store = Some(store);
        ns.bump_dirty();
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
        let Some(store) = ns.backing_store.as_deref() else {
            return false;
        };
        let touched = clear_rect_into(store, &ns.clip, ns.w, ns.h, ns.mat, x, y, rw, rh);
        if touched {
            ns.bump_dirty();
        }
        true
    })
    .unwrap_or(false)
}

/// Native snapshot of the 5 hot style properties mirrored in [`NativeC2dState`],
/// letting `c2d_save_impl` / `c2d_restore_impl` skip 5 V8 getter/setter FFI calls
/// and CSS color re-parsing per `save()`/`restore()` pair.
/// Stored inline on [`NativeC2dState::style_stack`] so canvas teardown/reset/batch
/// removal automatically reclaims every unpaired `save()` snapshot with zero leak.
pub(crate) struct NativeStyleSnap {
    pub(super) depth: usize,
    pub(super) fill_str: ColorStr,
    pub(super) fill_rgba: Option<[u8; 4]>,
    pub(super) last_fill_rgba: [u8; 4],
    pub(super) fill_is_obj: bool,
    pub(super) stroke_str: ColorStr,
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
pub(super) fn push_native_style_snap(ns: &mut NativeC2dState, depth: usize) {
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
    if depth == 1 || v.last().is_some_and(|last| last.depth >= depth) {
        v.retain(|e| e.depth < depth);
    }
    v.push(entry);
}

/// Restore the native style snapshot for `expected_depth`.
/// Returns `Some((fill_was_obj, stroke_was_obj, fill_changed, stroke_changed))`.
#[inline]
pub(super) fn pop_restore_native_style_snap(
    ns: &mut NativeC2dState,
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
                    fill_fast_circle_fast255(&b_lut_fill, clip, w, h, fc, id, &fb)
                } else {
                    let e = resolve_cached_blend_entry(&mut fill_cache, rgba, ga);
                    if let Some(fb) = &e.fast255 {
                        fill_fast_circle_fast255(&b_lut_fill, clip, w, h, fc, id, fb)
                    } else {
                        fill_fast_circle_blend_lut(&b_lut_fill, clip, w, h, fc, id, &e.lut)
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
                let s1 = if ga >= 1.0 {
                    let fb = FastBlend255::from_rgba_opaque_ga(rgba);
                    stroke_fast_circle_fast255(&b_lut_stroke, clip, w, h, fc, id, lw, &fb)
                } else {
                    let e = resolve_cached_blend_entry(&mut stroke_cache, rgba, ga);
                    if let Some(fb) = &e.fast255 {
                        stroke_fast_circle_fast255(&b_lut_stroke, clip, w, h, fc, id, lw, fb)
                    } else {
                        stroke_fast_circle_blend_lut(&b_lut_stroke, clip, w, h, fc, id, lw, &e.lut)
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
                    blend_cells32_blend_lut(&b_fast, 0, x0, x1, &entry.lut);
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
}
