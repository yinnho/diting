//! Canvas 2D pixel blit routines: `putImageData`, `drawImage`, and `fillText`
//! RGBA glyph tiles (`Cell<u8>` and cached `&[u8]`) with `C2dClip` rect clamping.

use std::cell::Cell;

use super::canvas2d_clip::C2dClip;
use crate::webidl::core::v8_helpers::js_round;

#[inline(always)]
fn blend_rgba_onto_cell_u8_exact(dp: &[Cell<u8>; 4], sr: u8, sg: u8, sb: u8, sa: u8) {
    // Exact 8-bit fixed-point source-over identical to `js_round((s*a + d*(255-a))/255.0)`
    // for all `s, d in 0..=255`, `a in 1..=254`.
    let a = u16::from(sa);
    let inv = 255u16 - a;
    let r = u16::from(sr) * a + u16::from(dp[0].get()) * inv + 128;
    let g = u16::from(sg) * a + u16::from(dp[1].get()) * inv + 128;
    let b = u16::from(sb) * a + u16::from(dp[2].get()) * inv + 128;
    let al = a * a + u16::from(dp[3].get()) * inv + 128;
    dp[0].set(((r + (r >> 8)) >> 8) as u8);
    dp[1].set(((g + (g >> 8)) >> 8) as u8);
    dp[2].set(((b + (b >> 8)) >> 8) as u8);
    dp[3].set(((al + (al >> 8)) >> 8) as u8);
}

#[inline]
fn blend_rgba_onto_cell(dp: &[Cell<u8>; 4], sr: u8, sg: u8, sb: u8, sa: u8, ga: f64) {
    if ga >= 1.0 && sa > 0 && sa < 255 {
        blend_rgba_onto_cell_u8_exact(dp, sr, sg, sb, sa);
        return;
    }
    let alpha = if sa == 255 {
        ga
    } else {
        (f64::from(sa) / 255.0) * ga
    };
    let inv = 1.0 - alpha;
    dp[0].set(js_round(f64::from(sr) * alpha + f64::from(dp[0].get()) * inv) as u8);
    dp[1].set(js_round(f64::from(sg) * alpha + f64::from(dp[1].get()) * inv) as u8);
    dp[2].set(js_round(f64::from(sb) * alpha + f64::from(dp[2].get()) * inv) as u8);
    dp[3].set(js_round(f64::from(sa) * alpha + f64::from(dp[3].get()) * inv).min(255.0) as u8);
}

/// Fast row-oriented `putImageData` copy into the canvas backing store.
#[allow(clippy::too_many_arguments)]
pub(crate) fn c2d_put_image_data(
    dst: &[Cell<u8>],
    w: i32,
    h: i32,
    src: &[Cell<u8>],
    iw: i32,
    ih: i32,
    dx: i64,
    dy: i64,
) -> bool {
    if w <= 0 || h <= 0 || iw <= 0 || ih <= 0 {
        return false;
    }
    let iw64 = iw as i64;
    let ih64 = ih as i64;
    let py_lo = dy.saturating_neg().clamp(0, ih64);
    let py_hi = (h as i64).saturating_sub(dy).clamp(0, ih64);
    let px_lo = dx.saturating_neg().clamp(0, iw64);
    let px_hi = (w as i64).saturating_sub(dx).clamp(0, iw64);
    if py_lo >= py_hi || px_lo >= px_hi {
        return false;
    }
    let cols = (px_hi - px_lo) as usize;
    let src_stride = (iw as usize).saturating_mul(4);
    let dst_stride = (w as usize).saturating_mul(4);
    let src_x_off = (px_lo as usize).saturating_mul(4);
    let dst_x_off = ((dx + px_lo) as usize).saturating_mul(4);
    let row_bytes = cols.saturating_mul(4);
    let mut touched = false;
    for py in py_lo..py_hi {
        let s0 = (py as usize)
            .saturating_mul(src_stride)
            .saturating_add(src_x_off);
        let d0 = ((dy + py) as usize)
            .saturating_mul(dst_stride)
            .saturating_add(dst_x_off);
        let s_avail = src.len().saturating_sub(s0);
        let d_avail = dst.len().saturating_sub(d0);
        let n = row_bytes.min(s_avail).min(d_avail) & !3;
        if n == 0 {
            continue;
        }
        for (d, s) in dst[d0..d0 + n].iter().zip(src[s0..s0 + n].iter()) {
            d.set(s.get());
        }
        touched = true;
    }
    touched
}

