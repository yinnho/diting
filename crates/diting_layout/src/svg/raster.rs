//! Scanline fill and polyline stroke rasterizers for compiled SVG ops.

use crate::paint::Canvas;

/// Even-odd scanline fill: per pixel row, sort the polygon crossings, pair
/// them, and emit one `fill_rect` run per pair — reusing the canvas's whole
/// clip-stack machinery instead of duplicating it.
pub(super) fn fill_even_odd(polys: &[Vec<(f32, f32)>], color: [u8; 4], out: &mut Canvas) {
    let mut edges: Vec<((f32, f32), (f32, f32))> = Vec::new();
    let (mut min_y, mut max_y) = (f64::MAX, f64::MIN);
    for poly in polys {
        if poly.len() < 3 {
            continue;
        }
        for i in 0..poly.len() {
            let a = poly[i];
            let b = poly[(i + 1) % poly.len()];
            if (a.1 - b.1).abs() > f32::EPSILON {
                edges.push((a, b));
                min_y = min_y.min(a.1 as f64).min(b.1 as f64);
                max_y = max_y.max(a.1 as f64).max(b.1 as f64);
            }
        }
    }
    if edges.is_empty() {
        return;
    }
    let y0 = (min_y.max(0.0).floor() as i64).max(0);
    let y1 = (max_y.ceil() as i64).min(out.height as i64);
    let mut xs: Vec<f64> = Vec::new();
    for gy in y0..y1 {
        let yc = gy as f64 + 0.5;
        xs.clear();
        for (a, b) in &edges {
            let (ay, by) = (a.1 as f64, b.1 as f64);
            let (lo, hi) = if ay < by { (ay, by) } else { (by, ay) };
            if yc >= lo && yc < hi {
                let t = (yc - ay) / (by - ay);
                xs.push(a.0 as f64 + t * (b.0 as f64 - a.0 as f64));
            }
        }
        xs.sort_by(|p, q| p.partial_cmp(q).unwrap_or(std::cmp::Ordering::Equal));
        let mut it = 0;
        while it + 1 < xs.len() {
            let run = (xs[it], xs[it + 1]);
            it += 2;
            let px0 = ((run.0 - 0.5).floor() + 1.0).max(0.0) as i64;
            let px1 = (run.1 - 0.5).ceil().min(out.width as f64) as i64;
            if px1 > px0 {
                out.fill_rect(px0, gy, px1 - px0, 1, color);
            }
        }
    }
}

fn segments_of(poly: &[(f32, f32)], closed: bool) -> Vec<((f32, f32), (f32, f32))> {
    let mut segs: Vec<((f32, f32), (f32, f32))> = poly.windows(2).map(|w| (w[0], w[1])).collect();
    if closed && poly.len() >= 2 {
        segs.push((poly[poly.len() - 1], poly[0]));
    }
    segs
}

/// On-distance runs of a dash pattern (odd-length patterns double up per
/// spec). Distance 0 is always "on".
fn dash_on_runs(poly: &[(f32, f32)], closed: bool, pattern: &[f32], phase: f32) -> Vec<(f32, f32)> {
    let mut pat: Vec<f32> = pattern.to_vec();
    if pat.len() % 2 == 1 {
        let orig = pat.clone();
        pat.extend(orig);
    }
    let total = polyline_length(poly, closed);
    let period: f32 = pat.iter().sum();
    if period <= 0.0 {
        return vec![(0.0, total)];
    }
    let phase = phase.rem_euclid(period);
    let mut idx = 0usize;
    let mut pat_pos = phase;
    while pat_pos >= pat[idx] && pat[idx] > 0.0 {
        pat_pos -= pat[idx];
        idx = (idx + 1) % pat.len();
    }
    let mut runs = Vec::new();
    let mut d = 0.0f32;
    let mut on_start: Option<f32> = if idx.is_multiple_of(2) {
        Some(0.0)
    } else {
        None
    };
    for (a, b) in segments_of(poly, closed) {
        let mut remain = (b.0 - a.0).hypot(b.1 - a.1);
        while remain > f32::EPSILON {
            let chunk = remain.min(pat[idx] - pat_pos);
            if idx.is_multiple_of(2) {
                on_start.get_or_insert(d);
            } else if let Some(s) = on_start.take() {
                runs.push((s, d));
            }
            d += chunk;
            pat_pos += chunk;
            remain -= chunk;
            if pat_pos >= pat[idx] - f32::EPSILON {
                idx = (idx + 1) % pat.len();
                pat_pos = 0.0;
            }
        }
    }
    if let Some(s) = on_start {
        runs.push((s, total));
    }
    runs
}

/// Stroke by stamping squares along the polyline every ~0.7px — works for
/// any angle, collapses to exact rect bands on axis-aligned segments.
/// Dashes carve the sample set into on-runs.
pub(super) fn stroke_polyline(
    poly: &[(f32, f32)],
    closed: bool,
    width: f32,
    dash: Option<&[f32]>,
    dash_offset: f32,
    color: [u8; 4],
    out: &mut Canvas,
) {
    if poly.len() < 2 {
        return;
    }
    let stamp_w = width.max(1.0);
    let half = stamp_w / 2.0;
    let size = stamp_w.ceil() as i64;
    let on_runs = dash.map(|pattern| dash_on_runs(poly, closed, pattern, dash_offset));
    let in_on = |d: f32| {
        on_runs
            .as_ref()
            .is_none_or(|runs| runs.iter().any(|&(a, b)| d >= a && d < b))
    };

    let mut d = 0.0f32;
    for (a, b) in segments_of(poly, closed) {
        let len = (b.0 - a.0).hypot(b.1 - a.1);
        if len <= 0.0 {
            continue;
        }
        let steps = ((len / 0.7).ceil() as i32).max(1);
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let dd = d + len * t;
            if in_on(dd) {
                let cx = a.0 + (b.0 - a.0) * t - half;
                let cy = a.1 + (b.1 - a.1) * t - half;
                out.fill_rect(cx.round() as i64, cy.round() as i64, size, size, color);
            }
        }
        d += len;
    }
}

pub(super) fn polyline_length(poly: &[(f32, f32)], closed: bool) -> f32 {
    segments_of(poly, closed)
        .iter()
        .map(|(a, b)| (b.0 - a.0).hypot(b.1 - a.1))
        .sum()
}
