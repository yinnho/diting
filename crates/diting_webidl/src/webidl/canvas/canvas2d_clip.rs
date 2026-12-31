//! Native Canvas 2D clip state (`C2dClip`) with O(1) axis-aligned rectangle
//! detection/intersection and zero-allocation span-clamped rasterization.

use std::cell::Cell;
use std::sync::Arc;

use super::canvas2d_raster::{
    BlendStyle, BlendStyleRef, NativeC2dState, c2d_clear_rect_unclipped, c2d_fill_rect_unclipped,
    tp_pt,
};
use super::path2d::SubPath;

/// Native clipping region for `CanvasRenderingContext2D`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum C2dClip {
    /// Unclipped (full canvas `[0..w, 0..h)`).
    None,
    /// Axis-aligned integer device-pixel clip box `[x0, y0, x1, y1)` clamped to
    /// `[0..w, 0..h]`. Empty clip when `x0 >= x1 || y0 >= y1`.
    Rect { x0: i32, y0: i32, x1: i32, y1: i32 },
    /// Arbitrary non-rectangular clip mask (`w * h` bytes, `0` or `1`),
    /// shared via `Arc` across `save()`/`restore()`.
    Mask(Arc<Vec<u8>>),
}

impl C2dClip {
    pub(crate) const EMPTY: Self = Self::Rect {
        x0: 0,
        y0: 0,
        x1: 0,
        y1: 0,
    };

    #[inline]
    pub(crate) fn is_active(&self) -> bool {
        !matches!(self, Self::None)
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        matches!(self, Self::Rect { x0, y0, x1, y1 } if x0 >= x1 || y0 >= y1)
    }

    #[inline]
    pub(crate) fn mask_slice(&self) -> Option<&[u8]> {
        match self {
            Self::Mask(m) => Some(m.as_slice()),
            _ => None,
        }
    }

    /// Returns destination clip bounds `[x0, y0, x1, y1)` clamped to `[0..w, 0..h]`,
    /// or `None` if the clip is provably empty.
    #[inline]
    pub(crate) fn rect_bounds(&self, w: i32, h: i32) -> Option<(i32, i32, i32, i32)> {
        if w <= 0 || h <= 0 {
            return None;
        }
        match *self {
            Self::None | Self::Mask(_) => Some((0, 0, w, h)),
            Self::Rect { x0, y0, x1, y1 } => {
                let cx0 = x0.max(0);
                let cy0 = y0.max(0);
                let cx1 = x1.min(w);
                let cy1 = y1.min(h);
                (cx0 < cx1 && cy0 < cy1).then_some((cx0, cy0, cx1, cy1))
            }
        }
    }
}

/// Detect whether `subs` transformed by `m` covers an exact axis-aligned device
/// pixel rectangle matching `each_span` bit-for-bit (including empty paths).
///
/// Returns `Some(C2dClip::Rect { .. })` when provably identical to `each_span`,
/// or `None` when general polygon scanline rasterization is required.
#[inline]
pub(crate) fn detect_clip_rect(subs: &[SubPath], m: [f64; 6], w: i32, h: i32) -> Option<C2dClip> {
    if w <= 0 || h <= 0 {
        return Some(C2dClip::EMPTY);
    }
    let mut single: Option<&SubPath> = None;
    for s in subs {
        if s.pts.len() >= 2 {
            if single.is_some() {
                return None;
            }
            single = Some(s);
        }
    }
    let Some(sub) = single else {
        return Some(C2dClip::EMPTY);
    };
    let pts = &sub.pts;
    if pts.len() != 4 && pts.len() != 5 {
        return None;
    }
    let p0 = tp_pt(m, pts[0][0], pts[0][1]);
    let p1 = tp_pt(m, pts[1][0], pts[1][1]);
    let p2 = tp_pt(m, pts[2][0], pts[2][1]);
    let p3 = tp_pt(m, pts[3][0], pts[3][1]);
    if !p0[0].is_finite()
        || !p0[1].is_finite()
        || !p1[0].is_finite()
        || !p1[1].is_finite()
        || !p2[0].is_finite()
        || !p2[1].is_finite()
        || !p3[0].is_finite()
        || !p3[1].is_finite()
    {
        return None;
    }
    if pts.len() == 5 {
        let p4 = tp_pt(m, pts[4][0], pts[4][1]);
        if p4[0] != p0[0] || p4[1] != p0[1] {
            return None;
        }
    }
    let is_hv = p0[1] == p1[1] && p1[0] == p2[0] && p2[1] == p3[1] && p3[0] == p0[0];
    let is_vh = p0[0] == p1[0] && p1[1] == p2[1] && p2[0] == p3[0] && p3[1] == p0[1];
    if !is_hv && !is_vh {
        return None;
    }
    let rx_min = p0[0].min(p2[0]);
    let rx_max = p0[0].max(p2[0]);
    let ry_min = p0[1].min(p2[1]);
    let ry_max = p0[1].max(p2[1]);
    if rx_min >= rx_max || ry_min >= ry_max {
        return Some(C2dClip::EMPTY);
    }
    // Exact horizontal coverage of `each_span`:
    //   px0 = ((span - 0.5).ceil() as i32).max(0)
    //   px1 = ((ex   - 0.5).ceil() as i32).min(w)
    let px0 = ((rx_min - 0.5).ceil() as i32).clamp(0, w);
    let px1 = ((rx_max - 0.5).ceil() as i32).clamp(0, w);
    if px0 >= px1 {
        return Some(C2dClip::EMPTY);
    }
    // Exact vertical coverage of `each_span`:
    //   row `py` in `0..h` is active iff `ry_min <= py + 0.5 && py + 0.5 < ry_max`.
    let mut py0 = ((ry_min - 0.5).ceil() as i32).clamp(0, h);
    while py0 > 0 && ry_min <= (py0 - 1) as f64 + 0.5 {
        py0 -= 1;
    }
    while py0 < h && ry_min > py0 as f64 + 0.5 {
        py0 += 1;
    }
    let mut py1 = ((ry_max - 0.5).ceil() as i32).clamp(0, h);
    while py1 < h && (py1 as f64 + 0.5) < ry_max {
        py1 += 1;
    }
    while py1 > py0 && (py1 - 1) as f64 + 0.5 >= ry_max {
        py1 -= 1;
    }
    if py0 >= py1 {
        return Some(C2dClip::EMPTY);
    }
    Some(C2dClip::Rect {
        x0: px0,
        y0: py0,
        x1: px1,
        y1: py1,
    })
}