/// Fast axis-aligned `drawImage` blit with hoisted row bounds, precomputed `sx_lut`,
/// 1:1 unscaled fast path, transparent skip, opaque 4-byte copy, and repeated `sy`
/// row reuse when unclipped or rect-clipped & opaque.
#[allow(clippy::too_many_arguments)]
pub(crate) fn c2d_draw_image_blit(
    dst: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    src: &[Cell<u8>],
    src_w: i32,
    src_h: i32,
    sx: f64,
    sy: f64,
    sw: f64,
    sh: f64,
    cap_dx: f64,
    cap_dy: f64,
    cap_dw: f64,
    cap_dh: f64,
    ga: f64,
) -> bool {
    if src_w <= 0
        || src_h <= 0
        || ga <= 0.0
        || ![sx, sy, sw, sh, cap_dx, cap_dy, cap_dw, cap_dh]
            .iter()
            .all(|v| v.is_finite())
        || cap_dw <= 0.0
        || cap_dh <= 0.0
    {
        return false;
    }
    let Some((cx0, cy0, cx1, cy1)) = clip.rect_bounds(w, h) else {
        return false;
    };
    let fx = sw / cap_dw;
    let fy = sh / cap_dh;
    let dw_lim = (cap_dw.ceil() as i64).clamp(0, i64::MAX);
    let dh_lim = (cap_dh.ceil() as i64).clamp(0, i64::MAX);
    let x0_i64 = js_round(cap_dx) as i64;
    let y0_i64 = js_round(cap_dy) as i64;
    let py_lo = (cy0 as i64).saturating_sub(y0_i64).clamp(0, dh_lim);
    let mut py_hi = (cy1 as i64).saturating_sub(y0_i64).clamp(0, dh_lim);
    while py_hi > py_lo && ((py_hi - 1) as f64) >= cap_dh {
        py_hi -= 1;
    }
    let px_lo = (cx0 as i64).saturating_sub(x0_i64).clamp(0, dw_lim);
    let mut px_hi = (cx1 as i64).saturating_sub(x0_i64).clamp(0, dw_lim);
    while px_hi > px_lo && ((px_hi - 1) as f64) >= cap_dw {
        px_hi -= 1;
    }
    if py_lo >= py_hi || px_lo >= px_hi {
        return false;
    }

    let span_w = (px_hi - px_lo) as usize;
    let mut sx_lut: Vec<i32> = Vec::with_capacity(span_w);
    let mut first_valid: Option<usize> = None;
    let mut last_valid: usize = 0;
    for i in 0..span_w {
        let px = px_lo + i as i64;
        let src_x = (sx + (px as f64) * fx).floor() as i64;
        if src_x >= 0 && src_x < src_w as i64 {
            if first_valid.is_none() {
                first_valid = Some(i);
            }
            last_valid = i;
            sx_lut.push(src_x as i32);
        } else {
            sx_lut.push(-1);
        }
    }
    let Some(first_col) = first_valid else {
        return false;
    };
    let sx_slice = &sx_lut[first_col..=last_valid];
    let col_count = sx_slice.len();
    let dst_x_base = (x0_i64 + px_lo + first_col as i64) as usize;
    let identity_sx0: Option<usize> = if sx_slice[0] >= 0 {
        let s0 = sx_slice[0];
        if sx_slice
            .iter()
            .enumerate()
            .all(|(i, &v)| v == s0 + i as i32)
        {
            Some(s0 as usize)
        } else {
            None
        }
    } else {
        None
    };

    let wu = w as usize;
    let src_stride = (src_w as usize).saturating_mul(4);
    let opaque_ga = ga >= 1.0;
    let clip_mask = clip.mask_slice();
    let mut touched = false;
    let mut prev_src_y: i64 = -1;
    let mut prev_dst_row_start: usize = 0;
    let mut prev_cols: usize = 0;
    let mut prev_row_all_opaque = false;

    for py in py_lo..py_hi {
        let src_y = (sy + (py as f64) * fy).floor() as i64;
        if src_y < 0 || src_y >= src_h as i64 {
            continue;
        }
        let src_row_base = (src_y as usize).saturating_mul(src_stride);
        let src_row_end = src_row_base.saturating_add(src_stride).min(src.len());
        if src_row_base >= src_row_end {
            continue;
        }
        let src_row = &src[src_row_base..src_row_end];
        let dst_y = (y0_i64 + py) as usize;
        let dst_pix_base = dst_y.saturating_mul(wu).saturating_add(dst_x_base);
        let dst_row_start = dst_pix_base.saturating_mul(4);
        let cols = col_count.min(dst.len().saturating_sub(dst_row_start) / 4);
        if cols == 0 {
            continue;
        }

        if let Some(cm) = clip_mask {
            let dst_pxs = dst[dst_row_start..dst_row_start + cols * 4]
                .as_chunks::<4>()
                .0;
            for (col, (&sx_i, dp)) in sx_slice[..cols].iter().zip(dst_pxs.iter()).enumerate() {
                if sx_i < 0 {
                    continue;
                }
                let cm_idx = dst_pix_base + col;
                if cm_idx >= cm.len() || cm[cm_idx] == 0 {
                    continue;
                }
                let si = (sx_i as usize) * 4;
                if si + 3 >= src_row.len() {
                    continue;
                }
                let sa = src_row[si + 3].get();
                if sa == 0 {
                    continue;
                }
                touched = true;
                if opaque_ga && sa == 255 {
                    dp[0].set(src_row[si].get());
                    dp[1].set(src_row[si + 1].get());
                    dp[2].set(src_row[si + 2].get());
                    dp[3].set(255);
                } else {
                    blend_rgba_onto_cell(
                        dp,
                        src_row[si].get(),
                        src_row[si + 1].get(),
                        src_row[si + 2].get(),
                        sa,
                        ga,
                    );
                }
            }
            continue;
        }

        if prev_row_all_opaque && src_y == prev_src_y && cols == prev_cols {
            let n_bytes = cols * 4;
            let prev_row = &dst[prev_dst_row_start..prev_dst_row_start + n_bytes];
            let cur_row = &dst[dst_row_start..dst_row_start + n_bytes];
            for (d, s) in cur_row.iter().zip(prev_row.iter()) {
                d.set(s.get());
            }
            touched = true;
            continue;
        }

        let dst_pxs = dst[dst_row_start..dst_row_start + cols * 4]
            .as_chunks::<4>()
            .0;
        let mut row_all_opaque = opaque_ga;

        if let Some(s0) = identity_sx0
            && (s0 + cols) * 4 <= src_row.len()
        {
            let src_pxs = src_row[s0 * 4..(s0 + cols) * 4].as_chunks::<4>().0;
            for (sp, dp) in src_pxs.iter().zip(dst_pxs.iter()) {
                let sa = sp[3].get();
                if sa == 0 {
                    row_all_opaque = false;
                    continue;
                }
                touched = true;
                if opaque_ga && sa == 255 {
                    dp[0].set(sp[0].get());
                    dp[1].set(sp[1].get());
                    dp[2].set(sp[2].get());
                    dp[3].set(255);
                } else {
                    row_all_opaque = false;
                    blend_rgba_onto_cell(dp, sp[0].get(), sp[1].get(), sp[2].get(), sa, ga);
                }
            }
        } else {
            for (&sx_i, dp) in sx_slice[..cols].iter().zip(dst_pxs.iter()) {
                if sx_i < 0 {
                    row_all_opaque = false;
                    continue;
                }
                let si = (sx_i as usize) * 4;
                if si + 3 >= src_row.len() {
                    row_all_opaque = false;
                    continue;
                }
                let sa = src_row[si + 3].get();
                if sa == 0 {
                    row_all_opaque = false;
                    continue;
                }
                touched = true;
                if opaque_ga && sa == 255 {
                    dp[0].set(src_row[si].get());
                    dp[1].set(src_row[si + 1].get());
                    dp[2].set(src_row[si + 2].get());
                    dp[3].set(255);
                } else {
                    row_all_opaque = false;
                    blend_rgba_onto_cell(
                        dp,
                        src_row[si].get(),
                        src_row[si + 1].get(),
                        src_row[si + 2].get(),
                        sa,
                        ga,
                    );
                }
            }
        }
        prev_src_y = src_y;
        prev_dst_row_start = dst_row_start;
        prev_cols = cols;
        prev_row_all_opaque = row_all_opaque;
    }
    touched
}

