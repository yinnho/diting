//! Root scroll-shift fast path for [`super::band_frame_diff`]: keeps the
//! unchanged interior of the viewport and rasterizes only newly exposed edge
//! strips when no backdrop filter, half-pixel rounding boundary, or viewport
//! scrollbar interferes.

use diting_layout::PaintItem;

use super::{
    BandDiffState, BandDirtyKind, DirtyStrip, FrameStamp, MAX_SHADOW_BLUR, analyze_items,
    page_to_vp_u32, rasterize_region, rect_arr, rects_intersect_u32, shift_rect,
};

fn backdrop_blocks_scroll_shift(
    bf_page: [f32; 4],
    blur: f32,
    prev: (f32, f32),
    next: (f32, f32),
    vp: (u32, u32),
    keep: [u32; 4],
) -> bool {
    let pad = (blur.min(MAX_SHADOW_BLUR) * 3.0).ceil();
    let (fw, fh) = (vp.0 as f32, vp.1 as f32);
    let check = |sx: f32, sy: f32| {
        let vr = shift_rect(bf_page, sx, sy);
        let vis = vr[2] > 0.0 && vr[0] < fw && vr[3] > 0.0 && vr[1] < fh;
        let edge =
            vis && (vr[0] - pad < 0.0 || vr[1] - pad < 0.0 || vr[2] + pad > fw || vr[3] + pad > fh);
        (vis, edge, vr)
    };
    if check(prev.0, prev.1).1 {
        return true;
    }
    let (vis, edge, vr) = check(next.0, next.1);
    edge || (vis
        && (vr[0] < keep[0] as f32
            || vr[1] < keep[1] as f32
            || vr[2] > keep[2] as f32
            || vr[3] > keep[3] as f32))
}

fn viewport_bars_outside_keep(
    bar_items: &[PaintItem],
    dx: f32,
    dy: f32,
    vp: (u32, u32),
    keep: [u32; 4],
    shift: (i64, i64),
) -> bool {
    let (fw, fh) = (i64::from(vp.0), i64::from(vp.1));
    let old_keep = [
        (i64::from(keep[0]) - shift.0).clamp(0, fw) as u32,
        (i64::from(keep[1]) - shift.1).clamp(0, fh) as u32,
        (i64::from(keep[2]) - shift.0).clamp(0, fw) as u32,
        (i64::from(keep[3]) - shift.1).clamp(0, fh) as u32,
    ];
    bar_items.iter().all(|item| {
        let rect = match item {
            PaintItem::Bg { rect, .. }
            | PaintItem::BgCorner { rect, .. }
            | PaintItem::Border { rect, .. } => rect,
            _ => return false,
        };
        let vr = page_to_vp_u32(rect_arr(rect), dx, dy, vp);
        !rects_intersect_u32(vr, keep) && !rects_intersect_u32(vr, old_keep)
    })
}

