//! Scanline horizontal-span fast paths for rounded clips, `blit_image`,
//! `fill_rounded_rect`, `fill_corner_rect`, `fill_gradient`, and inner-core
//! skipping for `fill_box_shadow`.
//!
//! Every fast path verifies boundary pixels with the exact IEEE-754 predicate
//! of its per-pixel reference so rendered output is byte-for-byte identical.

use super::canvas::{Canvas, ClipShape, over};
use super::geom::{
    clamp_radii, clamp_radius, gradient_stop_color, sd_rounded_box, shadow_corner_radius,
};
use crate::Rect;
use crate::image::DecodedImage;

/// Compute the exact horizontal pixel span `[lx, rx)` accepted by an
/// axis-aligned rounded rectangle (`ClipShape::Rounded` / `fill_corner_rect`)
/// on row `gy`, intersected with `[clip_x0, clip_x1)`.
///
/// Returns `Some((0, 0))` when the row is completely clipped out, or `None`
/// only in the degenerate overflow case where opposite corner centers cross.
#[allow(clippy::too_many_arguments)]
pub(super) fn rounded_ellipse_row_span(
    bx0: i64,
    by0: i64,
    bx1: i64,
    by1: i64,
    radii: [(f32, f32); 4],
    gy: i64,
    clip_x0: i64,
    clip_x1: i64,
) -> Option<(i64, i64)> {
    if gy < by0 || gy >= by1 {
        return Some((0, 0));
    }
    let mut lx = clip_x0.max(bx0);
    let mut rx = clip_x1.min(bx1);
    if lx >= rx {
        return Some((0, 0));
    }
    let rw = bx1.saturating_sub(bx0);
    let rh = by1.saturating_sub(by0);
    let (rx0, ry0) = clamp_radii(radii[0], rw as f32, rh as f32);
    let (rx1, ry1) = clamp_radii(radii[1], rw as f32, rh as f32);
    let (rx2, ry2) = clamp_radii(radii[2], rw as f32, rh as f32);
    let (rx3, ry3) = clamp_radii(radii[3], rw as f32, rh as f32);
    let (rx0, ry0) = (f64::from(rx0), f64::from(ry0));
    let (rx1, ry1) = (f64::from(rx1), f64::from(ry1));
    let (rx2, ry2) = (f64::from(rx2), f64::from(ry2));
    let (rx3, ry3) = (f64::from(rx3), f64::from(ry3));

    let c0 = (bx0 as f64 + rx0, by0 as f64 + ry0);
    let c1 = (bx1 as f64 - rx1, by0 as f64 + ry1);
    let c2 = (bx1 as f64 - rx2, by1 as f64 - ry2);
    let c3 = (bx0 as f64 + rx3, by1 as f64 - ry3);

    if c0.0 > c1.0 || c3.0 > c2.0 || c0.1 > c3.1 || c1.1 > c2.1 {
        return None;
    }

    let cy = gy as f64 + 0.5;
    // Middle-rows fast path: zero sqrt, zero division.
    if cy >= c0.1.max(c1.1) && cy <= c2.1.min(c3.1) {
        return Some((lx, rx));
    }

    // Left boundary: TL (0) or BL (3).
    let left_corner = if cy < c0.1 {
        (rx0 > 0.0 && ry0 > 0.0).then_some((c0.0, c0.1, rx0, ry0))
    } else if cy > c3.1 {
        (rx3 > 0.0 && ry3 > 0.0).then_some((c3.0, c3.1, rx3, ry3))
    } else {
        None
    };
    if let Some((ccx, ccy, erx, ery)) = left_corner {
        let dy = (cy - ccy) / ery;
        let dy2 = dy * dy;
        let rem = 1.0 - dy2;
        let est_f = if rem < 0.0 {
            (ccx - 0.5).ceil()
        } else {
            (ccx - erx * rem.sqrt() - 0.5).ceil()
        };
        let mut gx = est_f.clamp(lx as f64, rx as f64) as i64;
        let ok = |x: i64| -> bool {
            let cx = x as f64 + 0.5;
            cx >= ccx || {
                let dx = (cx - ccx) / erx;
                dx * dx + dy2 <= 1.0
            }
        };
        while gx > lx && ok(gx - 1) {
            gx -= 1;
        }
        while gx < rx && !ok(gx) {
            gx += 1;
        }
        lx = gx;
        if lx >= rx {
            return Some((0, 0));
        }
    }

    // Right boundary: TR (1) or BR (2).
    let right_corner = if cy < c1.1 {
        (rx1 > 0.0 && ry1 > 0.0).then_some((c1.0, c1.1, rx1, ry1))
    } else if cy > c2.1 {
        (rx2 > 0.0 && ry2 > 0.0).then_some((c2.0, c2.1, rx2, ry2))
    } else {
        None
    };
    if let Some((ccx, ccy, erx, ery)) = right_corner {
        let dy = (cy - ccy) / ery;
        let dy2 = dy * dy;
        let rem = 1.0 - dy2;
        let est_f = if rem < 0.0 {
            (ccx - 0.5).floor() + 1.0
        } else {
            (ccx + erx * rem.sqrt() - 0.5).floor() + 1.0
        };
        let mut end = est_f.clamp(lx as f64, rx as f64) as i64;
        let ok = |x: i64| -> bool {
            let cx = x as f64 + 0.5;
            cx <= ccx || {
                let dx = (cx - ccx) / erx;
                dx * dx + dy2 <= 1.0
            }
        };
        while end < rx && ok(end) {
            end += 1;
        }
        while end > lx && !ok(end - 1) {
            end -= 1;
        }
        rx = end;
        if lx >= rx {
            return Some((0, 0));
        }
    }

    Some((lx, rx))
}