/// Fast 1:1 RGBA tile blit for `fillText`/`strokeText` glyph tiles.
#[allow(clippy::too_many_arguments)]
pub(crate) fn c2d_blit_rgba_tile(
    dst: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    tile: &[Cell<u8>],
    tw: i32,
    th: i32,
    x0: i64,
    y0: i64,
    g_alpha: f64,
) -> bool {
    if tw <= 0 || th <= 0 || g_alpha <= 0.0 {
        return false;
    }
    let Some((cx0, cy0, cx1, cy1)) = clip.rect_bounds(w, h) else {
        return false;
    };
    let ty_lo = (cy0 as i64).saturating_sub(y0).clamp(0, th as i64) as usize;
    let ty_hi = (cy1 as i64).saturating_sub(y0).clamp(0, th as i64) as usize;
    let tx_lo = (cx0 as i64).saturating_sub(x0).clamp(0, tw as i64) as usize;
    let tx_hi = (cx1 as i64).saturating_sub(x0).clamp(0, tw as i64) as usize;
    if ty_lo >= ty_hi || tx_lo >= tx_hi {
        return false;
    }

    let wu = w as usize;
    let src_stride = (tw as usize).saturating_mul(4);
    let src_x_off = tx_lo.saturating_mul(4);
    let dst_x_base = (x0 + tx_lo as i64) as usize;
    let row_bytes = (tx_hi - tx_lo).saturating_mul(4);
    let opaque_ga = g_alpha >= 1.0;
    let mut wrote = false;

    if let Some(cm) = clip.mask_slice() {
        for ty in ty_lo..ty_hi {
            let s_row = ty.saturating_mul(src_stride).saturating_add(src_x_off);
            let dst_pix_base = ((y0 + ty as i64) as usize)
                .saturating_mul(wu)
                .saturating_add(dst_x_base);
            let d_row = dst_pix_base.saturating_mul(4);
            let valid_bytes = row_bytes
                .min(tile.len().saturating_sub(s_row))
                .min(dst.len().saturating_sub(d_row))
                & !3;
            if valid_bytes == 0 {
                continue;
            }
            let src_pxs = tile[s_row..s_row + valid_bytes].as_chunks::<4>().0;
            let dst_pxs = dst[d_row..d_row + valid_bytes].as_chunks::<4>().0;
            for (col, (sp, dp)) in src_pxs.iter().zip(dst_pxs.iter()).enumerate() {
                let sa = sp[3].get();
                if sa == 0 {
                    continue;
                }
                let cm_idx = dst_pix_base + col;
                if cm_idx >= cm.len() || cm[cm_idx] == 0 {
                    continue;
                }
                wrote = true;
                if opaque_ga && sa == 255 {
                    dp[0].set(sp[0].get());
                    dp[1].set(sp[1].get());
                    dp[2].set(sp[2].get());
                    dp[3].set(255);
                } else {
                    blend_rgba_onto_cell(dp, sp[0].get(), sp[1].get(), sp[2].get(), sa, g_alpha);
                }
            }
        }
        return wrote;
    }

    for ty in ty_lo..ty_hi {
        let s_row = ty.saturating_mul(src_stride).saturating_add(src_x_off);
        let d_row = ((y0 + ty as i64) as usize)
            .saturating_mul(wu)
            .saturating_add(dst_x_base)
            .saturating_mul(4);
        let valid_bytes = row_bytes
            .min(tile.len().saturating_sub(s_row))
            .min(dst.len().saturating_sub(d_row))
            & !3;
        if valid_bytes == 0 {
            continue;
        }
        let src_pxs = tile[s_row..s_row + valid_bytes].as_chunks::<4>().0;
        let dst_pxs = dst[d_row..d_row + valid_bytes].as_chunks::<4>().0;
        for (sp, dp) in src_pxs.iter().zip(dst_pxs.iter()) {
            let sa = sp[3].get();
            if sa == 0 {
                continue;
            }
            wrote = true;
            if opaque_ga && sa == 255 {
                dp[0].set(sp[0].get());
                dp[1].set(sp[1].get());
                dp[2].set(sp[2].get());
                dp[3].set(255);
            } else {
                blend_rgba_onto_cell(dp, sp[0].get(), sp[1].get(), sp[2].get(), sa, g_alpha);
            }
        }
    }
    wrote
}

