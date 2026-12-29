//! Multi-dirty-rect diffing, pairwise-disjoint coalescing, and structural SVG op
//! hashing for [`super::band_frame_diff`].

use diting_layout::svg::{SvgOp, TextAnchor};

use super::{BandDirtyKind, Hasher64, entry_eq, rects_intersect_u32, shift_rect};

/// Maximum single recycled RGBA8 buffer retained in [`super::BandDiffState`]
/// (16 MiB covers up to 1080×3800 RGBA without holding unbounded RSS).
const MAX_RECYCLED_RGBA_BYTES: usize = 16 * 1024 * 1024;

/// Retain the largest eligible RGBA buffer from a consumed [`BandDirtyKind`]
/// so subsequent frames reuse its allocation without musl `mmap`/`munmap` churn.
pub(super) fn recycle_kind_into(slot: &mut Option<Vec<u8>>, kind: BandDirtyKind) {
    let mut keep = |buf: Vec<u8>| {
        let cap = buf.capacity();
        if cap == 0 || cap > MAX_RECYCLED_RGBA_BYTES {
            return;
        }
        if slot.as_ref().is_none_or(|cur| cap > cur.capacity()) {
            *slot = Some(buf);
        }
    };
    match kind {
        BandDirtyKind::Unchanged | BandDirtyKind::GpuResident { .. } => {}
        BandDirtyKind::Full { rgba } | BandDirtyKind::SubRect { rgba, .. } => keep(rgba),
        BandDirtyKind::SubRects { rects } | BandDirtyKind::ScrollShift { strips: rects, .. } => {
            for r in rects {
                keep(r.rgba);
            }
        }
    }
}

/// Maximum disjoint dirty rectangles emitted per incremental frame before
/// coalescing the minimum-waste pair.
pub(super) const MAX_DIRTY_RECTS: usize = 8;

/// Coalesce disjoint rects separated by at most this many pixels when their
/// merged bounding box adds little wasted area (e.g. an element's old & new
/// positions during a short step move).
const NEAR_MERGE_GAP: u32 = 16;
const NEAR_MERGE_MAX_WASTE_PX: u64 = 8_192;

/// Lookahead window for order-preserving diff when item counts differ.
const DIFF_LOOKAHEAD: usize = 12;

/// Fast structural hash of `SvgOp` slice without `Debug` string formatting.
pub(super) fn hash_svg_ops(h: &mut Hasher64, ops: &[SvgOp]) {
    h.u64(ops.len() as u64);
    for op in ops {
        match op {
            SvgOp::Fill { polys, color } => {
                h.u64(1);
                h.color(*color);
                h.u64(polys.len() as u64);
                for poly in polys {
                    h.u64(poly.len() as u64);
                    for &(x, y) in poly {
                        h.f32s(&[x, y]);
                    }
                }
            }
            SvgOp::Stroke {
                poly,
                closed,
                width,
                dash,
                dash_offset,
                color,
            } => {
                h.u64(2);
                h.color(*color);
                h.bools(&[*closed, dash.is_some(), dash_offset.is_some()]);
                h.f32(*width);
                if let Some(d) = dash {
                    h.u64(d.len() as u64);
                    h.f32s(d);
                }
                if let Some(off) = dash_offset {
                    h.f32(*off);
                }
                h.u64(poly.len() as u64);
                for &(x, y) in poly {
                    h.f32s(&[x, y]);
                }
            }
            SvgOp::Text {
                content,
                x,
                y,
                anchor,
                font_size,
                bold,
                color,
            } => {
                h.u64(3);
                h.bytes(content.as_bytes());
                h.f32s(&[*x, *y, *font_size]);
                h.u64(match anchor {
                    TextAnchor::Start => 0,
                    TextAnchor::Middle => 1,
                    TextAnchor::End => 2,
                });
                h.bools(&[*bold]);
                h.color(*color);
            }
        }
    }
}

#[inline]
pub(super) fn rect_area(r: [u32; 4]) -> u64 {
    u64::from(r[2].saturating_sub(r[0])) * u64::from(r[3].saturating_sub(r[1]))
}