/// Exact horizontal pixel span `[lx, rx)` for a uniform circular rounded
/// rectangle (`fill_rounded_rect`), verified against `dx*dx + dy*dy <= fr*fr`.
#[allow(clippy::too_many_arguments)]
fn rounded_circle_row_span(
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    fr: f64,
    gy: i64,
    clip_x0: i64,
    clip_x1: i64,
) -> Option<(i64, i64)> {
    let mut lx = clip_x0.max(x);
    let mut rx = clip_x1.min(x.saturating_add(w));
    if lx >= rx {
        return Some((0, 0));
    }
    let (fx, fy, fw, fh) = (x as f64, y as f64, w as f64, h as f64);
    let c_left = fx + fr;
    let c_right = fx + fw - fr;
    let c_top = fy + fr;
    let c_bottom = fy + fh - fr;
    if c_left > c_right || c_top > c_bottom {
        return None;
    }

    let cy = gy as f64 + 0.5;
    if cy >= c_top && cy < c_bottom {
        return Some((lx, rx));
    }

    let ccy = if cy < c_top { c_top } else { c_bottom };
    let dy = cy - ccy;
    let dy2 = dy * dy;
    let r2 = fr * fr;
    let rem = r2 - dy2;

    // Left boundary.
    let est_l = if rem < 0.0 {
        (c_left - 0.5).ceil()
    } else {
        (c_left - rem.sqrt() - 0.5).ceil()
    };
    let mut gx = est_l.clamp(lx as f64, rx as f64) as i64;
    let ok_left = |px: i64| -> bool {
        let cx = px as f64 + 0.5;
        cx >= c_left || {
            let dx = cx - c_left;
            dx * dx + dy2 <= r2
        }
    };
    while gx > lx && ok_left(gx - 1) {
        gx -= 1;
    }
    while gx < rx && !ok_left(gx) {
        gx += 1;
    }
    lx = gx;
    if lx >= rx {
        return Some((0, 0));
    }

    // Right boundary.
    let est_r = if rem < 0.0 {
        (c_right - 0.5).floor() + 1.0
    } else {
        (c_right + rem.sqrt() - 0.5).floor() + 1.0
    };
    let mut end = est_r.clamp(lx as f64, rx as f64) as i64;
    let ok_right = |px: i64| -> bool {
        let cx = px as f64 + 0.5;
        cx < c_right || {
            let dx = cx - c_right;
            dx * dx + dy2 <= r2
        }
    };
    while end < rx && ok_right(end) {
        end += 1;
    }
    while end > lx && !ok_right(end - 1) {
        end -= 1;
    }
    rx = end;
    if lx >= rx {
        return Some((0, 0));
    }
    Some((lx, rx))
}

/// Fill a contiguous RGBA8 pixel span `[lx, rx)` on one row with `color`.
#[inline]
pub(super) fn fill_row_span(dst_row: &mut [u8], color: [u8; 4]) {
    if color[3] == 0 {
        return;
    }
    if color[3] == 255 {
        for px in dst_row.as_chunks_mut::<4>().0 {
            *px = color;
        }
    } else {
        for px in dst_row.as_chunks_mut::<4>().0 {
            over(px, color);
        }
    }
}

/// Precomputed parameters shared by `fill_box_shadow_direct` and the
/// `BoxShadow` tile cache rasterizer.
pub(super) struct BoxShadowParams {
    pub ehw: f64,
    pub ehh: f64,
    pub ecx: f64,
    pub ecy: f64,
    pub scx: f64,
    pub scy: f64,
    pub feather: f64,
    pub shw: f64,
    pub shh: f64,
    pub bx0: f64,
    pub by0: f64,
    pub bx1: f64,
    pub by1: f64,
    pub color: [u8; 4],
    pub radii: [(f32, f32); 4],
    pub spread: f64,
    pub inset: bool,
    /// Guaranteed no-op interior rectangle `(sx0, sy0, sx1, sy1)` where
    /// outer shadows are strictly knocked out and inset shadows have alpha 0.
    pub skip: Option<(i64, i64, i64, i64)>,
}

