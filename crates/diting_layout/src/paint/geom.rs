//! Pure 2D affine math, rounded-box / border-ring SDF containment, and
//! premultiplied gradient-stop interpolation — split from `paint/canvas.rs` to
//! keep the raster target under the god-file cap.

#[inline]
pub(super) fn clamp_radius(r: f32, half: f32) -> f32 {
    if r.is_finite() && half.is_finite() {
        r.clamp(0.0, half.max(0.0))
    } else {
        0.0
    }
}

#[inline]
pub(super) fn clamp_radii(r: (f32, f32), w: f32, h: f32) -> (f32, f32) {
    (clamp_radius(r.0, w / 2.0), clamp_radius(r.1, h / 2.0))
}

// --- 2D affine math (affine batch) — CSS matrix order throughout:
// [a, b, c, d, e, f] maps x' = a·x + c·y + e, y' = b·x + d·y + f. ---

/// Matrix product m∘n (apply n first, then m) in the CSS column convention —
/// the same composition the collect walk's Xf::compose and the parse-time
/// function-list accumulation use, in f64 for raster-side exactness.
pub(super) fn mat_mul(m: [f64; 6], n: [f64; 6]) -> [f64; 6] {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

/// Apply the map to a point.
pub(super) fn mat_apply(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

/// Inverse of the map, or None when the linear part is singular (a
/// degenerate scale collapses the plane to a line — nothing to rasterize).
pub(super) fn mat_inv(m: [f64; 6]) -> Option<[f64; 6]> {
    let det = m[0] * m[3] - m[1] * m[2];
    if !det.is_finite() || det.abs() < 1e-9 {
        return None;
    }
    let ia = m[3] / det;
    let ib = -m[1] / det;
    let ic = -m[2] / det;
    let id = m[0] / det;
    let inv = [
        ia,
        ib,
        ic,
        id,
        -(ia * m[4] + ic * m[5]),
        -(ib * m[4] + id * m[5]),
    ];
    inv.iter().all(|v| v.is_finite()).then_some(inv)
}

/// Canvas-space integer bbox of a local rect mapped through `m`: the four
/// mapped corners' union, floored/ceiled outward — a conservative superset
/// of the true mapped area (fill loops re-test every pixel anyway).
pub(super) fn mapped_bounds(m: [f64; 6], x: f64, y: f64, w: f64, h: f64) -> (i64, i64, i64, i64) {
    let (x0, y0) = mat_apply(m, x, y);
    let (x1, y1) = mat_apply(m, x + w, y);
    let (x2, y2) = mat_apply(m, x, y + h);
    let (x3, y3) = mat_apply(m, x + w, y + h);
    let xs = [x0, x1, x2, x3];
    let ys = [y0, y1, y2, y3];
    if !xs.iter().all(|v| v.is_finite()) || !ys.iter().all(|v| v.is_finite()) {
        return (0, 0, 0, 0);
    }
    (
        xs.iter().copied().fold(f64::MAX, f64::min).floor() as i64,
        ys.iter().copied().fold(f64::MAX, f64::min).floor() as i64,
        xs.iter().copied().fold(f64::MIN, f64::max).ceil() as i64,
        ys.iter().copied().fold(f64::MIN, f64::max).ceil() as i64,
    )
}

/// LOCAL-space rounded-rect containment (the affine twin of
/// `ClipShape::Rounded::accepts`): a pixel's inverse image lands in local
/// coordinates, where the same zone/ellipse corner test runs against the
/// rect's own radii (clamped to half the box per the CSS scale-down rule).
/// Zero radii degenerate to the plain rect test.
pub(super) fn rounded_contains(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    radii: [(f32, f32); 4],
    lx: f64,
    ly: f64,
) -> bool {
    if !(lx >= x && lx < x + w && ly >= y && ly < y + h) {
        return false;
    }
    let clamp = |r: (f32, f32)| {
        let (rx, ry) = clamp_radii(r, w as f32, h as f32);
        (rx as f64, ry as f64)
    };
    let (rx0, ry0) = clamp(radii[0]);
    let (rx1, ry1) = clamp(radii[1]);
    let (rx2, ry2) = clamp(radii[2]);
    let (rx3, ry3) = clamp(radii[3]);
    let centers = [
        (x + rx0, y + ry0),
        (x + w - rx1, y + ry1),
        (x + w - rx2, y + h - ry2),
        (x + rx3, y + h - ry3),
    ];
    let zone = if lx < centers[0].0 && ly < centers[0].1 {
        Some(0usize)
    } else if lx > centers[1].0 && ly < centers[1].1 {
        Some(1)
    } else if lx > centers[2].0 && ly > centers[2].1 {
        Some(2)
    } else if lx < centers[3].0 && ly > centers[3].1 {
        Some(3)
    } else {
        None
    };
    match zone {
        None => true,
        Some(i) => {
            let rxs = [rx0, rx1, rx2, rx3];
            let rys = [ry0, ry1, ry2, ry3];
            if rxs[i] <= 0.0 || rys[i] <= 0.0 {
                true
            } else {
                let dx = (lx - centers[i].0) / rxs[i];
                let dy = (ly - centers[i].1) / rys[i];
                dx * dx + dy * dy <= 1.0
            }
        }
    }
}

/// Rounded-box signed distance (iq's formula, box-shadow v1): negative
/// inside, zero on the edge, the distance in px outside. `b` is the
/// half-extent MINUS the corner radius, `r` the radius.
pub(super) fn sd_rounded_box(px: f64, py: f64, bx: f64, by: f64, r: f64) -> f64 {
    let qx = px.abs() - bx;
    let qy = py.abs() - by;
    let (ox, oy) = (qx.max(0.0), qy.max(0.0));
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

/// Per-quadrant corner radius (CSS order TL TR BR BL) as the mean of the
/// corner's (rx, ry): the SDF is circular, so an elliptical corner
/// approximates to its mean — uniform radii (the overwhelming case) are
/// exact. Quadrants read off the point's sign relative to the box center.
pub(super) fn shadow_corner_radius(radii: [(f32, f32); 4], qx: f64, qy: f64) -> f64 {
    let i = if qx < 0.0 && qy < 0.0 {
        0
    } else if qx >= 0.0 && qy < 0.0 {
        1
    } else if qx >= 0.0 && qy >= 0.0 {
        2
    } else {
        3
    };
    let mean = (f64::from(radii[i].0) + f64::from(radii[i].1)) / 2.0;
    if mean.is_finite() {
        mean.max(0.0)
    } else {
        0.0
    }
}

/// LOCAL-space border-ring containment (affine residuals batch): inside the
/// outer rounded box AND outside the widths-inset inner rounded box — the
/// CSS border shape. Inner radii shrink by the adjacent border widths per
/// corner (TL: left/top, TR: right/top, …), floored at 0 — the corner-box
/// approximation every raster browser uses. A degenerate inner box (the
/// border thicker than the box on an axis) leaves a solid fill. Zero radii
/// degenerate to the plain square ring.
#[allow(clippy::too_many_arguments)]
pub(super) fn border_ring_contains(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    widths: [f32; 4],
    radii: [(f32, f32); 4],
    lx: f64,
    ly: f64,
) -> bool {
    let [t, r, b, l] = widths;
    if !rounded_contains(x, y, w, h, radii, lx, ly) {
        return false;
    }
    let (ix, iy) = (x + l as f64, y + t as f64);
    let (iw, ih) = (
        (w - l as f64 - r as f64).max(0.0),
        (h - t as f64 - b as f64).max(0.0),
    );
    if iw <= 0.0 || ih <= 0.0 {
        return true;
    }
    let inner_radii = [
        ((radii[0].0 - l).max(0.0), (radii[0].1 - t).max(0.0)),
        ((radii[1].0 - r).max(0.0), (radii[1].1 - t).max(0.0)),
        ((radii[2].0 - r).max(0.0), (radii[2].1 - b).max(0.0)),
        ((radii[3].0 - l).max(0.0), (radii[3].1 - b).max(0.0)),
    ];
    !rounded_contains(ix, iy, iw, ih, inner_radii, lx, ly)
}

/// Gradient stop color at position `t` (0..1). Stops are ascending; `t`
/// outside the list clamps to the end stops. The ramp scan uses a strict
/// upper bound, so a shared position (hard line, `blue 50%, green 50%`)
/// falls through to the next ramp and the LATER stop's color owns the
/// line itself — Chrome's behavior at the discontinuity.
pub(crate) fn gradient_stop_color(stops: &[(f32, [u8; 4])], t: f32) -> [u8; 4] {
    if stops.is_empty() {
        return [0, 0, 0, 0];
    }
    if !t.is_finite() || t <= stops[0].0 {
        return stops[0].1;
    }
    let last = stops.len() - 1;
    if t >= stops[last].0 {
        return stops[last].1;
    }
    // `stops` is sorted ascending: `partition_point(|&(p, _)| p <= t)` yields
    // the first index strictly greater than `t` in O(log n), preserving the
    // hard-line semantics where duplicate positions select the later stop.
    let hi = stops.partition_point(|&(p, _)| p <= t);
    if hi == 0 {
        return stops[0].1;
    }
    if hi >= stops.len() {
        return stops[last].1;
    }
    let (p0, c0) = stops[hi - 1];
    let (p1, c1) = stops[hi];
    let span = p1 - p0;
    if !span.is_finite() || span <= 0.0 {
        return c0;
    }
    let k = ((t - p0) / span).clamp(0.0, 1.0);
    lerp_premultiplied(c0, c1, k)
}

/// Interpolate two straight-alpha colors at `k` in premultiplied space:
/// premultiply both endpoints, lerp, un-premultiply by the lerped alpha.
/// A straight lerp of rgba() midpoints drags transparent colors toward
/// gray (rgba(255,0,0,0)→rgba(0,0,255,255) at 0.5 would come out purple).
pub(super) fn lerp_premultiplied(a: [u8; 4], b: [u8; 4], k: f32) -> [u8; 4] {
    let out_a = a[3] as f32 + (b[3] as f32 - a[3] as f32) * k;
    if out_a <= 0.0 {
        return [0, 0, 0, 0];
    }
    let ch = |x: u8, y: u8| {
        let px = x as f32 * a[3] as f32 / 255.0;
        let py = y as f32 * b[3] as f32 / 255.0;
        ((px + (py - px) * k) * 255.0 / out_a)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [
        ch(a[0], b[0]),
        ch(a[1], b[1]),
        ch(a[2], b[2]),
        out_a.round().clamp(0.0, 255.0) as u8,
    ]
}