/// Exact 8-bit fixed-point source-over blend of one packed RGBA `u32` pixel
/// (`globalAlpha >= 1.0`, `1 <= sa <= 254`). Endian-independent and bit-for-bit
/// identical to [`blend_rgba_onto_cell_u8_exact`] for all `256^4` inputs.
#[cfg(any(target_endian = "little", test))]
#[inline(always)]
fn blend_u32_exact_opaque_ga(dpx: u32, spx: u32, sa: u8) -> u32 {
    let a = u32::from(sa);
    let inv = 255u32 - a;
    let s02 = spx & 0x00FF_00FF;
    let s13 = (spx >> 8) & 0x00FF_00FF;
    let d02 = dpx & 0x00FF_00FF;
    let d13 = (dpx >> 8) & 0x00FF_00FF;
    let t02 = s02 * a + d02 * inv + 0x0080_0080;
    let t13 = s13 * a + d13 * inv + 0x0080_0080;
    let o02 = ((t02 + ((t02 >> 8) & 0x00FF_00FF)) >> 8) & 0x00FF_00FF;
    let o13 = (t13 + ((t13 >> 8) & 0x00FF_00FF)) & 0xFF00_FF00;
    o02 | o13
}

#[cfg(target_endian = "little")]
#[inline(always)]
unsafe fn blit_u8_px_opaque_ga(spx: u32, dst_px: *mut Cell<u32>, wrote: &mut bool) {
    let sa = (spx >> 24) as u8;
    if sa == 0 {
        return;
    }
    *wrote = true;
    unsafe {
        if sa == 255 {
            (*dst_px).set(spx);
        } else {
            let dpx = (*dst_px).get();
            (*dst_px).set(blend_u32_exact_opaque_ga(dpx, spx, sa));
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
#[inline(always)]
unsafe fn blit_u8_4px_opaque_ga_neon(
    v: std::arch::aarch64::uint32x4_t,
    alpha_mask: std::arch::aarch64::uint32x4_t,
    dst_ptr: *mut u8,
    wrote: &mut bool,
) {
    use std::arch::aarch64::*;
    unsafe {
        let alphas = vandq_u32(v, alpha_mask);
        if vmaxvq_u32(alphas) == 0 {
            return;
        }
        if vminvq_u32(alphas) == 0xFF00_0000 {
            vst1q_u8(dst_ptr, vreinterpretq_u8_u32(v));
            *wrote = true;
            return;
        }
        let d = dst_ptr.cast::<Cell<u32>>();
        blit_u8_px_opaque_ga(vgetq_lane_u32::<0>(v), d, wrote);
        blit_u8_px_opaque_ga(vgetq_lane_u32::<1>(v), d.add(1), wrote);
        blit_u8_px_opaque_ga(vgetq_lane_u32::<2>(v), d.add(2), wrote);
        blit_u8_px_opaque_ga(vgetq_lane_u32::<3>(v), d.add(3), wrote);
    }
}

#[cfg(target_endian = "little")]
#[inline(always)]
unsafe fn blit_u8_row_aligned_opaque_ga(
    mut src: *const u8,
    mut dst: *mut u8,
    mut rem: usize,
) -> bool {
    let mut wrote = false;
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let alpha_mask = vdupq_n_u32(0xFF00_0000);
        while rem >= 8 {
            let v0 = vreinterpretq_u32_u8(vld1q_u8(src));
            let v1 = vreinterpretq_u32_u8(vld1q_u8(src.add(16)));
            if vmaxvq_u32(vandq_u32(vorrq_u32(v0, v1), alpha_mask)) != 0 {
                blit_u8_4px_opaque_ga_neon(v0, alpha_mask, dst, &mut wrote);
                blit_u8_4px_opaque_ga_neon(v1, alpha_mask, dst.add(16), &mut wrote);
            }
            src = src.add(32);
            dst = dst.add(32);
            rem -= 8;
        }
        if rem >= 4 {
            let v0 = vreinterpretq_u32_u8(vld1q_u8(src));
            blit_u8_4px_opaque_ga_neon(v0, alpha_mask, dst, &mut wrote);
            src = src.add(16);
            dst = dst.add(16);
            rem -= 4;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    unsafe {
        while rem >= 2 {
            let pair = src.cast::<u64>().read_unaligned();
            if (pair & 0xFF00_0000_FF00_0000) != 0 {
                let d = dst.cast::<Cell<u32>>();
                blit_u8_px_opaque_ga(pair as u32, d, &mut wrote);
                blit_u8_px_opaque_ga((pair >> 32) as u32, d.add(1), &mut wrote);
            }
            src = src.add(8);
            dst = dst.add(8);
            rem -= 2;
        }
    }
    while rem > 0 {
        unsafe {
            let spx = src.cast::<u32>().read_unaligned();
            blit_u8_px_opaque_ga(spx, dst.cast::<Cell<u32>>(), &mut wrote);
            src = src.add(4);
            dst = dst.add(4);
        }
        rem -= 1;
    }
    wrote
}

#[cfg(target_endian = "little")]
#[inline(always)]
unsafe fn blit_u8_px_ga(spx: u32, dst_px: *mut [Cell<u8>; 4], ga: f64, wrote: &mut bool) {
    let sa = (spx >> 24) as u8;
    if sa == 0 {
        return;
    }
    *wrote = true;
    let [sr, sg, sb, _] = spx.to_le_bytes();
    unsafe {
        blend_rgba_onto_cell(&*dst_px, sr, sg, sb, sa, ga);
    }
}

#[cfg(target_endian = "little")]
#[inline(always)]
unsafe fn blit_u8_row_aligned_ga(
    mut src: *const u8,
    mut dst: *mut u8,
    mut rem: usize,
    ga: f64,
) -> bool {
    let mut wrote = false;
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let alpha_mask = vdupq_n_u32(0xFF00_0000);
        while rem >= 4 {
            let v0 = vreinterpretq_u32_u8(vld1q_u8(src));
            if vmaxvq_u32(vandq_u32(v0, alpha_mask)) != 0 {
                let d = dst.cast::<[Cell<u8>; 4]>();
                blit_u8_px_ga(vgetq_lane_u32::<0>(v0), d, ga, &mut wrote);
                blit_u8_px_ga(vgetq_lane_u32::<1>(v0), d.add(1), ga, &mut wrote);
                blit_u8_px_ga(vgetq_lane_u32::<2>(v0), d.add(2), ga, &mut wrote);
                blit_u8_px_ga(vgetq_lane_u32::<3>(v0), d.add(3), ga, &mut wrote);
            }
            src = src.add(16);
            dst = dst.add(16);
            rem -= 4;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    unsafe {
        while rem >= 2 {
            let pair = src.cast::<u64>().read_unaligned();
            if (pair & 0xFF00_0000_FF00_0000) != 0 {
                let d = dst.cast::<[Cell<u8>; 4]>();
                blit_u8_px_ga(pair as u32, d, ga, &mut wrote);
                blit_u8_px_ga((pair >> 32) as u32, d.add(1), ga, &mut wrote);
            }
            src = src.add(8);
            dst = dst.add(8);
            rem -= 2;
        }
    }
    while rem > 0 {
        unsafe {
            let spx = src.cast::<u32>().read_unaligned();
            blit_u8_px_ga(spx, dst.cast::<[Cell<u8>; 4]>(), ga, &mut wrote);
            src = src.add(4);
            dst = dst.add(4);
        }
        rem -= 1;
    }
    wrote
}

/// Blit a cached pure-Rust RGBA byte slice tile onto the canvas backing store.
#[allow(clippy::too_many_arguments)]
pub(crate) fn c2d_blit_rgba_u8_tile(
    dst: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    tile: &[u8],
    tw: i32,
    th: i32,
    x0: i64,
    y0: i64,
    g_alpha: f64,
) -> bool {
    if tw <= 0 || th <= 0 || g_alpha <= 0.0 {
        return false;
    }
    let Some((cx0, cy0, cx1, cy1)) = clip.rect_bounds(w, h) else {
        return false;
    };
    let ty_lo = (cy0 as i64).saturating_sub(y0).clamp(0, th as i64) as usize;
    let ty_hi = (cy1 as i64).saturating_sub(y0).clamp(0, th as i64) as usize;
    let tx_lo = (cx0 as i64).saturating_sub(x0).clamp(0, tw as i64) as usize;
    let tx_hi = (cx1 as i64).saturating_sub(x0).clamp(0, tw as i64) as usize;
    if ty_lo >= ty_hi || tx_lo >= tx_hi {
        return false;
    }
    let wu = w as usize;
    let src_stride = (tw as usize).saturating_mul(4);
    let src_x_off = tx_lo.saturating_mul(4);
    let dst_x_base = (x0 + tx_lo as i64) as usize;
    let row_bytes = (tx_hi - tx_lo).saturating_mul(4);
    let opaque_ga = g_alpha >= 1.0;
    let mut wrote = false;
    if let Some(cm) = clip.mask_slice() {
        for ty in ty_lo..ty_hi {
            let s_row = ty.saturating_mul(src_stride).saturating_add(src_x_off);
            let dst_pix_base = ((y0 + ty as i64) as usize)
                .saturating_mul(wu)
                .saturating_add(dst_x_base);
            let d_row = dst_pix_base.saturating_mul(4);
            let valid_bytes = row_bytes
                .min(tile.len().saturating_sub(s_row))
                .min(dst.len().saturating_sub(d_row))
                & !3;
            if valid_bytes == 0 {
                continue;
            }
            let src_pxs = tile[s_row..s_row + valid_bytes].as_chunks::<4>().0;
            let dst_pxs = dst[d_row..d_row + valid_bytes].as_chunks::<4>().0;
            for (col, (sp, dp)) in src_pxs.iter().zip(dst_pxs.iter()).enumerate() {
                let sa = sp[3];
                if sa == 0 {
                    continue;
                }
                let cm_idx = dst_pix_base + col;
                if cm_idx >= cm.len() || cm[cm_idx] == 0 {
                    continue;
                }
                wrote = true;
                if opaque_ga && sa == 255 {
                    dp[0].set(sp[0]);
                    dp[1].set(sp[1]);
                    dp[2].set(sp[2]);
                    dp[3].set(255);
                } else {
                    blend_rgba_onto_cell(dp, sp[0], sp[1], sp[2], sa, g_alpha);
                }
            }
        }
        return wrote;
    }
    #[cfg(target_endian = "little")]
    if ((dst.as_ptr() as usize) & 3) == 0 {
        let dst_stride = wu.saturating_mul(4);
        let dst_x_off = dst_x_base.saturating_mul(4);
        let last_s_end = (ty_hi - 1)
            .saturating_mul(src_stride)
            .saturating_add(src_x_off)
            .saturating_add(row_bytes);
        let last_d_end = ((y0 + (ty_hi - 1) as i64) as usize)
            .saturating_mul(dst_stride)
            .saturating_add(dst_x_off)
            .saturating_add(row_bytes);
        if last_s_end <= tile.len() && last_d_end <= dst.len() {
            let n_px = tx_hi - tx_lo;
            let mut src_ptr = unsafe { tile.as_ptr().add(ty_lo * src_stride + src_x_off) };
            let mut dst_ptr = unsafe {
                (dst.as_ptr() as *mut u8)
                    .add(((y0 + ty_lo as i64) as usize) * dst_stride + dst_x_off)
            };
            if opaque_ga {
                for _ in ty_lo..ty_hi {
                    // SAFETY: `dst` is 4-byte aligned, `src_ptr..+n_px*4` and `dst_ptr..+n_px*4`
                    // are verified in bounds above, on the single-threaded V8 isolate.
                    unsafe {
                        wrote |= blit_u8_row_aligned_opaque_ga(src_ptr, dst_ptr, n_px);
                        src_ptr = src_ptr.add(src_stride);
                        dst_ptr = dst_ptr.add(dst_stride);
                    }
                }
            } else {
                for _ in ty_lo..ty_hi {
                    // SAFETY: same alignment & bounds invariants as above.
                    unsafe {
                        wrote |= blit_u8_row_aligned_ga(src_ptr, dst_ptr, n_px, g_alpha);
                        src_ptr = src_ptr.add(src_stride);
                        dst_ptr = dst_ptr.add(dst_stride);
                    }
                }
            }
            return wrote;
        }
    }
    for ty in ty_lo..ty_hi {
        let s_row = ty.saturating_mul(src_stride).saturating_add(src_x_off);
        let d_row = ((y0 + ty as i64) as usize)
            .saturating_mul(wu)
            .saturating_add(dst_x_base)
            .saturating_mul(4);
        let valid_bytes = row_bytes
            .min(tile.len().saturating_sub(s_row))
            .min(dst.len().saturating_sub(d_row))
            & !3;
        if valid_bytes == 0 {
            continue;
        }
        let src_pxs = tile[s_row..s_row + valid_bytes].as_chunks::<4>().0;
        let dst_pxs = dst[d_row..d_row + valid_bytes].as_chunks::<4>().0;
        for (sp, dp) in src_pxs.iter().zip(dst_pxs.iter()) {
            let sa = sp[3];
            if sa == 0 {
                continue;
            }
            wrote = true;
            if opaque_ga && sa == 255 {
                dp[0].set(sp[0]);
                dp[1].set(sp[1]);
                dp[2].set(sp[2]);
                dp[3].set(255);
            } else {
                blend_rgba_onto_cell(dp, sp[0], sp[1], sp[2], sa, g_alpha);
            }
        }
    }
    wrote
}

// Packed 11-field native TextMetrics layout (disjoint from all other packed
// field counts 1..10, 18): F0=magic|flags|vmet (aligned pointer, DOM_PTR_TAG),
// F1=width (v8::Number), F2=size (v8::Number). Avoids 80-byte ArrayBuffer
// allocation and 9 unused `r4` computations when callers only read `.width`.
pub(super) const TM_PACKED_FIELD_COUNT: usize = 11;
const TM_MAGIC: usize = 0x54D;
const TM_MAGIC_SHIFT: u32 = 36;

#[inline]
pub(super) fn r4(n: f64) -> f64 {
    (js_round(n * 1e4) / 1e4) + 0.0
}

#[inline(always)]
pub(super) fn tm_pack_meta(
    fam_class: &str,
    baseline: &str,
    align: &str,
    ink: bool,
    has_desc: bool,
    vmet: Option<[i32; 2]>,
) -> Option<usize> {
    let fc: usize = match fam_class {
        "mono" => 1,
        "times" => 2,
        _ => 0,
    };
    let bl: usize = match baseline {
        "top" => 1,
        "hanging" => 2,
        "middle" => 3,
        "ideographic" => 4,
        "bottom" => 5,
        _ => 0,
    };
    let al: usize = match align {
        "center" => 1,
        "right" | "end" => 2,
        _ => 0,
    };
    let (has_v, va, vd) = match vmet {
        Some([a, d]) if (0..=4095).contains(&a) && (0..=4095).contains(&d) => {
            (1usize, a as usize, d as usize)
        }
        Some(_) => return None,
        None => (0usize, 0usize, 0usize),
    };
    let bits = fc
        | (bl << 2)
        | (al << 5)
        | (usize::from(ink) << 7)
        | (usize::from(has_desc) << 8)
        | (has_v << 9)
        | (va << 10)
        | (vd << 22);
    Some((TM_MAGIC << TM_MAGIC_SHIFT) | (bits << 1))
}

#[inline(always)]
pub(super) fn tm_read_packed_meta(obj: v8::Local<'_, v8::Object>) -> Option<usize> {
    if obj.internal_field_count() != TM_PACKED_FIELD_COUNT {
        return None;
    }
    // SAFETY: `TM_PACKED_FIELD_COUNT` (11) is exclusive to packed `TextMetrics`
    // stamped with `DOM_PTR_TAG`.
    let f0 = unsafe {
        obj.get_aligned_pointer_from_internal_field(0, crate::dom_wrapper::DOM_PTR_TAG) as usize
    };
    ((f0 >> TM_MAGIC_SHIFT) == TM_MAGIC).then_some((f0 >> 1) & ((1usize << 35) - 1))
}

#[inline]
pub(super) fn tm_compute_metric(bits: usize, idx: u32, width: f64, size: f64) -> f64 {
    let (r0, r1) = match bits & 3 {
        1 => (0.928, 0.236),
        2 => (0.891, 0.216),
        _ => (0.905, 0.212),
    };
    let (a, d) = if ((bits >> 9) & 1) != 0 {
        (((bits >> 10) & 0xFFF) as f64, ((bits >> 22) & 0xFFF) as f64)
    } else {
        (js_round(size * r0), js_round(size * r1))
    };
    let hang = 0.8 * a;
    let shift = match (bits >> 2) & 7 {
        1 => 0.77539 * size,
        2 => hang,
        3 => 0.77539 * size / 2.0 - (d + 0.03711 * size) / 2.0,
        4 => -d,
        5 => -(d + 0.03711 * size),
        _ => 0.0,
    };
    let ink = ((bits >> 7) & 1) != 0;
    let base = match (bits >> 5) & 3 {
        1 => width / 2.0,
        2 => width,
        _ => 0.0,
    };
    match idx {
        1 => {
            if ink {
                r4(base - 0.08008 * size)
            } else {
                0.0
            }
        }
        2 => {
            if ink {
                r4(width - base - 0.03711 * size)
            } else {
                0.0
            }
        }
        3 => r4(a - shift),
        4 => r4(d + shift),
        5 => {
            if ink {
                r4(0.71582 * size - shift)
            } else {
                0.0
            }
        }
        6 => {
            if ink {
                let desc = if ((bits >> 8) & 1) != 0 {
                    0.21045 * size
                } else {
                    0.01172 * size
                };
                r4(desc + shift)
            } else {
                0.0
            }
        }
        7 => {
            if size > 0.0 {
                r4(hang - shift)
            } else {
                0.0
            }
        }
        8 => r4(-shift),
        _ => {
            if size > 0.0 {
                r4(-d - shift)
            } else {
                0.0
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[allow(clippy::too_many_arguments)]
    fn scalar_blit_rgba_u8_tile_ref(
        dst: &[Cell<u8>],
        clip: &C2dClip,
        w: i32,
        h: i32,
        tile: &[u8],
        tw: i32,
        th: i32,
        x0: i64,
        y0: i64,
        g_alpha: f64,
    ) -> bool {
        if tw <= 0 || th <= 0 || g_alpha <= 0.0 {
            return false;
        }
        let Some((cx0, cy0, cx1, cy1)) = clip.rect_bounds(w, h) else {
            return false;
        };
        let ty_lo = (cy0 as i64).saturating_sub(y0).clamp(0, th as i64) as usize;
        let ty_hi = (cy1 as i64).saturating_sub(y0).clamp(0, th as i64) as usize;
        let tx_lo = (cx0 as i64).saturating_sub(x0).clamp(0, tw as i64) as usize;
        let tx_hi = (cx1 as i64).saturating_sub(x0).clamp(0, tw as i64) as usize;
        if ty_lo >= ty_hi || tx_lo >= tx_hi {
            return false;
        }
        let wu = w as usize;
        let src_stride = (tw as usize) * 4;
        let src_x_off = tx_lo * 4;
        let dst_x_base = (x0 + tx_lo as i64) as usize;
        let row_bytes = (tx_hi - tx_lo) * 4;
        let opaque_ga = g_alpha >= 1.0;
        let cm = clip.mask_slice();
        let mut wrote = false;
        for ty in ty_lo..ty_hi {
            let s_row = ty * src_stride + src_x_off;
            let dst_pix_base = ((y0 + ty as i64) as usize) * wu + dst_x_base;
            let d_row = dst_pix_base * 4;
            let valid_bytes = row_bytes
                .min(tile.len().saturating_sub(s_row))
                .min(dst.len().saturating_sub(d_row))
                & !3;
            if valid_bytes == 0 {
                continue;
            }
            let src_pxs = tile[s_row..s_row + valid_bytes].as_chunks::<4>().0;
            let dst_pxs = dst[d_row..d_row + valid_bytes].as_chunks::<4>().0;
            for (col, (sp, dp)) in src_pxs.iter().zip(dst_pxs.iter()).enumerate() {
                let sa = sp[3];
                if sa == 0 {
                    continue;
                }
                if let Some(mask) = cm {
                    let idx = dst_pix_base + col;
                    if idx >= mask.len() || mask[idx] == 0 {
                        continue;
                    }
                }
                wrote = true;
                if opaque_ga && sa == 255 {
                    dp[0].set(sp[0]);
                    dp[1].set(sp[1]);
                    dp[2].set(sp[2]);
                    dp[3].set(255);
                } else {
                    blend_rgba_onto_cell(dp, sp[0], sp[1], sp[2], sa, g_alpha);
                }
            }
        }
        wrote
    }

    #[test]
    fn wave24b_blend_u32_exact_opaque_ga_all_alphas_bit_exact() {
        for sa in 1u8..=254 {
            for i in 0u32..512 {
                let sr = ((i * 73 + u32::from(sa)) & 255) as u8;
                let sg = ((i * 131 + 17) & 255) as u8;
                let sb = ((i * 197 + 211) & 255) as u8;
                let dr = ((i * 29 + 5) & 255) as u8;
                let dg = ((i * 61 + 99) & 255) as u8;
                let db = ((i * 151 + 240) & 255) as u8;
                let da = ((i * 223 + u32::from(sa) * 3) & 255) as u8;
                let dp = [Cell::new(dr), Cell::new(dg), Cell::new(db), Cell::new(da)];
                blend_rgba_onto_cell_u8_exact(&dp, sr, sg, sb, sa);
                let ref_bytes = [dp[0].get(), dp[1].get(), dp[2].get(), dp[3].get()];
                let got_u32 = blend_u32_exact_opaque_ga(
                    u32::from_ne_bytes([dr, dg, db, da]),
                    u32::from_ne_bytes([sr, sg, sb, sa]),
                    sa,
                );
                assert_eq!(
                    got_u32.to_ne_bytes(),
                    ref_bytes,
                    "mismatch sa={sa} src=[{sr},{sg},{sb}] dst=[{dr},{dg},{db},{da}]"
                );
            }
        }
    }

    #[test]
    fn wave24b_blit_rgba_u8_tile_bit_exact_all_widths_alphas_clips_and_alignment() {
        let (w, h) = (64, 40);
        let mk_dst = || -> Vec<Cell<u8>> {
            (0..(w * h * 4) as usize)
                .map(|i| Cell::new(((i * 37 + 13) & 255) as u8))
                .collect()
        };
        let snap = |b: &[Cell<u8>]| -> Vec<u8> { b.iter().map(Cell::get).collect() };

        let mask: Vec<u8> = (0..(w * h))
            .map(|i| u8::from(((i / w) ^ (i % w)) % 3 != 0))
            .collect();
        let clips = [
            C2dClip::None,
            C2dClip::Rect {
                x0: 5,
                y0: 4,
                x1: 55,
                y1: 34,
            },
            C2dClip::Mask(Arc::new(mask)),
        ];

        // Build tiles of widths 1..=25 (hits 8px NEON, 4px NEON, 2px u64, 1px tail)
        // with: all-transparent rows (including non-zero RGB + sa==0!), all-opaque runs,
        // and every alpha 0..=255.
        for tw in 1..=25i32 {
            let th = 12i32;
            let mut tile_padded = vec![0u8; (tw * th * 4) as usize + 3];
            // Offset by 1 byte on odd `tw` to test unaligned `tile` slices too.
            let tile_off = (tw as usize) & 1;
            let tile = &mut tile_padded[tile_off..tile_off + (tw * th * 4) as usize];
            for y in 0..th {
                for x in 0..tw {
                    let idx = ((y * tw + x) * 4) as usize;
                    let (r, g, b, a) = match y {
                        0 | 1 => (0, 0, 0, 0), // pure zero transparent
                        2 => (123, 45, 67, 0), // non-zero RGB with sa == 0!
                        3 => (((x * 19) & 255) as u8, ((x * 31) & 255) as u8, 200, 255), // full opaque row
                        4..=7 => {
                            // Sparse glyph-like row (~75% transparent, mixed AA + opaque)
                            if (x + y) % 4 == 0 {
                                (
                                    ((x * 23 + y * 7) & 255) as u8,
                                    ((x * 11 + y * 13) & 255) as u8,
                                    ((x * 41) & 255) as u8,
                                    ((x * 29 + y * 53) & 255) as u8,
                                )
                            } else {
                                (0, 0, 0, 0)
                            }
                        }
                        _ => {
                            // Sweep every alpha 0..=255 across pixels
                            let a = (((y - 8) * 64 + x * 5) & 255) as u8;
                            (
                                ((x * 17 + 10) & 255) as u8,
                                ((y * 23 + 20) & 255) as u8,
                                (((x + y) * 37) & 255) as u8,
                                a,
                            )
                        }
                    };
                    tile[idx] = r;
                    tile[idx + 1] = g;
                    tile[idx + 2] = b;
                    tile[idx + 3] = a;
                }
            }

            for clip in &clips {
                for ga in [1.0, 0.5, 0.35, 0.0] {
                    for (x0, y0) in [(3i64, 2i64), (-4, -2), (48, 30)] {
                        let bf = mk_dst();
                        let br = mk_dst();
                        let wf = c2d_blit_rgba_u8_tile(&bf, clip, w, h, tile, tw, th, x0, y0, ga);
                        let wr =
                            scalar_blit_rgba_u8_tile_ref(&br, clip, w, h, tile, tw, th, x0, y0, ga);
                        assert_eq!(
                            wf, wr,
                            "wrote mismatch tw={tw} x0={x0} y0={y0} ga={ga} clip={clip:?}"
                        );
                        assert_eq!(
                            snap(&bf),
                            snap(&br),
                            "pixel mismatch tw={tw} x0={x0} y0={y0} ga={ga} clip={clip:?}"
                        );
                    }
                }
            }
        }

        // All-transparent tile (with non-zero RGB + sa==0) must return wrote=false and not touch dst
        let mut trans_tile = vec![0u8; 19 * 8 * 4];
        for px in trans_tile.as_chunks_mut::<4>().0 {
            px[0] = 200;
            px[1] = 100;
            px[2] = 50;
            px[3] = 0;
        }
        let bf = mk_dst();
        let before = snap(&bf);
        assert!(!c2d_blit_rgba_u8_tile(
            &bf,
            &C2dClip::None,
            w,
            h,
            &trans_tile,
            19,
            8,
            4,
            4,
            1.0
        ));
        assert_eq!(snap(&bf), before);

        // Unaligned `dst` fallback (&dst[1..]) must also stay bit-exact
        let mut dst_pad_f = mk_dst();
        dst_pad_f.push(Cell::new(99));
        let mut dst_pad_r = mk_dst();
        dst_pad_r.push(Cell::new(99));
        let tile = vec![
            10, 20, 30, 128, 40, 50, 60, 255, 0, 0, 0, 0, 70, 80, 90, 200,
        ];
        let wf = c2d_blit_rgba_u8_tile(
            &dst_pad_f[1..],
            &C2dClip::None,
            w,
            h,
            &tile,
            4,
            1,
            2,
            2,
            1.0,
        );
        let wr = scalar_blit_rgba_u8_tile_ref(
            &dst_pad_r[1..],
            &C2dClip::None,
            w,
            h,
            &tile,
            4,
            1,
            2,
            2,
            1.0,
        );
        assert_eq!(wf, wr);
        assert_eq!(snap(&dst_pad_f), snap(&dst_pad_r));

        // Microbenchmark: realistic 48x14 swash glyph label (~80% transparent, 15% AA, 5% opaque)
        let (bw, bh) = (446, 288);
        let (gtw, gth) = (48, 14);
        let mut glyph = vec![0u8; (gtw * gth * 4) as usize];
        for y in 2..11 {
            for x in 3..44 {
                if (x + y * 3) % 5 == 0 {
                    let idx = ((y * gtw + x) * 4) as usize;
                    glyph[idx] = 51;
                    glyph[idx + 1] = 51;
                    glyph[idx + 2] = 51;
                    glyph[idx + 3] = if (x + y) % 4 == 0 { 255 } else { 140 };
                }
            }
        }
        let bench_dst: Vec<Cell<u8>> = (0..(bw * bh * 4) as usize)
            .map(|i| Cell::new((i & 255) as u8))
            .collect();
        let iters = if cfg!(debug_assertions) { 50 } else { 20_000 };
        let t0 = std::time::Instant::now();
        for i in 0..iters {
            let _ = c2d_blit_rgba_u8_tile(
                &bench_dst,
                &C2dClip::None,
                bw,
                bh,
                &glyph,
                gtw,
                gth,
                (i % 350) as i64,
                (i % 250) as i64,
                1.0,
            );
        }
        let fast_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = std::time::Instant::now();
        for i in 0..iters {
            let _ = scalar_blit_rgba_u8_tile_ref(
                &bench_dst,
                &C2dClip::None,
                bw,
                bh,
                &glyph,
                gtw,
                gth,
                (i % 350) as i64,
                (i % 250) as i64,
                1.0,
            );
        }
        let ref_ms = t1.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "[W24B GlyphTile 48x14 x{iters}] fast={fast_ms:.2}ms scalar_ref={ref_ms:.2}ms speedup={:.2}x",
            ref_ms / fast_ms.max(1e-6)
        );
    }
}