impl BoxShadowParams {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        rect: &Rect,
        color: [u8; 4],
        radii: [(f32, f32); 4],
        dx: f32,
        dy: f32,
        blur: f32,
        spread: f32,
        inset: bool,
    ) -> Option<Self> {
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.width.is_finite()
            || !rect.height.is_finite()
            || !dx.is_finite()
            || !dy.is_finite()
            || !blur.is_finite()
            || !spread.is_finite()
            || rect.width <= 0.0
            || rect.height <= 0.0
            || color[3] == 0
        {
            return None;
        }
        let ehw = rect.width as f64 / 2.0;
        let ehh = rect.height as f64 / 2.0;
        let (ecx, ecy) = (rect.x as f64 + ehw, rect.y as f64 + ehh);
        let (scx, scy) = (ecx + dx as f64, ecy + dy as f64);
        let feather = blur.max(0.0) as f64;
        let spread_f = spread as f64;
        let (shw, shh) = if inset {
            ((ehw - spread_f).max(0.0), (ehh - spread_f).max(0.0))
        } else {
            (ehw + spread_f, ehh + spread_f)
        };
        if !inset && (shw <= 0.0 || shh <= 0.0) {
            return None;
        }
        let (bx0, by0, bx1, by1) = if inset {
            (ecx - ehw, ecy - ehh, ecx + ehw, ecy + ehh)
        } else {
            let pad = feather + 1.0;
            (
                scx - shw - pad,
                scy - shh - pad,
                scx + shw + pad,
                scy + shh + pad,
            )
        };

        // Upper bound on per-quadrant circular SDF radius used by
        // `shadow_corner_radius`.
        let max_raw_r = radii
            .iter()
            .map(|&(rx, ry)| {
                let m = (f64::from(rx) + f64::from(ry)) / 2.0;
                if m.is_finite() { m.max(0.0) } else { 0.0 }
            })
            .fold(0.0f64, f64::max);

        // Compute guaranteed skip core:
        // - Outer shadow: for |qy| <= ehh - max_er - 1 and |qx| <= ehw - 1,
        //   sd_rounded_box(qx, qy, ehw - er, ehh - er, er) <= -1.0 < 0.0
        //   (strictly inside element -> knocked out).
        // - Inset shadow: for |py| <= shh - feather - max_sr - 1 and
        //   |px| <= shw - feather - 1, d <= -feather - 1.0 (alpha == 0.0).
        let skip = if !inset {
            let max_er = max_raw_r.min(ehw.min(ehh));
            let hx = ehw - 1.0;
            let hy = ehh - max_er - 1.0;
            if hx > 0.0 && hy > 0.0 {
                let sx0 = (ecx - hx).ceil() as i64;
                let sx1 = (ecx + hx).floor() as i64;
                let sy0 = (ecy - hy).ceil() as i64;
                let sy1 = (ecy + hy).floor() as i64;
                (sx0 < sx1 && sy0 < sy1).then_some((sx0, sy0, sx1, sy1))
            } else {
                None
            }
        } else {
            let max_sr = (max_raw_r - spread_f).clamp(0.0, shw.min(shh).max(0.0));
            let hx = shw - feather - 1.0;
            let hy = shh - feather - max_sr - 1.0;
            if hx > 0.0 && hy > 0.0 {
                let sx0 = (scx - hx).ceil() as i64;
                let sx1 = (scx + hx).floor() as i64;
                let sy0 = (scy - hy).ceil() as i64;
                let sy1 = (scy + hy).floor() as i64;
                (sx0 < sx1 && sy0 < sy1).then_some((sx0, sy0, sx1, sy1))
            } else {
                None
            }
        };

        Some(Self {
            ehw,
            ehh,
            ecx,
            ecy,
            scx,
            scy,
            feather,
            shw,
            shh,
            bx0,
            by0,
            bx1,
            by1,
            color,
            radii,
            spread: spread_f,
            inset,
            skip,
        })
    }

    /// Evaluate the straight-alpha shadow pixel at integer canvas pixel
    /// `(gx, gy)`, returning `None` when knocked out or alpha == 0.
    #[inline]
    pub(super) fn eval_pixel(&self, gx: i64, gy: i64) -> Option<[u8; 4]> {
        let (cx, cy) = (gx as f64 + 0.5, gy as f64 + 0.5);
        let (qx, qy) = (cx - self.ecx, cy - self.ecy);
        let er = shadow_corner_radius(self.radii, qx, qy).min(self.ehw.min(self.ehh));
        let outside = sd_rounded_box(qx, qy, self.ehw - er, self.ehh - er, er) >= 0.0;
        if outside == self.inset {
            return None;
        }
        let (px, py) = (cx - self.scx, cy - self.scy);
        let sr = (shadow_corner_radius(self.radii, px, py)
            + if self.inset {
                -self.spread
            } else {
                self.spread
            })
        .clamp(0.0, self.shw.min(self.shh).max(0.0));
        let d = sd_rounded_box(px, py, self.shw - sr, self.shh - sr, sr);
        let a = if self.feather > 0.0 {
            if self.inset {
                (1.0 + d / self.feather).clamp(0.0, 1.0)
            } else {
                (1.0 - d / self.feather).clamp(0.0, 1.0)
            }
        } else if self.inset == (d >= 0.0) {
            1.0
        } else {
            0.0
        };
        if a <= 0.0 {
            return None;
        }
        let mut src = self.color;
        src[3] = ((self.color[3] as f64 * a).round() as i64).clamp(0, 255) as u8;
        (src[3] != 0).then_some(src)
    }
}