#[inline]
fn rect_union(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn push_viewport_rect(
    out: &mut Vec<[u32; 4]>,
    page_b: Option<[f32; 4]>,
    dx: f32,
    dy: f32,
    vp: (u32, u32),
    aa_margin: u32,
) {
    let Some(pb) = page_b else {
        return;
    };
    let (full_w, full_h) = vp;
    let (fw, fh) = (full_w as f32, full_h as f32);
    let s = shift_rect(pb, dx, dy);
    let (vx0, vy0, vx1, vy1) = (
        s[0].clamp(0.0, fw),
        s[1].clamp(0.0, fh),
        s[2].clamp(0.0, fw),
        s[3].clamp(0.0, fh),
    );
    if vx1 <= vx0 || vy1 <= vy0 {
        return;
    }
    let r = [
        (vx0.floor().max(0.0) as u32)
            .saturating_sub(aa_margin)
            .min(full_w),
        (vy0.floor().max(0.0) as u32)
            .saturating_sub(aa_margin)
            .min(full_h),
        (vx1.ceil().max(0.0) as u32)
            .saturating_add(aa_margin)
            .min(full_w),
        (vy1.ceil().max(0.0) as u32)
            .saturating_add(aa_margin)
            .min(full_h),
    ];
    if r[2] > r[0] && r[3] > r[1] {
        out.push(r);
    }
}

/// Collect viewport-clamped dirty rects only for paint items that actually
/// changed between `prev[prefix..prev.len()-suffix]` and
/// `new[prefix..new.len()-suffix]`.
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_changed_viewport_rects(
    prev: &[(u64, Option<[f32; 4]>)],
    new: &[(u64, Option<[f32; 4]>)],
    prefix: usize,
    suffix: usize,
    dx: f32,
    dy: f32,
    vp: (u32, u32),
    aa_margin: u32,
) -> Vec<[u32; 4]> {
    let pm = &prev[prefix..prev.len() - suffix];
    let nm = &new[prefix..new.len() - suffix];
    let mut out: Vec<[u32; 4]> = Vec::new();

    if pm.len() == nm.len() {
        for (a, b) in pm.iter().zip(nm.iter()) {
            if !entry_eq(a, b) {
                push_viewport_rect(&mut out, a.1, dx, dy, vp, aa_margin);
                push_viewport_rect(&mut out, b.1, dx, dy, vp, aa_margin);
            }
        }
        return out;
    }

    let (mut i, mut j) = (0usize, 0usize);
    while i < pm.len() && j < nm.len() {
        if entry_eq(&pm[i], &nm[j]) {
            i += 1;
            j += 1;
            continue;
        }
        let mut matched = false;
        for d in 1..=DIFF_LOOKAHEAD {
            if j + d < nm.len() && entry_eq(&pm[i], &nm[j + d]) {
                for item in &nm[j..j + d] {
                    push_viewport_rect(&mut out, item.1, dx, dy, vp, aa_margin);
                }
                j += d;
                matched = true;
                break;
            }
            if i + d < pm.len() && entry_eq(&pm[i + d], &nm[j]) {
                for item in &pm[i..i + d] {
                    push_viewport_rect(&mut out, item.1, dx, dy, vp, aa_margin);
                }
                i += d;
                matched = true;
                break;
            }
        }
        if !matched {
            push_viewport_rect(&mut out, pm[i].1, dx, dy, vp, aa_margin);
            push_viewport_rect(&mut out, nm[j].1, dx, dy, vp, aa_margin);
            i += 1;
            j += 1;
        }
    }
    for item in &pm[i..] {
        push_viewport_rect(&mut out, item.1, dx, dy, vp, aa_margin);
    }
    for item in &nm[j..] {
        push_viewport_rect(&mut out, item.1, dx, dy, vp, aa_margin);
    }
    out
}

fn should_coalesce(a: [u32; 4], b: [u32; 4]) -> bool {
    if rects_intersect_u32(a, b) {
        return true;
    }
    let gx = if a[2] < b[0] {
        b[0] - a[2]
    } else {
        a[0].saturating_sub(b[2])
    };
    let gy = if a[3] < b[1] {
        b[1] - a[3]
    } else {
        a[1].saturating_sub(b[3])
    };
    if gx <= NEAR_MERGE_GAP && gy <= NEAR_MERGE_GAP {
        let u = rect_union(a, b);
        return rect_area(u) <= rect_area(a) + rect_area(b) + NEAR_MERGE_MAX_WASTE_PX;
    }
    false
}

fn collapse_overlaps(rects: &mut Vec<[u32; 4]>, allow_near: bool) {
    let mut changed = true;
    while changed {
        changed = false;
        let mut i = 0;
        while i < rects.len() {
            let mut j = i + 1;
            while j < rects.len() {
                let merge = if allow_near {
                    should_coalesce(rects[i], rects[j])
                } else {
                    rects_intersect_u32(rects[i], rects[j])
                };
                if merge {
                    rects[i] = rect_union(rects[i], rects[j]);
                    rects.swap_remove(j);
                    changed = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
    }
}

/// Merge overlapping/nearby dirty rects and cap the result at `max_rects`
/// strictly pairwise-disjoint rectangles sorted top-to-bottom, left-to-right.
pub(super) fn coalesce_dirty_rects(mut rects: Vec<[u32; 4]>, max_rects: usize) -> Vec<[u32; 4]> {
    rects.retain(|r| r[2] > r[0] && r[3] > r[1]);
    if rects.len() <= 1 {
        return rects;
    }
    collapse_overlaps(&mut rects, true);
    let cap = max_rects.max(1);
    while rects.len() > cap {
        let mut best = (0usize, 1usize, u64::MAX);
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                let u = rect_union(rects[i], rects[j]);
                let waste = rect_area(u).saturating_sub(rect_area(rects[i]) + rect_area(rects[j]));
                if waste < best.2 {
                    best = (i, j, waste);
                }
            }
        }
        let (bi, bj, _) = best;
        rects[bi] = rect_union(rects[bi], rects[bj]);
        rects.swap_remove(bj);
        collapse_overlaps(&mut rects, false);
    }
    rects.sort_unstable_by_key(|r| (r[1], r[0], r[3], r[2]));
    rects
}