pub(super) fn try_scroll_shift(
    items: &[PaintItem],
    viewport_span: Option<(usize, usize)>,
    stamp: &FrameStamp,
    prev: &FrameStamp,
    state: &mut BandDiffState,
) -> Option<BandDirtyKind> {
    let (full_w, full_h) = stamp.viewport;
    let (dx, dy) = (stamp.dx, stamp.dy);
    if state.has_blend
        || state.has_affine
        || (dx == prev.dx && dy == prev.dy)
        || [dx, dy, prev.dx, prev.dy]
            .into_iter()
            .any(|v| v.fract() != 0.0)
    {
        return None;
    }
    let (shift_x, shift_y) = (prev.dx as i64 - dx as i64, prev.dy as i64 - dy as i64);
    if shift_x.unsigned_abs() >= u64::from(full_w)
        || shift_y.unsigned_abs() >= u64::from(full_h)
        || stamp.viewport_bar_r >= full_w
        || stamp.viewport_bar_b >= full_h
    {
        return None;
    }

    let (cw, ch) = (
        i64::from(full_w - stamp.viewport_bar_r),
        i64::from(full_h - stamp.viewport_bar_b),
    );
    let keep = [
        0i64.max(shift_x).min(cw) as u32,
        0i64.max(shift_y).min(ch) as u32,
        cw.min((cw + shift_x).max(0)) as u32,
        ch.min((ch + shift_y).max(0)) as u32,
    ];
    let (kw, kh) = (
        keep[2].saturating_sub(keep[0]),
        keep[3].saturating_sub(keep[1]),
    );
    let full_area = u64::from(full_w) * u64::from(full_h);
    if kw == 0 || kh == 0 || (full_area - u64::from(kw) * u64::from(kh)) * 10 >= full_area * 7 {
        return None;
    }

    if let Some((vs, ve)) = viewport_span
        && (ve > items.len()
            || !viewport_bars_outside_keep(
                &items[vs..ve],
                dx,
                dy,
                stamp.viewport,
                keep,
                (shift_x, shift_y),
            ))
    {
        return None;
    }
    let (prev_off, next_off) = ((prev.dx, prev.dy), (dx, dy));
    if state.backdrop_filters.iter().any(|&(bf, blur)| {
        backdrop_blocks_scroll_shift(bf, blur, prev_off, next_off, stamp.viewport, keep)
    }) {
        return None;
    }

    let (fw_f, fh_f) = (full_w as f32, full_h as f32);
    let half_crosses = state.half_px_items.iter().any(|&(pb, hx, hy)| {
        pb[2] - dx > 0.0
            && pb[0] - dx < fw_f
            && pb[3] - dy > 0.0
            && pb[1] - dy < fh_f
            && ((shift_x != 0 && hx.is_some_and(|x| (x - prev.dx >= 0.0) != (x - dx >= 0.0)))
                || (shift_y != 0 && hy.is_some_and(|y| (y - prev.dy >= 0.0) != (y - dy >= 0.0))))
    });
    if half_crosses {
        return None;
    }

    let strip_rects: Vec<[u32; 4]> = [
        (keep[1] > 0).then_some([0, 0, full_w, keep[1]]),
        (keep[3] < full_h).then_some([0, keep[3], full_w, full_h]),
        (keep[0] > 0).then_some([0, keep[1], keep[0], keep[3]]),
        (keep[2] < full_w).then_some([keep[2], keep[1], full_w, keep[3]]),
    ]
    .into_iter()
    .flatten()
    .collect();
    if strip_rects.is_empty() {
        return None;
    }

    let text_cut = strip_rects.iter().any(|&sr| {
        sr[1] > 0 && {
            let (x0, x1, y0) = (dx + sr[0] as f32, dx + sr[2] as f32, dy + sr[1] as f32);
            state
                .underest_texts
                .iter()
                .any(|&(tx0, tx1, eb, rb)| tx1 > x0 && tx0 < x1 && y0 >= eb && y0 < rb)
        }
    });
    if text_cut {
        return None;
    }

    #[cfg(feature = "gpu")]
    if let Some(sid) = state.gpu_surface {
        let fonts = diting_layout::diting_fonts::font_book();
        if diting_gpu::surface_scroll_shift(
            sid,
            full_w,
            full_h,
            shift_x as i32,
            shift_y as i32,
            items,
            &fonts,
            stamp.canvas_bg,
            dx,
            dy,
            &strip_rects,
            false,
        )
        .is_some()
        {
            state.stamp = Some(*stamp);
            if let Some((vs, ve)) = viewport_span
                && vs <= state.item_entries.len()
                && ve == items.len()
            {
                let bar_analysis = analyze_items(&items[vs..ve]);
                state.item_entries.truncate(vs);
                state.item_entries.extend(bar_analysis.entries);
            }
            return Some(BandDirtyKind::GpuResident {
                dirty_rects: vec![[0, 0, full_w, full_h]],
            });
        }
    }

    #[cfg(feature = "gpu")]
    let gpu_strips: Option<Vec<DirtyStrip>> = if strip_rects.len() > 1 {
        let jobs: Vec<diting_gpu::DirtyRegionJob> = strip_rects
            .iter()
            .map(|&sr| diting_gpu::DirtyRegionJob {
                dirty: sr,
                raster: sr,
            })
            .collect();
        let fonts = diting_layout::diting_fonts::font_book();
        diting_gpu::execute_band_gpu_batch(items, &fonts, stamp.canvas_bg, dx, dy, &jobs)
            .filter(|v| v.len() == strip_rects.len())
            .map(|v| {
                strip_rects
                    .iter()
                    .copied()
                    .zip(v)
                    .map(|(sr, rgba)| DirtyStrip {
                        x: sr[0],
                        y: sr[1],
                        w: sr[2] - sr[0],
                        h: sr[3] - sr[1],
                        rgba,
                    })
                    .collect()
            })
    } else {
        None
    };
    #[cfg(not(feature = "gpu"))]
    let gpu_strips: Option<Vec<DirtyStrip>> = None;

    let strips = match gpu_strips {
        Some(s) => s,
        None => {
            let mut reuse = (strip_rects.len() == 1)
                .then(|| state.rgba_pool.take())
                .flatten();
            strip_rects
                .into_iter()
                .map(|sr| DirtyStrip {
                    x: sr[0],
                    y: sr[1],
                    w: sr[2] - sr[0],
                    h: sr[3] - sr[1],
                    rgba: rasterize_region(items, sr, stamp, reuse.take()),
                })
                .collect()
        }
    };

    state.stamp = Some(*stamp);
    if let Some((vs, ve)) = viewport_span
        && vs <= state.item_entries.len()
        && ve == items.len()
    {
        let bar_analysis = analyze_items(&items[vs..ve]);
        state.item_entries.truncate(vs);
        state.item_entries.extend(bar_analysis.entries);
    }

    Some(BandDirtyKind::ScrollShift {
        shift_x: shift_x as i32,
        shift_y: shift_y as i32,
        strips,
    })
}