/// Intersect an existing `C2dClip` with a new `C2dClip::Rect`.
#[inline]
pub(crate) fn intersect_clip_rect(cur: &C2dClip, new_rect: C2dClip, w: i32, h: i32) -> C2dClip {
    let C2dClip::Rect { x0, y0, x1, y1 } = new_rect else {
        return new_rect;
    };
    if w <= 0 || h <= 0 || x0 >= x1 || y0 >= y1 {
        return C2dClip::EMPTY;
    }
    match cur {
        C2dClip::None => C2dClip::Rect { x0, y0, x1, y1 },
        C2dClip::Rect {
            x0: cx0,
            y0: cy0,
            x1: cx1,
            y1: cy1,
        } => {
            let ix0 = (*cx0).max(x0);
            let iy0 = (*cy0).max(y0);
            let ix1 = (*cx1).min(x1);
            let iy1 = (*cy1).min(y1);
            if ix0 >= ix1 || iy0 >= iy1 {
                C2dClip::EMPTY
            } else {
                C2dClip::Rect {
                    x0: ix0,
                    y0: iy0,
                    x1: ix1,
                    y1: iy1,
                }
            }
        }
        C2dClip::Mask(cm) => {
            let wu = w as usize;
            let mask_len = wu.saturating_mul(h as usize);
            let mut next = vec![0u8; mask_len];
            for py in (y0 as usize)..(y1 as usize) {
                let row = py * wu;
                let s = row + (x0 as usize);
                let e = (row + (x1 as usize)).min(cm.len()).min(next.len());
                if s < e {
                    next[s..e].copy_from_slice(&cm[s..e]);
                }
            }
            C2dClip::Mask(Arc::new(next))
        }
    }
}

/// Intersect an existing `C2dClip` with arbitrary subpaths transformed by `m`.
pub(crate) fn intersect_clip_subs(
    cur: &C2dClip,
    subs: &[SubPath],
    m: [f64; 6],
    evenodd: bool,
    w: i32,
    h: i32,
) -> C2dClip {
    if w <= 0 || h <= 0 || cur.is_empty() {
        return C2dClip::EMPTY;
    }
    if let Some(rect) = detect_clip_rect(subs, m, w, h) {
        return intersect_clip_rect(cur, rect, w, h);
    }
    let wu = w as usize;
    let mask_len = wu.saturating_mul(h as usize);
    let mut mask = vec![0u8; mask_len];
    match cur {
        C2dClip::None => {
            each_span_subs(subs, m, evenodd, w, h, None, |py, px0, px1| {
                let row = (py as usize) * wu;
                let s = row + (px0 as usize);
                let e = (row + (px1 as usize)).min(mask.len());
                if s < e {
                    mask[s..e].fill(1);
                }
            });
        }
        C2dClip::Rect { x0, y0, x1, y1 } => {
            let (rx0, ry0, rx1, ry1) = (*x0, *y0, *x1, *y1);
            each_span_subs(subs, m, evenodd, w, h, Some((ry0, ry1)), |py, px0, px1| {
                let sx0 = px0.max(rx0);
                let sx1 = px1.min(rx1);
                if sx0 < sx1 {
                    let row = (py as usize) * wu;
                    let s = row + (sx0 as usize);
                    let e = (row + (sx1 as usize)).min(mask.len());
                    if s < e {
                        mask[s..e].fill(1);
                    }
                }
            });
        }
        C2dClip::Mask(cm) => {
            each_span_subs(subs, m, evenodd, w, h, None, |py, px0, px1| {
                let row = (py as usize) * wu;
                let s = row + (px0 as usize);
                let e = (row + (px1 as usize)).min(mask.len()).min(cm.len());
                if s < e {
                    mask[s..e].copy_from_slice(&cm[s..e]);
                }
            });
        }
    }
    C2dClip::Mask(Arc::new(mask))
}

/// Apply `ctx.clip()` directly onto `NativeC2dState` without touching JS.
#[inline]
pub(crate) fn c2d_clip_native(
    ns: &mut NativeC2dState,
    path_subs: Option<&[SubPath]>,
    evenodd: bool,
) {
    if path_subs.is_none() && ns.fast_circle.is_some() {
        ns.materialize_fast_circle();
    }
    let subs = path_subs.unwrap_or(&ns.path.subs);
    ns.clip = intersect_clip_subs(&ns.clip, subs, ns.mat, evenodd, ns.w, ns.h);
}

/// Fill a device-pixel axis-aligned rectangle `[px0..px1, py0..py1)` respecting `clip`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn fill_rect_device_clipped(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    px0: i32,
    py0: i32,
    px1: i32,
    py1: i32,
    ga: f64,
    rgba: [u8; 4],
) -> bool {
    if px0 >= px1 || py0 >= py1 {
        return false;
    }
    match clip {
        C2dClip::None => c2d_fill_rect_unclipped(store, w, h, px0, py0, px1, py1, ga, rgba),
        C2dClip::Rect { x0, y0, x1, y1 } => {
            let bx0 = px0.max(*x0);
            let by0 = py0.max(*y0);
            let bx1 = px1.min(*x1);
            let by1 = py1.min(*y1);
            if bx0 < bx1 && by0 < by1 {
                c2d_fill_rect_unclipped(store, w, h, bx0, by0, bx1, by1, ga, rgba)
            } else {
                false
            }
        }
        C2dClip::Mask(cm) => {
            let style = BlendStyle::new(rgba, ga);
            if style.is_transparent() {
                return false;
            }
            for py in py0..py1 {
                for px in px0..px1 {
                    style.set_pixel_mask(store, cm, w, h, px, py);
                }
            }
            true
        }
    }
}

