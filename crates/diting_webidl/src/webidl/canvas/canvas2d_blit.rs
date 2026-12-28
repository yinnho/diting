//! Canvas 2D pixel blit routines: `putImageData`, `drawImage`, and `fillText`
//! RGBA glyph tiles (`Cell<u8>` and cached `&[u8]`) with `C2dClip` rect clamping.

use std::cell::Cell;

use super::canvas2d_clip::C2dClip;
use crate::webidl::core::v8_helpers::js_round;

#[inline]
fn blend_rgba_onto_cell(dp: &[Cell<u8>; 4], sr: u8, sg: u8, sb: u8, sa: u8, ga: f64) {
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
