//! Grid-area containing-block resolution for out-of-flow CSSOM inset computation
//! (CSS Grid §9.1 & CSS Writing Modes 3). Split from `cssom_used.rs` to stay
//! well below the 1,500-line ceiling.

use diting_css::{ComputedStyle, GridTrack, Length, TextDirection, WritingMode};

fn len_against(l: &Length, basis: f32) -> f32 {
    match l {
        Length::Px(v) => *v,
        Length::Percent(p) => p / 100.0 * basis,
        Length::Calc { percent, px } => percent / 100.0 * basis + px,
        _ => 0.0,
    }
}

fn used_px(l: &Option<Length>) -> f32 {
    match l {
        Some(Length::Px(v)) => *v,
        _ => 0.0,
    }
}

fn resolve_grid_tracks_px(tracks: &[GridTrack], avail: f32, gap: f32) -> Vec<f32> {
    let n = tracks.len();
    if n == 0 {
        return Vec::new();
    }
    let total_gap = gap * (n.saturating_sub(1) as f32);
    let mut fixed_sum = 0.0f32;
    let mut fr_sum = 0.0f32;
    let mut sizes = vec![0.0f32; n];
    for (i, t) in tracks.iter().enumerate() {
        match t {
            GridTrack::Px(v) => {
                sizes[i] = *v;
                fixed_sum += *v;
            }
            GridTrack::Percent(p) => {
                let px = p / 100.0 * avail;
                sizes[i] = px;
                fixed_sum += px;
            }
            GridTrack::Calc { percent, px } => {
                let v = percent / 100.0 * avail + *px;
                sizes[i] = v;
                fixed_sum += v;
            }
            GridTrack::Fr(f) => fr_sum += *f,
            _ => {}
        }
    }
    if fr_sum > 0.0 {
        let rem = (avail - fixed_sum - total_gap).max(0.0);
        for (i, t) in tracks.iter().enumerate() {
            if let GridTrack::Fr(f) = t {
                sizes[i] = rem * (*f / fr_sum);
            }
        }
    }
    sizes
}

fn parse_grid_line_num(s: &str, track_count: usize) -> Option<usize> {
    let t = s.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("auto") {
        return None;
    }
    let n: i32 = t.parse().ok()?;
    if n > 0 {
        Some((n - 1) as usize)
    } else if n < 0 {
        let total_lines = track_count as i32 + 1;
        let idx = total_lines + n;
        (idx >= 0).then_some(idx as usize)
    } else {
        None
    }
}

fn grid_axis_span(
    start_s: Option<&str>,
    end_s: Option<&str>,
    tracks: &[f32],
    gap: f32,
    pad_start: f32,
    pad_box_size: f32,
) -> Option<(f32, f32)> {
    if start_s.is_none() && end_s.is_none() {
        return None;
    }
    let n = tracks.len();
    let s_idx = start_s.and_then(|s| parse_grid_line_num(s, n));
    let mut e_idx = end_s.and_then(|s| parse_grid_line_num(s, n));
    if let (Some(si), None) = (s_idx, e_idx) {
        if let Some(es) = end_s.map(str::trim) {
            if let Some(sp) = es
                .strip_prefix("span")
                .and_then(|r| r.trim().parse::<usize>().ok())
            {
                e_idx = Some(si + sp);
            }
        }
        if e_idx.is_none() {
            e_idx = Some(si + 1);
        }
    }
    let line_pos = |idx: usize| -> f32 {
        let mut p = pad_start;
        for (i, &w) in tracks.iter().take(idx).enumerate() {
            p += w;
            if i + 1 < idx {
                p += gap;
            }
        }
        p
    };
    let a = s_idx.map(line_pos).unwrap_or(0.0);
    let b = e_idx
        .map(|ei| {
            if ei == 0 {
                pad_start
            } else {
                line_pos(ei.min(n))
            }
        })
        .unwrap_or(pad_box_size);
    Some((a.min(b), (b - a).abs()))
}

pub(crate) fn cb_writing_starts_reversed(st: &ComputedStyle) -> (bool, bool) {
    let wm = st.writing_mode.unwrap_or(WritingMode::HorizontalTb);
    let rtl = st.direction == Some(TextDirection::Rtl);
    match wm {
        WritingMode::HorizontalTb => (rtl, false),
        WritingMode::VerticalLr => (false, rtl),
        WritingMode::VerticalRl | WritingMode::SidewaysRl => (true, rtl),
        WritingMode::SidewaysLr => (false, !rtl),
    }
}

/// Resolve the containing-block grid area rect `[x, y, w, h]` for an abspos
/// child placed onto explicit grid lines of a `display: grid` container.
pub(crate) fn resolve_grid_area_cb(
    cb_st: &ComputedStyle,
    own: &ComputedStyle,
    pad: [f32; 4],
) -> [f32; 4] {
    let pl = used_px(&cb_st.padding.left);
    let pr = used_px(&cb_st.padding.right);
    let pt = used_px(&cb_st.padding.top);
    let pb = used_px(&cb_st.padding.bottom);
    let cw = (pad[2] - pl - pr).max(0.0);
    let ch = (pad[3] - pt - pb).max(0.0);
    let wm = cb_st.writing_mode.unwrap_or(WritingMode::HorizontalTb);
    let vertical = !matches!(wm, WritingMode::HorizontalTb);
    let col_gap = cb_st
        .column_gap
        .as_ref()
        .map(|l| len_against(l, if vertical { ch } else { cw }))
        .unwrap_or(0.0);
    let row_gap = cb_st
        .row_gap
        .as_ref()
        .map(|l| len_against(l, if vertical { cw } else { ch }))
        .unwrap_or(0.0);
    let cols = cb_st
        .grid_template_columns
        .as_deref()
        .map(|t| resolve_grid_tracks_px(t, if vertical { ch } else { cw }, col_gap))
        .unwrap_or_default();
    let rows = cb_st
        .grid_template_rows
        .as_deref()
        .map(|t| resolve_grid_tracks_px(t, if vertical { cw } else { ch }, row_gap))
        .unwrap_or_default();
    let col_span = grid_axis_span(
        own.grid_column_start.as_deref(),
        own.grid_column_end.as_deref(),
        &cols,
        col_gap,
        if vertical { pt } else { pl },
        if vertical { pad[3] } else { pad[2] },
    );
    let row_span = grid_axis_span(
        own.grid_row_start.as_deref(),
        own.grid_row_end.as_deref(),
        &rows,
        row_gap,
        if vertical { pl } else { pt },
        if vertical { pad[2] } else { pad[3] },
    );
    let (x_span, y_span) = if vertical {
        (row_span, col_span)
    } else {
        (col_span, row_span)
    };
    let (ax_off, aw) = x_span.unwrap_or((0.0, pad[2]));
    let (ay_off, ah) = y_span.unwrap_or((0.0, pad[3]));
    let (x_rev, y_rev) = cb_writing_starts_reversed(cb_st);
    let ax = if x_rev {
        pad[0] + pad[2] - ax_off - aw
    } else {
        pad[0] + ax_off
    };
    let ay = if y_rev {
        pad[1] + pad[3] - ay_off - ah
    } else {
        pad[1] + ay_off
    };
    [ax, ay, aw, ah]
}