/// Clear a device-pixel axis-aligned rectangle `[px0..px1, py0..py1)` respecting `clip`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn clear_rect_device_clipped(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    px0: i32,
    py0: i32,
    px1: i32,
    py1: i32,
) -> bool {
    if px0 >= px1 || py0 >= py1 {
        return false;
    }
    match clip {
        C2dClip::None => c2d_clear_rect_unclipped(store, w, h, px0, py0, px1, py1),
        C2dClip::Rect { x0, y0, x1, y1 } => {
            let bx0 = px0.max(*x0);
            let by0 = py0.max(*y0);
            let bx1 = px1.min(*x1);
            let by1 = py1.min(*y1);
            if bx0 < bx1 && by0 < by1 {
                c2d_clear_rect_unclipped(store, w, h, bx0, by0, bx1, by1)
            } else {
                false
            }
        }
        C2dClip::Mask(cm) => {
            let wu = w as usize;
            let mut touched = false;
            for py in py0..py1 {
                let row = (py as usize) * wu;
                for px in px0..px1 {
                    let pix = row + (px as usize);
                    if pix >= cm.len() || cm[pix] == 0 {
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
            touched
        }
    }
}

/// Fill transformed polygons (used for rotated/skewed `fillRect`) respecting `clip`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_polys_clipped(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    polys: &[Vec<[f64; 2]>],
    evenodd: bool,
    style: &BlendStyle,
) -> bool {
    if clip.is_empty() || style.is_transparent() {
        return false;
    }
    let mut touched = false;
    match clip {
        C2dClip::None => {
            each_span(polys, evenodd, w, h, |py, px0, px1| {
                if style.fill_span_unclipped(store, w, h, py, px0, px1) {
                    touched = true;
                }
            });
        }
        C2dClip::Rect { x0, y0, x1, y1 } => {
            let (rx0, ry0, rx1, ry1) = (*x0, *y0, *x1, *y1);
            each_span(polys, evenodd, w, h, |py, px0, px1| {
                if py < ry0 || py >= ry1 {
                    return;
                }
                let sx0 = px0.max(rx0);
                let sx1 = px1.min(rx1);
                if sx0 < sx1 && style.fill_span_unclipped(store, w, h, py, sx0, sx1) {
                    touched = true;
                }
            });
        }
        C2dClip::Mask(cm) => {
            each_span(polys, evenodd, w, h, |py, px0, px1| {
                if px0 < px1 {
                    touched = true;
                    for px in px0..px1 {
                        style.set_pixel_mask(store, cm, w, h, px, py);
                    }
                }
            });
        }
    }
    touched
}

/// Clear transformed polygons (used for rotated/skewed `clearRect`) respecting `clip`.
pub(crate) fn clear_polys_clipped(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    polys: &[Vec<[f64; 2]>],
) -> bool {
    if clip.is_empty() {
        return false;
    }
    let mut touched = false;
    match clip {
        C2dClip::None => {
            each_span(polys, false, w, h, |py, px0, px1| {
                if c2d_clear_rect_unclipped(store, w, h, px0, py, px1, py + 1) {
                    touched = true;
                }
            });
        }
        C2dClip::Rect { x0, y0, x1, y1 } => {
            let (rx0, ry0, rx1, ry1) = (*x0, *y0, *x1, *y1);
            each_span(polys, false, w, h, |py, px0, px1| {
                if py < ry0 || py >= ry1 {
                    return;
                }
                let sx0 = px0.max(rx0);
                let sx1 = px1.min(rx1);
                if sx0 < sx1 && c2d_clear_rect_unclipped(store, w, h, sx0, py, sx1, py + 1) {
                    touched = true;
                }
            });
        }
        C2dClip::Mask(cm) => {
            let wu = w as usize;
            each_span(polys, false, w, h, |py, px0, px1| {
                let row = (py as usize) * wu;
                for px in px0..px1 {
                    let pix = row + (px as usize);
                    if pix >= cm.len() || cm[pix] == 0 {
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
        }
    }
    touched
}

/// Painter-direct aligned subpath fill (zero per-row dispatch, zero LUT rebuild
/// on `ga >= 1.0`, NEON-hoisted rect & scanline spans). Returns painted `(y0, y1)`
/// row range or `None` when nothing was drawn.
#[cfg_attr(not(debug_assertions), inline(always))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_subs_aligned_painter<P: super::canvas2d_circle::blend::CircleSpanPainter>(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    subs: &[SubPath],
    m: [f64; 6],
    evenodd: bool,
    painter: &P,
) -> Option<(i32, i32)> {
    let (cx0, cy0, cx1, cy1) = clip.rect_bounds(w, h)?;
    if subs.is_empty() {
        return None;
    }
    let stride = (w as usize).saturating_mul(4);
    let base_ptr = store.as_ptr() as *mut u8;
    if let Some(rect) = detect_clip_rect(subs, m, w, h) {
        let C2dClip::Rect { x0, y0, x1, y1 } = rect else {
            return None;
        };
        let bx0 = x0.max(cx0);
        let by0 = y0.max(cy0);
        let bx1 = x1.min(cx1);
        let by1 = y1.min(cy1);
        if bx0 < bx1 && by0 < by1 {
            // SAFETY: Caller verified 4-byte aligned full buffer and `[bx0..bx1, by0..by1]` in bounds.
            unsafe { painter.paint_rect(base_ptr, stride, by0, by1 - 1, bx0, bx1 - 1) };
            return Some((by0, by1));
        }
        return None;
    }
    let (mut dirty_y0, mut dirty_y1) = (h, 0);
    let clip_y = if cy0 == 0 && cy1 == h {
        None
    } else {
        Some((cy0, cy1))
    };
    each_span_subs(subs, m, evenodd, w, h, clip_y, |py, px0, px1| {
        let sx0 = px0.max(cx0);
        let sx1 = px1.min(cx1);
        if sx0 < sx1 {
            // SAFETY: Caller verified 4-byte aligned full buffer and `[sx0..sx1)` in bounds.
            unsafe {
                painter.paint_span(
                    base_ptr.add((py as usize) * stride + (sx0 as usize) * 4),
                    (sx1 - sx0) as usize,
                );
            }
            if py < dirty_y0 {
                dirty_y0 = py;
            }
            if py + 1 > dirty_y1 {
                dirty_y1 = py + 1;
            }
        }
    });
    (dirty_y0 < dirty_y1).then_some((dirty_y0, dirty_y1))
}

/// Fill subpaths transformed by `m` directly without allocating polygon `Vec`s,
/// accelerating both single-rectangle paths and clipped span fills.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_subs_clipped_ref(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    subs: &[SubPath],
    m: [f64; 6],
    evenodd: bool,
    rgba: [u8; 4],
    ga: f64,
    style: BlendStyleRef<'_>,
) -> bool {
    if clip.is_empty() || style.is_transparent() || subs.is_empty() {
        return false;
    }
    if let Some(C2dClip::Rect { x0, y0, x1, y1 }) = detect_clip_rect(subs, m, w, h) {
        return fill_rect_device_clipped(store, clip, w, h, x0, y0, x1, y1, ga, rgba);
    }
    let stride = (w as usize).saturating_mul(4);
    let fast255_ok = rgba[3] > 0
        && rgba[3] < 255
        && ga >= 1.0
        && !matches!(clip, C2dClip::Mask(_))
        && stride > 0
        && store.len() >= (h as usize).saturating_mul(stride)
        && ((store.as_ptr() as usize) & 3) == 0;
    let mut touched = false;
    match clip {
        C2dClip::None => {
            if fast255_ok {
                let fb = super::canvas2d_circle::blend::FastBlend255::from_rgba_opaque_ga(rgba);
                each_span_subs(subs, m, evenodd, w, h, None, |py, px0, px1| {
                    let sx0 = px0.max(0);
                    let sx1 = px1.min(w);
                    if sx0 < sx1 {
                        super::canvas2d_circle::blend::blend_cells32_fast255(
                            store,
                            (py as usize) * stride,
                            sx0,
                            sx1,
                            &fb,
                        );
                        touched = true;
                    }
                });
            } else {
                each_span_subs(subs, m, evenodd, w, h, None, |py, px0, px1| {
                    if style.fill_span_unclipped(store, w, h, py, px0, px1) {
                        touched = true;
                    }
                });
            }
        }
        C2dClip::Rect { x0, y0, x1, y1 } => {
            let (rx0, ry0, rx1, ry1) = (*x0, *y0, *x1, *y1);
            if fast255_ok {
                let fb = super::canvas2d_circle::blend::FastBlend255::from_rgba_opaque_ga(rgba);
                each_span_subs(subs, m, evenodd, w, h, Some((ry0, ry1)), |py, px0, px1| {
                    let sx0 = px0.max(rx0);
                    let sx1 = px1.min(rx1);
                    if sx0 < sx1 {
                        super::canvas2d_circle::blend::blend_cells32_fast255(
                            store,
                            (py as usize) * stride,
                            sx0,
                            sx1,
                            &fb,
                        );
                        touched = true;
                    }
                });
            } else {
                each_span_subs(subs, m, evenodd, w, h, Some((ry0, ry1)), |py, px0, px1| {
                    let sx0 = px0.max(rx0);
                    let sx1 = px1.min(rx1);
                    if sx0 < sx1 && style.fill_span_unclipped(store, w, h, py, sx0, sx1) {
                        touched = true;
                    }
                });
            }
        }
        C2dClip::Mask(cm) => {
            each_span_subs(subs, m, evenodd, w, h, None, |py, px0, px1| {
                if px0 < px1 {
                    touched = true;
                    for px in px0..px1 {
                        style.set_pixel_mask(store, cm, w, h, px, py);
                    }
                }
            });
        }
    }
    touched
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn fill_subs_clipped(
    store: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    subs: &[SubPath],
    m: [f64; 6],
    evenodd: bool,
    rgba: [u8; 4],
    ga: f64,
    style: &BlendStyle,
) -> bool {
    fill_subs_clipped_ref(
        store,
        clip,
        w,
        h,
        subs,
        m,
        evenodd,
        rgba,
        ga,
        style.as_ref(),
    )
}

#[derive(Clone, Copy)]
struct ScanEdge {
    y_min: f64,
    y_max: f64,
    x1: f64,
    y1: f64,
    dx_per_y: f64,
    dir: i32,
}

impl ScanEdge {
    const ZERO: Self = Self {
        y_min: 0.0,
        y_max: 0.0,
        x1: 0.0,
        y1: 0.0,
        dx_per_y: 0.0,
        dir: 0,
    };
}

#[derive(Default)]
struct ScanScratch {
    edges: Vec<ScanEdge>,
    active: Vec<ScanEdge>,
    evs: Vec<(f64, i32)>,
}

thread_local! {
    static SCAN_SCRATCH: Cell<ScanScratch> = const {
        Cell::new(ScanScratch {
            edges: Vec::new(),
            active: Vec::new(),
            evs: Vec::new(),
        })
    };
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn make_scan_edge(
    ylo: &mut f64,
    yhi: &mut f64,
    min_yc: f64,
    max_yc: f64,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
) -> Option<ScanEdge> {
    if y1 == y2 || !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
        return None;
    }
    let (y_min, y_max, dir) = if y2 > y1 { (y1, y2, 1) } else { (y2, y1, -1) };
    if y_max <= min_yc || y_min > max_yc {
        return None;
    }
    let dx_per_y = (x2 - x1) / (y2 - y1);
    if !dx_per_y.is_finite() {
        return None;
    }
    *ylo = (*ylo).min(y_min);
    *yhi = (*yhi).max(y_max);
    Some(ScanEdge {
        y_min,
        y_max,
        x1,
        y1,
        dx_per_y,
        dir,
    })
}

#[inline]
fn sort_edges_by_ymin(edges: &mut [ScanEdge]) {
    if edges.len() <= 16 {
        for i in 1..edges.len() {
            let key = edges[i];
            let mut j = i;
            while j > 0 && edges[j - 1].y_min > key.y_min {
                edges[j] = edges[j - 1];
                j -= 1;
            }
            edges[j] = key;
        }
    } else {
        edges.sort_by(|a, b| a.y_min.total_cmp(&b.y_min));
    }
}

#[inline]
fn sort_evs_small(evs: &mut [(f64, i32)]) {
    if evs.len() <= 16 {
        for i in 1..evs.len() {
            let key = evs[i];
            let mut j = i;
            while j > 0 && evs[j - 1].0.total_cmp(&key.0) == std::cmp::Ordering::Greater {
                evs[j] = evs[j - 1];
                j -= 1;
            }
            evs[j] = key;
        }
    } else {
        evs.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
}

#[inline]
fn emit_row_evs(
    evs: &mut [(f64, i32)],
    py: i32,
    evenodd: bool,
    w: i32,
    f: &mut impl FnMut(i32, i32, i32),
) {
    if evs.len() == 2 && evs[0].1 + evs[1].1 == 0 {
        let (a, b) = (evs[0].0, evs[1].0);
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let px0 = ((lo - 0.5).ceil() as i32).max(0);
        let px1 = ((hi - 0.5).ceil() as i32).min(w);
        if px0 < px1 {
            f(py, px0, px1);
        }
        return;
    }
    sort_evs_small(evs);
    let mut wind = 0i32;
    let mut span = 0.0;
    let mut open = false;
    for &(ex, dw) in evs.iter() {
        wind += dw;
        let inside = if evenodd { wind % 2 != 0 } else { wind != 0 };
        if inside && !open {
            span = ex;
            open = true;
        } else if !inside && open {
            let px0 = ((span - 0.5).ceil() as i32).max(0);
            let px1 = ((ex - 0.5).ceil() as i32).min(w);
            if px0 < px1 {
                f(py, px0, px1);
            }
            open = false;
        }
    }
}

#[inline]
fn band_end_for_y_limit(py: i32, py1: i32, y_lim: f64) -> i32 {
    let mut end = ((y_lim - 0.5).ceil() as i32).saturating_sub(1).min(py1);
    while end >= py && (end as f64 + 0.5) >= y_lim {
        end -= 1;
    }
    end.max(py)
}

#[inline]
fn emit_two_edge_band(
    e0: ScanEdge,
    e1: ScanEdge,
    py: i32,
    band_end: i32,
    w: i32,
    f: &mut impl FnMut(i32, i32, i32),
) {
    if e0.dx_per_y == 0.0 && e1.dx_per_y == 0.0 {
        let (lo, hi) = if e0.x1 <= e1.x1 {
            (e0.x1, e1.x1)
        } else {
            (e1.x1, e0.x1)
        };
        let px0 = ((lo - 0.5).ceil() as i32).max(0);
        let px1 = ((hi - 0.5).ceil() as i32).min(w);
        if px0 < px1 {
            for r in py..=band_end {
                f(r, px0, px1);
            }
        }
    } else {
        for r in py..=band_end {
            let ry = r as f64 + 0.5;
            let x0 = e0.x1 + (ry - e0.y1) * e0.dx_per_y;
            let x1 = e1.x1 + (ry - e1.y1) * e1.dx_per_y;
            let (lo, hi) = if x0 <= x1 { (x0, x1) } else { (x1, x0) };
            let px0 = ((lo - 0.5).ceil() as i32).max(0);
            let px1 = ((hi - 0.5).ceil() as i32).min(w);
            if px0 < px1 {
                f(r, px0, px1);
            }
        }
    }
}

/// Zero-TLS stack-buffered event-band scanline rasterizer for `<= 32` edges
/// (triangles, diamonds, rotated rects, rounded bars, small pie slices).
#[allow(clippy::too_many_arguments)]
fn run_scan_edges_stack(
    edges: &mut [ScanEdge],
    ylo: f64,
    yhi: f64,
    evenodd: bool,
    w: i32,
    h: i32,
    cy0: i32,
    cy1: i32,
    mut f: impl FnMut(i32, i32, i32),
) {
    if edges.is_empty() || !ylo.is_finite() || !yhi.is_finite() {
        return;
    }
    let py0 = (ylo.floor() as i32).max(0).max(cy0);
    let py1 = (yhi.ceil() as i32).min(h - 1).min(cy1 - 1);
    if py0 > py1 {
        return;
    }
    sort_edges_by_ymin(edges);
    let mut active = [ScanEdge::ZERO; 32];
    let mut active_len = 0usize;
    let mut evs = [(0.0f64, 0i32); 32];
    let mut next_edge = 0usize;
    let mut py = py0;
    while py <= py1 {
        let yc = py as f64 + 0.5;
        let mut keep = 0usize;
        for i in 0..active_len {
            if yc < active[i].y_max {
                active[keep] = active[i];
                keep += 1;
            }
        }
        active_len = keep;
        while next_edge < edges.len() && edges[next_edge].y_min <= yc {
            let e = edges[next_edge];
            next_edge += 1;
            if yc < e.y_max {
                active[active_len] = e;
                active_len += 1;
            }
        }
        if active_len == 0 {
            if next_edge >= edges.len() {
                break;
            }
            py = ((edges[next_edge].y_min - 0.5).ceil() as i32).max(py + 1);
            continue;
        }
        let mut y_lim = if next_edge < edges.len() {
            edges[next_edge].y_min
        } else {
            f64::INFINITY
        };
        for e in &active[..active_len] {
            if e.y_max < y_lim {
                y_lim = e.y_max;
            }
        }
        let band_end = if y_lim.is_finite() {
            band_end_for_y_limit(py, py1, y_lim)
        } else {
            py1
        };
        if active_len == 2 && active[0].dir + active[1].dir == 0 {
            emit_two_edge_band(active[0], active[1], py, band_end, w, &mut f);
        } else {
            for r in py..=band_end {
                let ry = r as f64 + 0.5;
                for (dst, e) in evs[..active_len].iter_mut().zip(&active[..active_len]) {
                    *dst = (e.x1 + (ry - e.y1) * e.dx_per_y, e.dir);
                }
                emit_row_evs(&mut evs[..active_len], r, evenodd, w, &mut f);
            }
        }
        py = band_end + 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn run_scan_edges(
    scratch: &mut ScanScratch,
    ylo: f64,
    yhi: f64,
    evenodd: bool,
    w: i32,
    h: i32,
    clip_y: Option<(i32, i32)>,
    mut f: impl FnMut(i32, i32, i32),
) {
    if scratch.edges.is_empty() || !ylo.is_finite() || !yhi.is_finite() {
        return;
    }
    let (cy0, cy1) = clip_y.unwrap_or((0, h));
    if cy0 >= cy1 {
        return;
    }
    let py0 = (ylo.floor() as i32).max(0).max(cy0);
    let py1 = (yhi.ceil() as i32).min(h - 1).min(cy1 - 1);
    if py0 > py1 {
        return;
    }
    sort_edges_by_ymin(&mut scratch.edges);
    scratch.active.clear();
    let mut next_edge = 0usize;
    let mut py = py0;
    while py <= py1 {
        let yc = py as f64 + 0.5;
        while next_edge < scratch.edges.len() && scratch.edges[next_edge].y_min <= yc {
            let e = scratch.edges[next_edge];
            next_edge += 1;
            if yc < e.y_max {
                scratch.active.push(e);
            }
        }
        scratch.active.retain(|e| yc < e.y_max);
        if scratch.active.is_empty() {
            if next_edge >= scratch.edges.len() {
                break;
            }
            py = ((scratch.edges[next_edge].y_min - 0.5).ceil() as i32).max(py + 1);
            continue;
        }
        let mut y_lim = if next_edge < scratch.edges.len() {
            scratch.edges[next_edge].y_min
        } else {
            f64::INFINITY
        };
        for e in &scratch.active {
            if e.y_max < y_lim {
                y_lim = e.y_max;
            }
        }
        let band_end = if y_lim.is_finite() {
            band_end_for_y_limit(py, py1, y_lim)
        } else {
            py1
        };
        if scratch.active.len() == 2 && scratch.active[0].dir + scratch.active[1].dir == 0 {
            emit_two_edge_band(
                scratch.active[0],
                scratch.active[1],
                py,
                band_end,
                w,
                &mut f,
            );
        } else {
            for r in py..=band_end {
                let ry = r as f64 + 0.5;
                scratch.evs.clear();
                for e in &scratch.active {
                    scratch.evs.push((e.x1 + (ry - e.y1) * e.dx_per_y, e.dir));
                }
                emit_row_evs(&mut scratch.evs, r, evenodd, w, &mut f);
            }
        }
        py = band_end + 1;
    }
}

#[inline]
fn return_scan_scratch(scratch: ScanScratch) {
    if scratch.edges.capacity() <= 4096
        && scratch.active.capacity() <= 4096
        && scratch.evs.capacity() <= 4096
    {
        SCAN_SCRATCH.with(|c| c.set(scratch));
    }
}

pub(crate) fn each_span(
    polys: &[Vec<[f64; 2]>],
    evenodd: bool,
    w: i32,
    h: i32,
    f: impl FnMut(i32, i32, i32),
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let mut scratch = SCAN_SCRATCH.with(Cell::take);
    scratch.edges.clear();
    let mut ylo = f64::INFINITY;
    let mut yhi = f64::NEG_INFINITY;
    let max_yc = (h - 1) as f64 + 0.5;
    for pts in polys {
        if pts.len() < 2 {
            continue;
        }
        let mut p = pts[0];
        for &pt in &pts[1..] {
            if let Some(e) =
                make_scan_edge(&mut ylo, &mut yhi, 0.5, max_yc, p[0], p[1], pt[0], pt[1])
            {
                scratch.edges.push(e);
            }
            p = pt;
        }
        if let Some(e) = make_scan_edge(
            &mut ylo, &mut yhi, 0.5, max_yc, p[0], p[1], pts[0][0], pts[0][1],
        ) {
            scratch.edges.push(e);
        }
    }
    run_scan_edges(&mut scratch, ylo, yhi, evenodd, w, h, None, f);
    return_scan_scratch(scratch);
}

/// Zero-allocation scanline rasterizer transforming `SubPath` vertices on the fly
/// with optional vertical clip band `clip_y = Some((y0, y1))`. Uses a zero-TLS
/// stack edge buffer when total vertices `<= 32`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn each_span_subs(
    subs: &[SubPath],
    m: [f64; 6],
    evenodd: bool,
    w: i32,
    h: i32,
    clip_y: Option<(i32, i32)>,
    f: impl FnMut(i32, i32, i32),
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let (cy0, cy1) = match clip_y {
        Some((y0, y1)) if y0 < y1 => (y0.max(0), y1.min(h)),
        Some(_) => return,
        None => (0, h),
    };
    if cy0 >= cy1 {
        return;
    }
    let mut max_edges = 0usize;
    for s in subs {
        if s.pts.len() >= 2 {
            max_edges = max_edges.saturating_add(s.pts.len());
        }
    }
    if max_edges == 0 {
        return;
    }
    let mut ylo = f64::INFINITY;
    let mut yhi = f64::NEG_INFINITY;
    let min_yc = cy0 as f64 + 0.5;
    let max_yc = (cy1 - 1) as f64 + 0.5;
    let axis_aligned = m[1] == 0.0 && m[2] == 0.0;
    let xform = |pt: [f64; 2]| -> [f64; 2] {
        if axis_aligned {
            [m[0] * pt[0] + m[4], m[3] * pt[1] + m[5]]
        } else {
            tp_pt(m, pt[0], pt[1])
        }
    };
    if max_edges <= 32 {
        let mut stack_edges = [ScanEdge::ZERO; 32];
        let mut n_edges = 0usize;
        for s in subs {
            if s.pts.len() < 2 {
                continue;
            }
            let first = xform(s.pts[0]);
            let mut p = first;
            for &raw in &s.pts[1..] {
                let pt = xform(raw);
                if let Some(e) =
                    make_scan_edge(&mut ylo, &mut yhi, min_yc, max_yc, p[0], p[1], pt[0], pt[1])
                {
                    stack_edges[n_edges] = e;
                    n_edges += 1;
                }
                p = pt;
            }
            if let Some(e) = make_scan_edge(
                &mut ylo, &mut yhi, min_yc, max_yc, p[0], p[1], first[0], first[1],
            ) {
                stack_edges[n_edges] = e;
                n_edges += 1;
            }
        }
        run_scan_edges_stack(
            &mut stack_edges[..n_edges],
            ylo,
            yhi,
            evenodd,
            w,
            h,
            cy0,
            cy1,
            f,
        );
        return;
    }
    let mut scratch = SCAN_SCRATCH.with(Cell::take);
    scratch.edges.clear();
    for s in subs {
        if s.pts.len() < 2 {
            continue;
        }
        let first = xform(s.pts[0]);
        let mut p = first;
        for &raw in &s.pts[1..] {
            let pt = xform(raw);
            if let Some(e) =
                make_scan_edge(&mut ylo, &mut yhi, min_yc, max_yc, p[0], p[1], pt[0], pt[1])
            {
                scratch.edges.push(e);
            }
            p = pt;
        }
        if let Some(e) = make_scan_edge(
            &mut ylo, &mut yhi, min_yc, max_yc, p[0], p[1], first[0], first[1],
        ) {
            scratch.edges.push(e);
        }
    }
    run_scan_edges(&mut scratch, ylo, yhi, evenodd, w, h, Some((cy0, cy1)), f);
    return_scan_scratch(scratch);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask_from_each_span(
        subs: &[SubPath],
        m: [f64; 6],
        evenodd: bool,
        w: i32,
        h: i32,
    ) -> Vec<u8> {
        let polys: Vec<Vec<[f64; 2]>> = subs
            .iter()
            .filter(|s| s.pts.len() >= 2)
            .map(|s| s.pts.iter().map(|p| tp_pt(m, p[0], p[1])).collect())
            .collect();
        let mut mask = vec![0u8; (w as usize) * (h as usize)];
        each_span(&polys, evenodd, w, h, |py, px0, px1| {
            let row = (py as usize) * (w as usize);
            for px in px0..px1 {
                mask[row + (px as usize)] = 1;
            }
        });
        mask
    }

    fn clip_to_mask(clip: &C2dClip, w: i32, h: i32) -> Vec<u8> {
        let len = (w as usize) * (h as usize);
        match clip {
            C2dClip::None => vec![1u8; len],
            C2dClip::Rect { x0, y0, x1, y1 } => {
                let mut m = vec![0u8; len];
                if x0 < x1 && y0 < y1 {
                    for py in (*y0).max(0)..(*y1).min(h) {
                        let row = (py as usize) * (w as usize);
                        for px in (*x0).max(0)..(*x1).min(w) {
                            m[row + (px as usize)] = 1;
                        }
                    }
                }
                m
            }
            C2dClip::Mask(v) => v.as_ref().clone(),
        }
    }

    fn rect_sub(x: f64, y: f64, rw: f64, rh: f64) -> SubPath {
        SubPath {
            pts: vec![[x, y], [x + rw, y], [x + rw, y + rh], [x, y + rh]],
            closed: true,
        }
    }

    #[test]
    fn detect_clip_rect_matches_each_span_bit_for_bit() {
        let (w, h) = (32, 24);
        let mats: [[f64; 6]; 6] = [
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],      // identity
            [2.0, 0.0, 0.0, 2.0, -3.5, 1.25],    // scale + fractional translate
            [-1.5, 0.0, 0.0, -0.75, 25.0, 20.0], // negative scale (flip)
            [0.0, 1.0, -1.0, 0.0, 28.0, 2.0],    // 90 deg rotation
            [0.0, -2.0, 1.5, 0.0, 4.5, 22.5],    // 270 deg rotation + scale
            [1.0, 0.0, 0.0, 1.0, 0.5, 0.5],      // half-pixel shift
        ];
        let rects = [
            (0.0, 0.0, 32.0, 24.0),
            (3.0, 4.0, 15.0, 10.0),
            (3.5, 4.5, 10.0, 8.0),
            (3.5 - 1e-12, 4.5 + 1e-12, 10.0 + 2e-12, 8.0 - 2e-12),
            (3.4999999, 4.5000001, 0.5000002, 0.4999998),
            (-10.0, -5.0, 20.0, 15.0),
            (20.0, 18.0, 30.0, 20.0),
            (-1e20, -1e20, 2e20, 2e20),
            (10.0, 10.0, -8.0, -6.0),
            (5.0, 5.0, 0.0, 10.0),
            (5.0, 5.0, 10.0, 0.0),
            (0.0, 0.0, 0.5, 24.0),
            (0.0, 0.0, 32.0, 0.5),
            (0.0, 23.5, 32.0, 5.0),
            (0.0, 23.5 + 1e-12, 32.0, 5.0),
            (40.0, 5.0, 10.0, 10.0),
        ];

        for m in mats {
            for &(x, y, rw, rh) in &rects {
                // 4-point CW, 5-point explicit close, and reversed CCW
                let sub4 = rect_sub(x, y, rw, rh);
                let mut sub5 = sub4.clone();
                sub5.pts.push(sub4.pts[0]);
                let mut sub_ccw = sub4.clone();
                sub_ccw.pts.reverse();
                for sub in [&sub4, &sub5, &sub_ccw] {
                    let subs = std::slice::from_ref(sub);
                    let detected = detect_clip_rect(subs, m, w, h)
                        .expect("axis-aligned rect must be detected");
                    let got = clip_to_mask(&detected, w, h);
                    for evenodd in [false, true] {
                        let expected = mask_from_each_span(subs, m, evenodd, w, h);
                        assert_eq!(
                            got, expected,
                            "mismatch m={m:?} rect=({x},{y},{rw},{rh}) evenodd={evenodd} detected={detected:?}"
                        );
                    }
                }
            }
        }

        // Empty path -> empty rect clip
        assert!(detect_clip_rect(&[], mats[0], w, h).unwrap().is_empty());
        // Rotated 45° rect -> None (falls back to mask)
        let rot45 = [0.707, 0.707, -0.707, 0.707, 10.0, 2.0];
        assert!(detect_clip_rect(&[rect_sub(0.0, 0.0, 10.0, 10.0)], rot45, w, h).is_none());
        // Triangle -> None
        let tri = SubPath {
            pts: vec![[2.0, 2.0], [20.0, 4.0], [10.0, 20.0]],
            closed: true,
        };
        assert!(detect_clip_rect(&[tri], mats[0], w, h).is_none());
        // Two subpaths -> None
        assert!(
            detect_clip_rect(
                &[
                    rect_sub(0.0, 0.0, 10.0, 10.0),
                    rect_sub(5.0, 5.0, 10.0, 10.0)
                ],
                mats[0],
                w,
                h
            )
            .is_none()
        );
    }

    #[test]
    fn clip_intersections_match_mask_and_preserve_saved_arc() {
        let (w, h) = (32, 24);
        let id = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        let r1 = [rect_sub(2.0, 3.0, 20.0, 15.0)];
        let r2 = [rect_sub(10.0, 8.0, 18.0, 12.0)];
        let tri = [SubPath {
            pts: vec![[4.0, 2.0], [28.0, 6.0], [12.0, 22.0]],
            closed: true,
        }];
        let dia = [SubPath {
            pts: vec![[16.0, 1.0], [30.0, 12.0], [16.0, 23.0], [2.0, 12.0]],
            closed: true,
        }];

        // None ∩ Rect1 -> Rect
        let c_r1 = intersect_clip_subs(&C2dClip::None, &r1, id, false, w, h);
        assert!(matches!(c_r1, C2dClip::Rect { .. }));
        let m_r1 = mask_from_each_span(&r1, id, false, w, h);
        assert_eq!(clip_to_mask(&c_r1, w, h), m_r1);

        // Rect1 ∩ Rect2 -> Rect
        let c_r12 = intersect_clip_subs(&c_r1, &r2, id, false, w, h);
        assert!(matches!(c_r12, C2dClip::Rect { .. }));
        let m_r2 = mask_from_each_span(&r2, id, false, w, h);
        let m_r12: Vec<u8> = m_r1.iter().zip(&m_r2).map(|(a, b)| a & b).collect();
        assert_eq!(clip_to_mask(&c_r12, w, h), m_r12);

        // Rect ∩ Mask (triangle) -> Mask
        let c_r1_tri = intersect_clip_subs(&c_r1, &tri, id, false, w, h);
        assert!(matches!(c_r1_tri, C2dClip::Mask(_)));
        let m_tri = mask_from_each_span(&tri, id, false, w, h);
        let m_r1_tri: Vec<u8> = m_r1.iter().zip(&m_tri).map(|(a, b)| a & b).collect();
        assert_eq!(clip_to_mask(&c_r1_tri, w, h), m_r1_tri);

        // Save clone of Mask, then Mask ∩ Rect2 -> saved Mask must stay unchanged!
        let saved_mask = c_r1_tri.clone();
        let c_mask_r2 = intersect_clip_subs(&c_r1_tri, &r2, id, false, w, h);
        let m_mask_r2: Vec<u8> = m_r1_tri.iter().zip(&m_r2).map(|(a, b)| a & b).collect();
        assert_eq!(clip_to_mask(&c_mask_r2, w, h), m_mask_r2);
        assert_eq!(clip_to_mask(&saved_mask, w, h), m_r1_tri);

        // Mask ∩ Mask (diamond) -> exact bitwise AND
        let c_mask_dia = intersect_clip_subs(&c_r1_tri, &dia, id, false, w, h);
        let m_dia = mask_from_each_span(&dia, id, false, w, h);
        let m_mask_dia: Vec<u8> = m_r1_tri.iter().zip(&m_dia).map(|(a, b)| a & b).collect();
        assert_eq!(clip_to_mask(&c_mask_dia, w, h), m_mask_dia);

        // Mask ∩ Empty -> EMPTY (O(1))
        let c_empty = intersect_clip_subs(&c_r1_tri, &[], id, false, w, h);
        assert!(c_empty.is_empty());
        // Empty ∩ Triangle -> still EMPTY
        assert!(intersect_clip_subs(&c_empty, &tri, id, false, w, h).is_empty());
    }

    #[test]
    fn fill_and_clear_clipped_match_reference_mask_bit_for_bit() {
        let (w, h) = (36, 28);
        let mk_buf = || -> Vec<Cell<u8>> {
            (0..(w * h * 4) as usize)
                .map(|i| Cell::new(((i * 29 + 11) % 256) as u8))
                .collect()
        };
        let snap = |b: &[Cell<u8>]| -> Vec<u8> { b.iter().map(Cell::get).collect() };

        // Circle + rect + triangle subpaths under Rect clip and Mask clip
        let mut circle_pts = Vec::with_capacity(64);
        for i in 0..64 {
            let a = (i as f64) * std::f64::consts::TAU / 64.0;
            circle_pts.push([18.0 + 12.0 * a.cos(), 14.0 + 10.0 * a.sin()]);
        }
        let circle = [SubPath {
            pts: circle_pts,
            closed: true,
        }];
        let rect_p = [rect_sub(3.0, 2.0, 25.0, 20.0)];
        let id = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        let clip_rect = C2dClip::Rect {
            x0: 8,
            y0: 6,
            x1: 26,
            y1: 20,
        };
        let clip_rect_mask = Arc::new(clip_to_mask(&clip_rect, w, h));
        let clip_as_mask = C2dClip::Mask(clip_rect_mask);

        for (rgba, ga) in [([240, 50, 90, 255], 1.0), ([30, 190, 220, 160], 0.65)] {
            let style = BlendStyle::new(rgba, ga);
            for subs in [&circle[..], &rect_p[..]] {
                let fast = mk_buf();
                let ref_b = mk_buf();
                fill_subs_clipped(&fast, &clip_rect, w, h, subs, id, false, rgba, ga, &style);
                fill_subs_clipped(
                    &ref_b,
                    &clip_as_mask,
                    w,
                    h,
                    subs,
                    id,
                    false,
                    rgba,
                    ga,
                    &style,
                );
                assert_eq!(snap(&fast), snap(&ref_b), "fill_subs_clipped mismatch");
            }
            // Device rect fill & clear under Rect clip vs Mask clip
            let fast_r = mk_buf();
            let ref_r = mk_buf();
            fill_rect_device_clipped(&fast_r, &clip_rect, w, h, 2, 2, 32, 24, ga, rgba);
            fill_rect_device_clipped(&ref_r, &clip_as_mask, w, h, 2, 2, 32, 24, ga, rgba);
            assert_eq!(
                snap(&fast_r),
                snap(&ref_r),
                "fill_rect_device_clipped mismatch"
            );
        }

        let fast_c = mk_buf();
        let ref_c = mk_buf();
        clear_rect_device_clipped(&fast_c, &clip_rect, w, h, 0, 0, w, h);
        clear_rect_device_clipped(&ref_c, &clip_as_mask, w, h, 0, 0, w, h);
        assert_eq!(
            snap(&fast_c),
            snap(&ref_c),
            "clear_rect_device_clipped mismatch"
        );

        // Empty clip suppresses all draws completely
        let untouched = mk_buf();
        let expected = snap(&untouched);
        let style = BlendStyle::new([255, 0, 0, 255], 1.0);
        assert!(!fill_subs_clipped(
            &untouched,
            &C2dClip::EMPTY,
            w,
            h,
            &circle,
            id,
            false,
            [255, 0, 0, 255],
            1.0,
            &style
        ));
        assert!(!clear_rect_device_clipped(
            &untouched,
            &C2dClip::EMPTY,
            w,
            h,
            0,
            0,
            w,
            h
        ));
        assert_eq!(snap(&untouched), expected);
    }
}