impl Canvas {
    /// Scanline fast path for `blit_image` when no `Affine` clip is active
    /// (supports no clip, plain rect clips, and arbitrarily nested `ClipRounded`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn blit_image_span_path(
        &mut self,
        image: &DecodedImage,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        x0: i64,
        y0: i64,
        x1: i64,
        y1: i64,
        alpha_lut: &Option<[u8; 256]>,
    ) {
        let src = &image.rgba;
        let sw_usize = image.width as usize;
        let (sw, sh) = (image.width as i64, image.height as i64);
        let src_stride = sw_usize * 4;
        let has_rounded = self.has_non_rect_clip();

        // 1:1 unscaled fast path (with or without ClipRounded).
        if w == sw && h == sh {
            for ty in y0..y1 {
                let (rx0, rx1) = if has_rounded {
                    let Some(span) = self.row_clip_span(ty, x0, x1) else {
                        return;
                    };
                    span
                } else {
                    (x0, x1)
                };
                if rx0 >= rx1 {
                    continue;
                }
                let gy = (ty - y) as usize;
                let gx0 = (rx0 - x) as usize;
                let gx1 = (rx1 - x) as usize;
                let src_row = &src[gy * src_stride + gx0 * 4..gy * src_stride + gx1 * 4];
                let row_base = self.row_byte_offset(ty);
                let dst_row =
                    &mut self.data[row_base + rx0 as usize * 4..row_base + rx1 as usize * 4];
                match alpha_lut {
                    None => {
                        if src_row.as_chunks::<4>().0.iter().all(|px| px[3] == 255) {
                            dst_row.copy_from_slice(src_row);
                        } else {
                            for (dst, &s) in dst_row
                                .as_chunks_mut::<4>()
                                .0
                                .iter_mut()
                                .zip(src_row.as_chunks::<4>().0)
                            {
                                if s[3] == 255 {
                                    *dst = s;
                                } else if s[3] != 0 {
                                    over(dst, s);
                                }
                            }
                        }
                    }
                    Some(lut) => {
                        for (dst, &s) in dst_row
                            .as_chunks_mut::<4>()
                            .0
                            .iter_mut()
                            .zip(src_row.as_chunks::<4>().0)
                        {
                            let a = lut[s[3] as usize];
                            if a == 255 {
                                *dst = [s[0], s[1], s[2], 255];
                            } else if a != 0 {
                                over(dst, [s[0], s[1], s[2], a]);
                            }
                        }
                    }
                }
            }
            return;
        }

        // Scaled nearest-neighbor path with horizontal LUT, per-row span clip,
        // source-row opacity detection, and opaque-row `copy_within` reuse.
        let ux0 = x0 as usize;
        let ux1 = x1 as usize;
        let mut sx_lut = Vec::with_capacity(ux1 - ux0);
        let sw_f = sw as f64;
        let w_f = w as f64;
        for tx in x0..x1 {
            let gx = tx - x;
            let sx = (((gx as f64 + 0.5) * sw_f / w_f) as i64).clamp(0, sw - 1) as usize;
            sx_lut.push(sx);
        }
        let sh_f = sh as f64;
        let h_f = h as f64;

        let mut prev_sy: Option<i64> = None;
        let mut prev_src_opaque = false;
        // Cached previous opaque row `(prev_rx0, prev_rx1, prev_byte_start)` in `self.data`.
        let mut prev_opaque_span: Option<(i64, i64, usize)> = None;

        for ty in y0..y1 {
            let (rx0, rx1) = if has_rounded {
                let Some(span) = self.row_clip_span(ty, x0, x1) else {
                    return;
                };
                span
            } else {
                (x0, x1)
            };
            if rx0 >= rx1 {
                continue;
            }
            let gy = ty - y;
            let sy = (((gy as f64 + 0.5) * sh_f / h_f) as i64).clamp(0, sh - 1);
            let row_base = self.row_byte_offset(ty);
            let cur_start = row_base + rx0 as usize * 4;
            let cur_end = row_base + rx1 as usize * 4;

            if prev_sy == Some(sy)
                && let Some((prx0, prx1, pstart)) = prev_opaque_span
                && prx0 <= rx0
                && rx1 <= prx1
            {
                let ps = pstart + (rx0 - prx0) as usize * 4;
                let pe = ps + (rx1 - rx0) as usize * 4;
                self.data.copy_within(ps..pe, cur_start);
                continue;
            }

            let src_base = sy as usize * src_stride;
            let src_pixels = src[src_base..src_base + src_stride].as_chunks::<4>().0;
            if prev_sy != Some(sy) {
                prev_src_opaque = alpha_lut.is_none() && src_pixels.iter().all(|px| px[3] == 255);
                prev_opaque_span = None;
                prev_sy = Some(sy);
            }

            let off = (rx0 - x0) as usize;
            let end = (rx1 - x0) as usize;
            let dst_pixels = self.data[cur_start..cur_end].as_chunks_mut::<4>().0;
            let row_all_opaque = if prev_src_opaque {
                for (dst, &sx) in dst_pixels.iter_mut().zip(&sx_lut[off..end]) {
                    *dst = src_pixels[sx];
                }
                true
            } else {
                let mut all_op = true;
                match alpha_lut {
                    None => {
                        for (dst, &sx) in dst_pixels.iter_mut().zip(&sx_lut[off..end]) {
                            let s = src_pixels[sx];
                            if s[3] == 255 {
                                *dst = s;
                            } else {
                                all_op = false;
                                if s[3] != 0 {
                                    over(dst, s);
                                }
                            }
                        }
                    }
                    Some(lut) => {
                        for (dst, &sx) in dst_pixels.iter_mut().zip(&sx_lut[off..end]) {
                            let s = src_pixels[sx];
                            let a = lut[s[3] as usize];
                            if a == 255 {
                                *dst = [s[0], s[1], s[2], 255];
                            } else {
                                all_op = false;
                                if a != 0 {
                                    over(dst, [s[0], s[1], s[2], a]);
                                }
                            }
                        }
                    }
                }
                all_op
            };

            if row_all_opaque {
                let replace =
                    prev_opaque_span.is_none_or(|(prx0, prx1, _)| (rx1 - rx0) >= (prx1 - prx0));
                if replace {
                    prev_opaque_span = Some((rx0, rx1, cur_start));
                }
            }
        }
    }

    /// Scanline fast path for `fill_corner_rect`.
    pub(super) fn fill_corner_rect_fast(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radii: [(f32, f32); 4],
        color: [u8; 4],
    ) {
        if w <= 0 || h <= 0 || color[3] == 0 {
            return;
        }
        let uniform = |r: (f32, f32)| r.0 == radii[0].0 && r.1 == radii[0].1;
        let degenerate = |r: (f32, f32)| r.0 <= 0.0 || r.1 <= 0.0;
        if radii.iter().all(|&r| degenerate(r)) {
            self.fill_rect(x, y, w, h, color);
            return;
        }
        if radii.iter().all(|&r| uniform(r)) && !degenerate(radii[0]) {
            self.fill_rounded_rect(x, y, w, h, radii[0].0, color);
            return;
        }
        let (ax0, ay0, ax1, ay1) = self.pixel_allowed();
        let y0 = y.max(0).max(ay0);
        let y1 = y.saturating_add(h).min(self.height as i64).min(ay1);
        let x0 = x.max(0).max(ax0);
        let x1 = x.saturating_add(w).min(self.width as i64).min(ax1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let bx1 = x.saturating_add(w);
        let by1 = y.saturating_add(h);
        for gy in y0..y1 {
            if let Some((lx, rx)) = rounded_ellipse_row_span(x, y, bx1, by1, radii, gy, x0, x1) {
                if lx < rx {
                    let base = self.row_byte_offset(gy);
                    fill_row_span(
                        &mut self.data[base + lx as usize * 4..base + rx as usize * 4],
                        color,
                    );
                }
            } else {
                // Degenerate fallback for extreme overflow widths.
                let shape = ClipShape::Rounded {
                    x0: x,
                    y0: y,
                    x1: bx1,
                    y1: by1,
                    radii,
                };
                let base = self.row_byte_offset(gy);
                let cy = gy as f64 + 0.5;
                for gx in x0..x1 {
                    if shape.accepts(gx as f64 + 0.5, cy) {
                        let i = base + gx as usize * 4;
                        over(&mut self.data[i..i + 4], color);
                    }
                }
            }
        }
    }

    /// Scanline fast path for `fill_rounded_rect`.
    pub(super) fn fill_rounded_rect_fast(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radius: f32,
        color: [u8; 4],
    ) {
        if w <= 0 || h <= 0 || color[3] == 0 {
            return;
        }
        let r = clamp_radius(radius, (w.min(h) as f32) / 2.0);
        if r <= 0.0 {
            self.fill_rect(x, y, w, h, color);
            return;
        }
        let (ax0, ay0, ax1, ay1) = self.pixel_allowed();
        let y0 = y.max(0).max(ay0);
        let y1 = y.saturating_add(h).min(self.height as i64).min(ay1);
        let x0 = x.max(0).max(ax0);
        let x1 = x.saturating_add(w).min(self.width as i64).min(ax1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let fr = r as f64;
        for gy in y0..y1 {
            if let Some((lx, rx)) = rounded_circle_row_span(x, y, w, h, fr, gy, x0, x1) {
                if lx < rx {
                    let base = self.row_byte_offset(gy);
                    fill_row_span(
                        &mut self.data[base + lx as usize * 4..base + rx as usize * 4],
                        color,
                    );
                }
            } else {
                let (fx, fy, fw, fh) = (x as f64, y as f64, w as f64, h as f64);
                let base = self.row_byte_offset(gy);
                let cy = gy as f64 + 0.5;
                let (y_top, y_bottom) = (cy < fy + fr, cy >= fy + fh - fr);
                for gx in x0..x1 {
                    let cx = gx as f64 + 0.5;
                    let (x_left, x_right) = (cx < fx + fr, cx >= fx + fw - fr);
                    let corner = if x_left && y_top {
                        Some((fx + fr, fy + fr))
                    } else if x_right && y_top {
                        Some((fx + fw - fr, fy + fr))
                    } else if x_right && y_bottom {
                        Some((fx + fw - fr, fy + fh - fr))
                    } else if x_left && y_bottom {
                        Some((fx + fr, fy + fh - fr))
                    } else {
                        None
                    };
                    let inside = match corner {
                        Some((ccx, ccy)) => {
                            let (dx, dy) = (cx - ccx, cy - ccy);
                            dx * dx + dy * dy <= fr * fr
                        }
                        None => true,
                    };
                    if inside {
                        let i = base + gx as usize * 4;
                        over(&mut self.data[i..i + 4], color);
                    }
                }
            }
        }
    }

    /// Scanline fast path for `fill_gradient` (uses `rounded_ellipse_row_span`
    /// and collapses pure-vertical / constant-t rows to one stop lookup per row).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_gradient_fast(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        stops: &[(f32, [u8; 4])],
        css_deg: f32,
        radii: [(f32, f32); 4],
    ) {
        if w <= 0 || h <= 0 || stops.len() < 2 {
            return;
        }
        let (ax0, ay0, ax1, ay1) = self.pixel_allowed();
        let y0 = y.max(0).max(ay0);
        let y1 = y.saturating_add(h).min(self.height as i64).min(ay1);
        let x0 = x.max(0).max(ax0);
        let x1 = x.saturating_add(w).min(self.width as i64).min(ax1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let rad = css_deg.to_radians() as f64;
        let (dux, duy) = (rad.sin(), -rad.cos());
        let len = (w as f64 * dux.abs() + h as f64 * duy.abs()).max(1.0);
        let (ccx, ccy) = (x as f64 + w as f64 / 2.0, y as f64 + h as f64 / 2.0);
        let col_a = dux / len;
        let rounded = radii.iter().any(|r| r.0 > 0.0 && r.1 > 0.0);
        let bx1 = x.saturating_add(w);
        let by1 = y.saturating_add(h);

        for gy in y0..y1 {
            let row_base = (gy as f64 + 0.5 - ccy) * duy / len + 0.5;
            let span = if rounded {
                rounded_ellipse_row_span(x, y, bx1, by1, radii, gy, x0, x1)
            } else {
                Some((x0, x1))
            };
            let base = self.row_byte_offset(gy);
            if let Some((lx, rx)) = span {
                if lx >= rx {
                    continue;
                }
                let t_left = ((lx as f64 + 0.5 - ccx) * col_a + row_base).clamp(0.0, 1.0) as f32;
                let t_right =
                    (((rx - 1) as f64 + 0.5 - ccx) * col_a + row_base).clamp(0.0, 1.0) as f32;
                let row_slice = &mut self.data[base + lx as usize * 4..base + rx as usize * 4];
                if t_left == t_right {
                    let color = gradient_stop_color(stops, t_left);
                    fill_row_span(row_slice, color);
                } else {
                    for (idx, dst) in row_slice.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let cx = (lx + idx as i64) as f64 + 0.5;
                        let t = ((cx - ccx) * col_a + row_base).clamp(0.0, 1.0) as f32;
                        let color = gradient_stop_color(stops, t);
                        if color[3] == 255 {
                            *dst = color;
                        } else if color[3] != 0 {
                            over(dst, color);
                        }
                    }
                }
            } else {
                let shape = ClipShape::Rounded {
                    x0: x,
                    y0: y,
                    x1: bx1,
                    y1: by1,
                    radii,
                };
                let cy = gy as f64 + 0.5;
                for gx in x0..x1 {
                    let cx = gx as f64 + 0.5;
                    if !shape.accepts(cx, cy) {
                        continue;
                    }
                    let t = ((cx - ccx) * col_a + row_base).clamp(0.0, 1.0) as f32;
                    let color = gradient_stop_color(stops, t);
                    let i = base + gx as usize * 4;
                    over(&mut self.data[i..i + 4], color);
                }
            }
        }
    }

    /// Direct box-shadow rasterizer with inner-core skipping for both outer
    /// and inset shadows.
    pub(super) fn fill_box_shadow_direct(
        &mut self,
        p: &BoxShadowParams,
        x0: i64,
        y0: i64,
        x1: i64,
        y1: i64,
    ) {
        for gy in y0..y1 {
            let base = self.row_byte_offset(gy);
            if let Some((sx0, sy0, sx1, sy1)) = p.skip
                && gy >= sy0
                && gy < sy1
            {
                let left_end = sx0.min(x1);
                for gx in x0..left_end {
                    if let Some(src) = p.eval_pixel(gx, gy) {
                        let i = base + gx as usize * 4;
                        over(&mut self.data[i..i + 4], src);
                    }
                }
                let right_start = sx1.max(x0);
                for gx in right_start..x1 {
                    if let Some(src) = p.eval_pixel(gx, gy) {
                        let i = base + gx as usize * 4;
                        over(&mut self.data[i..i + 4], src);
                    }
                }
            } else {
                for gx in x0..x1 {
                    if let Some(src) = p.eval_pixel(gx, gy) {
                        let i = base + gx as usize * 4;
                        over(&mut self.data[i..i + 4], src);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern_canvas(w: usize, h: usize) -> Canvas {
        let mut c = Canvas::new_transparent(w, h);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                c.data[i] = (x * 7 + y * 3) as u8;
                c.data[i + 1] = (x * 5 + y * 11) as u8;
                c.data[i + 2] = (x * 13 + y * 2) as u8;
                c.data[i + 3] = if (x + y) % 5 == 0 { 180 } else { 255 };
            }
        }
        c
    }

    fn fill_rounded_rect_ref(
        canvas: &mut Canvas,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radius: f32,
        color: [u8; 4],
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        let r = clamp_radius(radius, (w.min(h) as f32) / 2.0);
        if r <= 0.0 {
            canvas.fill_rect(x, y, w, h, color);
            return;
        }
        let (ax0, ay0, ax1, ay1) = canvas.allowed();
        let (fx, fy, fw, fh, fr) = (x as f64, y as f64, w as f64, h as f64, r as f64);
        for gy in y.max(0).max(ay0)..y.saturating_add(h).min(canvas.height as i64).min(ay1) {
            for gx in x.max(0).max(ax0)..x.saturating_add(w).min(canvas.width as i64).min(ax1) {
                let (cx, cy) = (gx as f64 + 0.5, gy as f64 + 0.5);
                let (x_left, x_right) = (cx < fx + fr, cx >= fx + fw - fr);
                let (y_top, y_bottom) = (cy < fy + fr, cy >= fy + fh - fr);
                let corner = if x_left && y_top {
                    Some((fx + fr, fy + fr))
                } else if x_right && y_top {
                    Some((fx + fw - fr, fy + fr))
                } else if x_right && y_bottom {
                    Some((fx + fw - fr, fy + fh - fr))
                } else if x_left && y_bottom {
                    Some((fx + fr, fy + fh - fr))
                } else {
                    None
                };
                let inside = match corner {
                    Some((ccx, ccy)) => {
                        let (dx, dy) = (cx - ccx, cy - ccy);
                        dx * dx + dy * dy <= fr * fr
                    }
                    None => true,
                };
                if inside {
                    let i = (gy as usize * canvas.width + gx as usize) * 4;
                    over(&mut canvas.data[i..i + 4], color);
                }
            }
        }
    }

    fn fill_corner_rect_ref(
        canvas: &mut Canvas,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radii: [(f32, f32); 4],
        color: [u8; 4],
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        let uniform = |r: (f32, f32)| r.0 == radii[0].0 && r.1 == radii[0].1;
        let degenerate = |r: (f32, f32)| r.0 <= 0.0 || r.1 <= 0.0;
        if radii.iter().all(|&r| degenerate(r)) {
            canvas.fill_rect(x, y, w, h, color);
            return;
        }
        if radii.iter().all(|&r| uniform(r)) && !degenerate(radii[0]) {
            fill_rounded_rect_ref(canvas, x, y, w, h, radii[0].0, color);
            return;
        }
        let (ax0, ay0, ax1, ay1) = canvas.allowed();
        let shape = ClipShape::Rounded {
            x0: x,
            y0: y,
            x1: x.saturating_add(w),
            y1: y.saturating_add(h),
            radii,
        };
        for gy in y.max(0).max(ay0)..y.saturating_add(h).min(canvas.height as i64).min(ay1) {
            for gx in x.max(0).max(ax0)..x.saturating_add(w).min(canvas.width as i64).min(ax1) {
                if shape.accepts(gx as f64 + 0.5, gy as f64 + 0.5) {
                    let i = (gy as usize * canvas.width + gx as usize) * 4;
                    over(&mut canvas.data[i..i + 4], color);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_gradient_ref(
        canvas: &mut Canvas,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        stops: &[(f32, [u8; 4])],
        css_deg: f32,
        radii: [(f32, f32); 4],
    ) {
        if w <= 0 || h <= 0 || stops.len() < 2 {
            return;
        }
        let (ax0, ay0, ax1, ay1) = canvas.allowed();
        let rad = css_deg.to_radians() as f64;
        let (dux, duy) = (rad.sin(), -rad.cos());
        let len = (w as f64 * dux.abs() + h as f64 * duy.abs()).max(1.0);
        let (ccx, ccy) = (x as f64 + w as f64 / 2.0, y as f64 + h as f64 / 2.0);
        let col_a = dux / len;
        let rounded = radii.iter().any(|r| r.0 > 0.0 && r.1 > 0.0);
        let shape = rounded.then_some(ClipShape::Rounded {
            x0: x,
            y0: y,
            x1: x.saturating_add(w),
            y1: y.saturating_add(h),
            radii,
        });
        for gy in y.max(0).max(ay0)..y.saturating_add(h).min(canvas.height as i64).min(ay1) {
            let row_base = (gy as f64 + 0.5 - ccy) * duy / len + 0.5;
            for gx in x.max(0).max(ax0)..x.saturating_add(w).min(canvas.width as i64).min(ax1) {
                let (cx, cy) = (gx as f64 + 0.5, gy as f64 + 0.5);
                if let Some(s) = &shape
                    && !s.accepts(cx, cy)
                {
                    continue;
                }
                let t = ((cx - ccx) * col_a + row_base).clamp(0.0, 1.0) as f32;
                let color = gradient_stop_color(stops, t);
                let i = (gy as usize * canvas.width + gx as usize) * 4;
                over(&mut canvas.data[i..i + 4], color);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_box_shadow_ref(
        canvas: &mut Canvas,
        rect: &Rect,
        color: [u8; 4],
        radii: [(f32, f32); 4],
        dx: f32,
        dy: f32,
        blur: f32,
        spread: f32,
        inset: bool,
    ) {
        let Some(p) = BoxShadowParams::new(rect, color, radii, dx, dy, blur, spread, inset) else {
            return;
        };
        let (ax0, ay0, ax1, ay1) = canvas.allowed();
        let x0 = (p.bx0.floor() as i64).max(ax0).max(0);
        let y0 = (p.by0.floor() as i64).max(ay0).max(0);
        let x1 = (p.bx1.ceil() as i64).min(ax1).min(canvas.width as i64);
        let y1 = (p.by1.ceil() as i64).min(ay1).min(canvas.height as i64);
        for gy in y0..y1 {
            for gx in x0..x1 {
                if let Some(src) = p.eval_pixel(gx, gy) {
                    let i = (gy as usize * canvas.width + gx as usize) * 4;
                    over(&mut canvas.data[i..i + 4], src);
                }
            }
        }
    }

    #[test]
    fn clip_shape_row_span_matches_accepts_every_pixel() {
        let cases = [
            ((10i64, 12i64, 110i64, 92i64), [(18.0f32, 18.0f32); 4]),
            (
                (5, 7, 89, 77),
                [(0.0, 0.0), (24.5, 11.2), (17.0, 31.0), (8.5, 0.0)],
            ),
            ((0, 0, 50, 50), [(50.0, 50.0); 4]), // clamped full circle
            (
                (3, 4, 44, 65),
                [(30.0, 12.0), (15.0, 40.0), (0.0, 10.0), (22.0, 22.0)],
            ),
        ];
        for ((bx0, by0, bx1, by1), radii) in cases {
            let shape = ClipShape::Rounded {
                x0: bx0,
                y0: by0,
                x1: bx1,
                y1: by1,
                radii,
            };
            for gy in (by0 - 2)..(by1 + 2) {
                let (lx, rx) = shape
                    .row_span(gy, bx0 - 3, bx1 + 3)
                    .expect("rounded shape produces exact row span");
                let cy = gy as f64 + 0.5;
                for gx in (bx0 - 3)..(bx1 + 3) {
                    let want = shape.accepts(gx as f64 + 0.5, cy);
                    let got = gx >= lx && gx < rx;
                    assert_eq!(
                        got, want,
                        "mismatch at ({gx}, {gy}) for box=({bx0},{by0},{bx1},{by1}) radii={radii:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn fill_rounded_corner_and_gradient_match_reference_byte_for_byte() {
        // 1. fill_rounded_rect (opaque + translucent, clipped + unclipped, full pill + corner).
        for (color, radius) in [
            ([210, 40, 90, 255], 28.0f32),
            ([30, 180, 220, 140], 17.5),
            ([12, 34, 56, 255], 999.0),
        ] {
            let mut got = pattern_canvas(120, 95);
            let mut want = pattern_canvas(120, 95);
            got.push_clip(6, 5, 112, 88);
            want.push_clip(6, 5, 112, 88);
            got.fill_rounded_rect(-4, 3, 118, 86, radius, color);
            fill_rounded_rect_ref(&mut want, -4, 3, 118, 86, radius, color);
            assert_eq!(
                got.data, want.data,
                "fill_rounded_rect r={radius} c={color:?}"
            );
        }

        // 2. fill_corner_rect (asymmetric elliptical radii, opaque + semi-transparent).
        let asym = [(24.0, 12.0), (8.0, 30.0), (18.5, 18.5), (0.0, 14.0)];
        for color in [[255, 120, 10, 255], [20, 90, 200, 175]] {
            let mut got = pattern_canvas(110, 90);
            let mut want = pattern_canvas(110, 90);
            got.fill_corner_rect(5, 7, 98, 76, asym, color);
            fill_corner_rect_ref(&mut want, 5, 7, 98, 76, asym, color);
            assert_eq!(got.data, want.data, "fill_corner_rect c={color:?}");
        }

        // 3. fill_gradient (vertical 0/180 deg + diagonal 37/135 deg, with & without radii).
        let stops = [
            (0.0f32, [255, 0, 80, 255]),
            (0.45, [40, 200, 120, 180]),
            (1.0, [20, 60, 240, 255]),
        ];
        for deg in [0.0f32, 180.0, 90.0, 37.0, 135.0] {
            for radii in [[(0.0, 0.0); 4], asym] {
                let mut got = pattern_canvas(115, 95);
                let mut want = pattern_canvas(115, 95);
                got.fill_gradient(4, 6, 105, 83, &stops, deg, radii);
                fill_gradient_ref(&mut want, 4, 6, 105, 83, &stops, deg, radii);
                assert_eq!(
                    got.data, want.data,
                    "fill_gradient deg={deg} radii={radii:?}"
                );
            }
        }
    }

    #[test]
    fn blit_image_under_clip_rounded_1to1_and_300x500_to_1032x1832_matches_reference() {
        // Large scaled opaque canvas under ClipRounded (the c300_rounded shape).
        let mut src = vec![0u8; 300 * 500 * 4];
        for y in 0..500usize {
            for x in 0..300usize {
                let i = (y * 300 + x) * 4;
                src[i] = (x.wrapping_mul(13) ^ y) as u8;
                src[i + 1] = (y.wrapping_mul(19) ^ x) as u8;
                src[i + 2] = (x + y * 3) as u8;
                src[i + 3] = 255;
            }
        }
        let img = DecodedImage::new(300, 500, src);
        let mut got = Canvas::new_filled(1032, 1832, [245, 245, 245, 255]);
        let mut want = Canvas::new_filled(1032, 1832, [245, 245, 245, 255]);
        let radii = [(28.0, 28.0); 4];
        got.push_rounded_clip(0, 0, 1032, 1832, radii);
        want.push_rounded_clip(0, 0, 1032, 1832, radii);
        got.blit_image(&img, 0, 0, 1032, 1832, 1.0);
        // Reference per-pixel clipped nearest-neighbor blit.
        for ty in 0..1832i64 {
            let sy = (((ty as f64 + 0.5) * 500.0 / 1832.0) as i64).clamp(0, 499) as usize;
            let cy = ty as f64 + 0.5;
            for tx in 0..1032i64 {
                if !want.clip_accepts(tx as f64 + 0.5, cy) {
                    continue;
                }
                let sx = (((tx as f64 + 0.5) * 300.0 / 1032.0) as i64).clamp(0, 299) as usize;
                let si = (sy * 300 + sx) * 4;
                let di = (ty as usize * 1032 + tx as usize) * 4;
                want.data[di..di + 4].copy_from_slice(&img.rgba[si..si + 4]);
            }
        }
        assert_eq!(
            got.data, want.data,
            "300x500 -> 1032x1832 under ClipRounded"
        );

        // 1:1 blit under ClipRounded (both opaque and semi-transparent).
        let mut tile_rgba = vec![0u8; 64 * 48 * 4];
        for y in 0..48usize {
            for x in 0..64usize {
                let i = (y * 64 + x) * 4;
                tile_rgba[i] = (x * 4) as u8;
                tile_rgba[i + 1] = (y * 5) as u8;
                tile_rgba[i + 2] = 200;
                tile_rgba[i + 3] = if y % 3 == 0 { 255 } else { 180 };
            }
        }
        let tile = DecodedImage::new(64, 48, tile_rgba);
        for alpha in [1.0f32, 0.7] {
            let mut got1 = pattern_canvas(80, 64);
            let mut want1 = pattern_canvas(80, 64);
            let r = [(16.0, 12.0), (14.0, 14.0), (10.0, 18.0), (20.0, 10.0)];
            got1.push_rounded_clip(8, 8, 72, 56, r);
            want1.push_rounded_clip(8, 8, 72, 56, r);
            got1.blit_image(&tile, 8, 8, 64, 48, alpha);
            for ty in 8..56i64 {
                for tx in 8..72i64 {
                    if !want1.clip_accepts(tx as f64 + 0.5, ty as f64 + 0.5) {
                        continue;
                    }
                    let si = ((ty - 8) as usize * 64 + (tx - 8) as usize) * 4;
                    let a = if alpha >= 1.0 {
                        tile.rgba[si + 3]
                    } else {
                        (tile.rgba[si + 3] as f32 * alpha).round() as u8
                    };
                    let di = (ty as usize * 80 + tx as usize) * 4;
                    over(
                        &mut want1.data[di..di + 4],
                        [tile.rgba[si], tile.rgba[si + 1], tile.rgba[si + 2], a],
                    );
                }
            }
            assert_eq!(
                got1.data, want1.data,
                "1:1 blit under ClipRounded alpha={alpha}"
            );
        }
    }

    #[test]
    fn box_shadow_inner_core_skip_matches_reference_byte_for_byte() {
        let rect = Rect {
            x: 40.0,
            y: 40.0,
            width: 400.0,
            height: 400.0,
        };
        let radii = [(28.0, 28.0); 4];
        for inset in [false, true] {
            for (dx, dy, blur, spread) in [
                (0.0f32, 8.0, 24.0, 0.0),
                (12.0, -6.0, 18.0, 6.0),
                (0.0, 0.0, 0.0, 10.0),
            ] {
                let p = BoxShadowParams::new(
                    &rect,
                    [15, 25, 45, 130],
                    radii,
                    dx,
                    dy,
                    blur,
                    spread,
                    inset,
                )
                .unwrap();
                assert!(
                    p.skip.is_some(),
                    "400x400 card should activate inner-core skip (inset={inset}, blur={blur})"
                );
                let mut got = pattern_canvas(480, 480);
                let mut want = pattern_canvas(480, 480);
                let x0 = (p.bx0.floor() as i64).max(0);
                let y0 = (p.by0.floor() as i64).max(0);
                let x1 = (p.bx1.ceil() as i64).min(480);
                let y1 = (p.by1.ceil() as i64).min(480);
                got.fill_box_shadow_direct(&p, x0, y0, x1, y1);
                fill_box_shadow_ref(
                    &mut want,
                    &rect,
                    [15, 25, 45, 130],
                    radii,
                    dx,
                    dy,
                    blur,
                    spread,
                    inset,
                );
                assert_eq!(
                    got.data, want.data,
                    "box_shadow inner-core skip mismatch inset={inset} dx={dx} dy={dy} blur={blur} spread={spread}"
                );
            }
        }
    }
}
