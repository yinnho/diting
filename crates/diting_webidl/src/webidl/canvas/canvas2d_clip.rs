//! Native Canvas 2D clip state (`C2dClip`) with O(1) axis-aligned rectangle
//! detection/intersection and zero-allocation span-clamped rasterization.

use std::cell::Cell;
use std::sync::Arc;

use super::canvas2d_raster::{
    BlendStyle, BlendStyleRef, NativeC2dState, c2d_clear_rect_unclipped, c2d_fill_rect_unclipped,
    each_span, each_span_subs, tp_pt,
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
