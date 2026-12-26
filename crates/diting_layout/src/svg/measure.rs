//! 批240 / obscura#1100: SVGGeometryElement measurement — the engine behind
//! `getTotalLength` / `getPointAtLength` (split from svg.rs so the parent
//! rides under the layering audit's god-file ratchet cap; text/wrap.rs
//! precedent). Pure geometry on user-unit path data: no DOM, no styles.

/// Streaming cursor over SVG path `d` data — parses commands, numbers, and
/// 1-bit arc flags (`'0'` | `'1'`) directly so glued forms like `"M0,0L100,0"`
/// and compact arc flags like `"a7 7 0 0014 0"` or `"a5 5 0 0110 0"` parse
/// strictly per the W3C SVG path grammar.
struct PathCursor<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> PathCursor<'a> {
    fn new(s: &'a str) -> Self {
        Self { s, pos: 0 }
    }

    fn skip_ws_comma(&mut self) {
        while let Some(c) = self.s[self.pos..].chars().next() {
            if c == ',' || c.is_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.s.len()
    }

    fn take_cmd(&mut self) -> Option<char> {
        self.skip_ws_comma();
        let b = *self.s.as_bytes().get(self.pos)?;
        if b.is_ascii_alphabetic() {
            self.pos += 1;
            Some(b as char)
        } else {
            None
        }
    }

    fn take_flag(&mut self) -> Option<bool> {
        self.skip_ws_comma();
        let b = *self.s.as_bytes().get(self.pos)?;
        match b {
            b'0' => {
                self.pos += 1;
                Some(false)
            }
            b'1' => {
                self.pos += 1;
                Some(true)
            }
            _ => None,
        }
    }

    fn take_num(&mut self) -> Option<f32> {
        self.skip_ws_comma();
        let bytes = self.s.as_bytes();
        let start = self.pos;
        let mut i = start;
        if i < bytes.len() && (bytes[i] == b'-' || bytes[i] == b'+') {
            i += 1;
        }
        let mut seen_dot = false;
        let mut seen_digit = false;
        while i < bytes.len() {
            match bytes[i] {
                b'0'..=b'9' => {
                    seen_digit = true;
                    i += 1;
                }
                b'.' if !seen_dot => {
                    seen_dot = true;
                    i += 1;
                }
                b'e' | b'E' if seen_digit => {
                    let mut j = i + 1;
                    if j < bytes.len() && (bytes[j] == b'-' || bytes[j] == b'+') {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j].is_ascii_digit() {
                        i = j;
                        while i < bytes.len() && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                    break;
                }
                _ => break,
            }
        }
        if !seen_digit {
            return None;
        }
        let v = self.s[start..i].parse::<f32>().ok()?;
        if !v.is_finite() {
            return None;
        }
        self.pos = i;
        Some(v)
    }
}

/// Convert an SVG elliptical arc from `p1` to `p2` into `<= 90°` cubic Bézier
/// segments per W3C SVG 1.1 Appendix F.6.5 / F.6.6 (endpoint-to-center
/// parameterization + out-of-range radii correction).
#[allow(clippy::too_many_arguments)]
fn emit_arc(
    p1: (f32, f32),
    rx_in: f32,
    ry_in: f32,
    phi_deg: f32,
    large_arc: bool,
    sweep: bool,
    p2: (f32, f32),
    emit: &mut impl FnMut(PathCmd),
) {
    // F.6.2: identical endpoints omit the arc segment entirely.
    if p1 == p2 {
        return;
    }
    // F.6.6 step 1: zero radius degrades to a straight line.
    if rx_in == 0.0 || ry_in == 0.0 {
        emit(PathCmd::Line(p1, p2));
        return;
    }
    let (x1, y1) = (p1.0 as f64, p1.1 as f64);
    let (x2, y2) = (p2.0 as f64, p2.1 as f64);
    // F.6.6 step 2: ensure radii are positive.
    let mut rx = (rx_in as f64).abs();
    let mut ry = (ry_in as f64).abs();
    let phi = ((phi_deg as f64) % 360.0).to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();

    // F.6.5.1: compute (x1', y1').
    let dx2 = (x1 - x2) * 0.5;
    let dy2 = (y1 - y2) * 0.5;
    let x1p = cos_phi * dx2 + sin_phi * dy2;
    let y1p = -sin_phi * dx2 + cos_phi * dy2;

    // F.6.6 step 3: scale radii up when they are too small to span (p1, p2).
    let mut u = x1p / rx;
    let mut v = y1p / ry;
    let mut d = u * u + v * v;
    if d > 1.0 {
        let scale = d.sqrt();
        rx *= scale;
        ry *= scale;
        u /= scale;
        v /= scale;
        d = 1.0;
    }
    if d <= 1e-30 || !d.is_finite() || !rx.is_finite() || !ry.is_finite() {
        emit(PathCmd::Line(p1, p2));
        return;
    }

    // F.6.5.2: compute (cx', cy') using normalized (1 - d) / d to avoid r^4 overflow.
    let sign = if large_arc == sweep { -1.0 } else { 1.0 };
    let coef = sign * ((1.0 - d).max(0.0) / d).sqrt();
    let cxp = coef * rx * v;
    let cyp = -coef * ry * u;

    // F.6.5.3: compute center (cx, cy).
    let cx = cos_phi * cxp - sin_phi * cyp + (x1 + x2) * 0.5;
    let cy = sin_phi * cxp + cos_phi * cyp + (y1 + y2) * 0.5;

    // F.6.5.4-F.6.5.6: start angle theta1 and sweep delta dtheta.
    let ux = u - coef * v;
    let uy = v + coef * u;
    let vx = -u - coef * v;
    let vy = -v + coef * u;
    let theta1 = uy.atan2(ux);
    let mut dtheta = (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= std::f64::consts::TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += std::f64::consts::TAU;
    }

    // Split into <= 90° cubic Bézier segments with exact tangent/midpoint fit.
    let segs = (dtheta.abs() / std::f64::consts::FRAC_PI_2).ceil().max(1.0) as usize;
    let delta = dtheta / segs as f64;
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

    let map_pt = |px: f64, py: f64| -> (f64, f64) {
        (
            cx + cos_phi * rx * px - sin_phi * ry * py,
            cy + sin_phi * rx * px + cos_phi * ry * py,
        )
    };
    let map_vec = |tx: f64, ty: f64| -> (f64, f64) {
        (
            cos_phi * rx * tx - sin_phi * ry * ty,
            sin_phi * rx * tx + cos_phi * ry * ty,
        )
    };

    let mut cur_pt = (x1, y1);
    for k in 0..segs {
        let a1 = theta1 + k as f64 * delta;
        let a2 = a1 + delta;
        let (s1, c1_ang) = a1.sin_cos();
        let (s2, c2_ang) = a2.sin_cos();
        let next_pt = if k + 1 == segs {
            (x2, y2)
        } else {
            map_pt(c2_ang, s2)
        };
        let d1 = map_vec(-s1, c1_ang);
        let d2 = map_vec(-s2, c2_ang);
        let ctrl1 = (cur_pt.0 + alpha * d1.0, cur_pt.1 + alpha * d1.1);
        let ctrl2 = (next_pt.0 - alpha * d2.0, next_pt.1 - alpha * d2.1);
        let p0_f = (cur_pt.0 as f32, cur_pt.1 as f32);
        let c1_f = (ctrl1.0 as f32, ctrl1.1 as f32);
        let c2_f = (ctrl2.0 as f32, ctrl2.1 as f32);
        let p1_f = (next_pt.0 as f32, next_pt.1 as f32);
        if p0_f.0.is_finite()
            && p0_f.1.is_finite()
            && c1_f.0.is_finite()
            && c1_f.1.is_finite()
            && c2_f.0.is_finite()
            && c2_f.1.is_finite()
            && p1_f.0.is_finite()
            && p1_f.1.is_finite()
        {
            emit(PathCmd::Cubic {
                p0: p0_f,
                c1: c1_f,
                c2: c2_f,
                p1: p1_f,
                from_quad: false,
            });
        } else {
            emit(PathCmd::Line(p1, p2));
            return;
        }
        cur_pt = next_pt;
    }
}

// ---------------------------------------------------------------------------
// 批240 / obscura#1100: SVGGeometryElement measurement (getTotalLength /
// getPointAtLength). Chrome reads these off SkPathMeasure (blink
// Path::length → SkPathMeasure(resScale 1)), a chord-subdivision measure —
// so neither the analytic perimeter nor a kappa-bezier approximation
// reproduces the numbers: circle r=25 reads 156.0674 (not 2πr=157.0796),
// rounded 100×50 rx=10 reads 282.427. The implementation mirrors what the
// measure actually does, per shape family:
//
// - ovals (circle/ellipse/rounded-rect corners): Skia stores them as
//   rational quadratics (conics, weight √2/2 — an EXACT quarter ellipse) and
//   measures by recursive halving with the Chebyshev curvature gate
//   (tolerance 0.5), accumulating endpoint-to-endpoint chords. Ported
//   verbatim below (`compute_conic`); validated against Chrome to ~1e-5.
// - explicit `d` beziers: Chrome's own measure runs finer than the
//   published algorithm (160.7157 vs its chord value 160.5687 for probe p2),
//   so the exact chord table is unreproducible — GL8 analytic quadrature
//   lands within 0.02 of Chrome on every probe, the tighter bound.
// ---------------------------------------------------------------------------

/// One measurable path segment. Arcs in `d` convert to `<= 90°` cubic Béziers;
/// ovals arrive as Skia's exact conic quarters with their precomputed chord spans.
enum MeasSeg {
    Line([f32; 4]),
    Cubic([f32; 8]),
    Conic {
        /// p0, control, p1 (x,y pairs).
        pts: [f32; 6],
        /// Rational weight (√2/2 for a quarter ellipse).
        w: f32,
        /// Skia's accepted chord spans, in order (see [`compute_conic`]).
        spans: Vec<ConicSpan>,
    },
}

/// One accepted span of the conic chord measure: end parameter (Skia's
/// integer t-space rescaled to 0..1) and the chord's own length.
struct ConicSpan {
    t1: f32,
    len: f32,
}

/// 8-node Gauss–Legendre nodes/weights on [-1, 1] — published constants;
/// f32 can't hold the digits but rounding them would drift the quadrature.
#[allow(clippy::excessive_precision)]
const GL8_X: [f32; 8] = [
    -0.9602898564975363,
    -0.7966664774136267,
    -0.5255324099163290,
    -0.1834346424956498,
    0.1834346424956498,
    0.5255324099163290,
    0.7966664774136267,
    0.9602898564975363,
];
#[allow(clippy::excessive_precision)]
const GL8_W: [f32; 8] = [
    0.1012285362903763,
    0.2223810344533745,
    0.3137066458778873,
    0.3626837833783620,
    0.3626837833783620,
    0.3137066458778873,
    0.2223810344533745,
    0.1012285362903763,
];

/// The kappa constant is gone with the cubic approximation: ovals arrive as
/// exact rational quadratics instead. Skia's measure parameters, verbatim
/// from SkContourMeasure.cpp:
const K_MAX_T: i32 = 0x3FFF_FFFF;
/// CHEAP_DIST_LIMIT (SK_Scalar1/2) at the default resScale 1.
const CHEAP_DIST_LIMIT: f32 = 0.5;
const MAX_RECURSION_DEPTH: i32 = 8;
/// Rational weight of an exact quarter ellipse (cos 45°).
const QUARTER_W: f32 = std::f32::consts::FRAC_1_SQRT_2;

fn t_to_f(t: i32) -> f32 {
    t as f32 * (1.0 / K_MAX_T as f32)
}

/// `tspan_big_enough`: tspan >> 10 != 0.
fn tspan_big_enough(tspan: i32) -> bool {
    (tspan >> 10) != 0
}

/// Rational-quadratic evaluation (SkConic::evalAt): B(t) with basis weights
/// (u², 2uw t, t²) normalized by their sum.
fn conic_eval(p: &[f32; 6], w: f32, t: f32) -> (f32, f32) {
    let u = 1.0 - t;
    let (b0, b1, b2) = (u * u, 2.0 * u * t * w, t * t);
    let s = b0 + b1 + b2;
    (
        (b0 * p[0] + b1 * p[2] + b2 * p[4]) / s,
        (b0 * p[1] + b1 * p[3] + b2 * p[5]) / s,
    )
}

impl MeasSeg {
    fn eval(&self, t: f32) -> (f32, f32) {
        match self {
            MeasSeg::Line([x0, y0, x1, y1]) => (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t),
            MeasSeg::Cubic(p) => {
                let (p0, p1, p2, p3) = ((p[0], p[1]), (p[2], p[3]), (p[4], p[5]), (p[6], p[7]));
                let mt = 1.0 - t;
                let (a, b, c, d) = (mt * mt * mt, 3.0 * mt * mt * t, 3.0 * mt * t * t, t * t * t);
                (
                    a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0,
                    a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1,
                )
            }
            MeasSeg::Conic { pts, w, .. } => conic_eval(pts, *w, t),
        }
    }

    /// Cubic derivative for the GL8 integrand (conics never integrate —
    /// their spans carry the measured length already).
    fn derivative(&self, t: f32) -> (f32, f32) {
        match self {
            MeasSeg::Line([x0, y0, x1, y1]) => (x1 - x0, y1 - y0),
            MeasSeg::Cubic(p) => {
                let (p0, p1, p2, p3) = ((p[0], p[1]), (p[2], p[3]), (p[4], p[5]), (p[6], p[7]));
                let mt = 1.0 - t;
                (
                    3.0 * mt * mt * (p1.0 - p0.0)
                        + 6.0 * mt * t * (p2.0 - p1.0)
                        + 3.0 * t * t * (p3.0 - p2.0),
                    3.0 * mt * mt * (p1.1 - p0.1)
                        + 6.0 * mt * t * (p2.1 - p1.1)
                        + 3.0 * t * t * (p3.1 - p2.1),
                )
            }
            MeasSeg::Conic { .. } => (0.0, 0.0),
        }
    }

    /// Arc length: lines and conics sum exact chords, cubics integrate via
    /// 8-node Gauss–Legendre quadrature of ∫|B'(t)|dt (see the section doc —
    /// Chrome's own cubic measure runs finer than its published chord
    /// algorithm, so the analytic integral is the tighter match).
    fn length(&self) -> f32 {
        match self {
            MeasSeg::Line([x0, y0, x1, y1]) => ((x1 - x0).hypot(y1 - y0)).max(0.0),
            MeasSeg::Cubic(_) => {
                let mut sum = 0.0f32;
                for (x, w) in GL8_X.iter().zip(GL8_W.iter()) {
                    let t = 0.5 * (x + 1.0);
                    let (dx, dy) = self.derivative(t);
                    sum += w * dx.hypot(dy);
                }
                (sum * 0.5).max(0.0)
            }
            MeasSeg::Conic { spans, .. } => spans.iter().map(|s| s.len).sum(),
        }
    }

    /// Knot table for arc-length inversion: (t, local length) pairs, first
    /// entry (0, 0), last entry t = 1. Lines are exact with two knots;
    /// cubics sample uniformly and rescale so the last knot equals the GL8
    /// exact length; conics use Skia's own span boundaries, whose cumulative
    /// chords ARE the measured length.
    fn knots(&self) -> Vec<(f32, f32)> {
        match self {
            MeasSeg::Line(..) => vec![(0.0, 0.0), (1.0, self.length())],
            MeasSeg::Cubic(_) => {
                let mut ks = Vec::with_capacity(NKNOTS + 1);
                ks.push((0.0, 0.0));
                let mut prev = self.eval(0.0);
                let mut acc = 0.0f32;
                for k in 1..=NKNOTS {
                    let t = k as f32 / NKNOTS as f32;
                    let p = self.eval(t);
                    acc += (p.0 - prev.0).hypot(p.1 - prev.1);
                    ks.push((t, acc));
                    prev = p;
                }
                if acc > 0.0 {
                    let scale = self.length() / acc;
                    for e in ks.iter_mut().skip(1) {
                        e.1 *= scale;
                    }
                }
                ks
            }
            MeasSeg::Conic { spans, .. } => {
                let mut ks = Vec::with_capacity(spans.len() + 1);
                ks.push((0.0, 0.0));
                let mut cum = 0.0f32;
                for s in spans {
                    cum += s.len;
                    ks.push((s.t1, cum));
                }
                ks
            }
        }
    }
}

/// A measured path: segments plus knot tables for arc-length inversion.
pub struct PathMeasure {
    segs: Vec<MeasSeg>,
    /// Absolute arc length at the START of each segment.
    starts: Vec<f32>,
    /// Per-segment knot tables ([`MeasSeg::knots`]) for distance→t inversion.
    knots: Vec<Vec<(f32, f32)>>,
    total: f32,
}

const NKNOTS: usize = 24;

impl PathMeasure {
    pub fn total(&self) -> f32 {
        self.total
    }

    /// Point at arc length `target` (Chrome clamps: <0 → start, >total →
    /// end). Within a segment the distance maps to t proportionally across
    /// the knot intervals and the curve is EVALUATED at that t — Skia's
    /// distanceToSegment + compute_pos_tan semantics, so returned points sit
    /// on the curve, not on the measuring chords.
    pub fn point_at(&self, target: f32) -> (f32, f32) {
        if self.segs.is_empty() || !self.total.is_finite() || self.total < 0.0 {
            return (0.0, 0.0);
        }
        let target = if target.is_finite() {
            target.clamp(0.0, self.total)
        } else {
            0.0
        };
        // Find the segment owning this arc length.
        let mut seg_idx = self.segs.len() - 1;
        for (i, s) in self.starts.iter().enumerate() {
            if *s > target {
                seg_idx = i.saturating_sub(1);
                break;
            }
        }
        let ks = &self.knots[seg_idx];
        let into = target - self.starts[seg_idx];
        // Find the knot interval, then interpolate t and evaluate the curve
        // at it (evaluating beats lerp-ing the sample points).
        let mut k = 0usize;
        while k + 1 < ks.len() && ks[k + 1].1 < into {
            k += 1;
        }
        let (t0, l0) = ks[k];
        let (t1, l1) = ks[(k + 1).min(ks.len() - 1)];
        let frac = if l1 > l0 {
            ((into - l0) / (l1 - l0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.segs[seg_idx].eval((t0 + (t1 - t0) * frac).clamp(0.0, 1.0))
    }
}

/// Parsed SVG path command stream shared by [`super::parse_path`] (paint) and
/// [`parse_path_measure`] (geometry measurement). `Q` is lifted to its exact
/// equivalent cubic (`from_quad: true` lets the flattener keep 12 vs 16 steps).
pub(super) enum PathCmd {
    Move((f32, f32)),
    Line((f32, f32), (f32, f32)),
    Cubic {
        p0: (f32, f32),
        c1: (f32, f32),
        c2: (f32, f32),
        p1: (f32, f32),
        from_quad: bool,
    },
    Close((f32, f32), (f32, f32)),
}

/// Walk SVG path `d` commands (relative commands resolved against current
/// point, implicit M-tail pairs promoted to L, Q lifted to exact cubic, A/a
/// elliptical arcs converted to `<= 90°` cubics per SVG 1.1 Appendix F.6).
pub(super) fn walk_path(d: &str, mut emit: impl FnMut(PathCmd)) {
    let mut cursor = PathCursor::new(d);
    let mut cur = (0.0f32, 0.0f32);
    let mut start = cur;
    let mut cmd = ' ';
    loop {
        cursor.skip_ws_comma();
        if cursor.is_eof() {
            break;
        }
        if let Some(c) = cursor.take_cmd() {
            cmd = c;
            if cmd == 'Z' || cmd == 'z' {
                emit(PathCmd::Close(cur, start));
                cur = start;
            }
            continue;
        }
        if cmd == 'Z' || cmd == 'z' {
            break; // numbers after a lone Z: malformed, stop
        }
        let rel = cmd.is_ascii_lowercase();
        let resolve = |cur: (f32, f32), x: f32, y: f32| {
            if rel { (cur.0 + x, cur.1 + y) } else { (x, y) }
        };
        match cmd.to_ascii_uppercase() {
            'M' => {
                let (Some(x), Some(y)) = (cursor.take_num(), cursor.take_num()) else {
                    break;
                };
                cur = resolve(cur, x, y);
                start = cur;
                emit(PathCmd::Move(cur));
                // Subsequent implicit pairs are LineTos.
                cmd = if rel { 'l' } else { 'L' };
            }
            'L' => {
                let (Some(x), Some(y)) = (cursor.take_num(), cursor.take_num()) else {
                    break;
                };
                let prev = cur;
                cur = resolve(cur, x, y);
                emit(PathCmd::Line(prev, cur));
            }
            'H' => {
                let Some(x) = cursor.take_num() else { break };
                let prev = cur;
                cur.0 = if rel { cur.0 + x } else { x };
                emit(PathCmd::Line(prev, cur));
            }
            'V' => {
                let Some(y) = cursor.take_num() else { break };
                let prev = cur;
                cur.1 = if rel { cur.1 + y } else { y };
                emit(PathCmd::Line(prev, cur));
            }
            'Q' => {
                let (Some(qx), Some(qy), Some(x), Some(y)) = (
                    cursor.take_num(),
                    cursor.take_num(),
                    cursor.take_num(),
                    cursor.take_num(),
                ) else {
                    break;
                };
                let q = resolve(cur, qx, qy);
                let end = resolve(cur, x, y);
                // Exact quadratic→cubic control lift: C1 = P0+⅔(Q−P0), C2 = P1+⅔(Q−P1).
                let c1 = (
                    cur.0 + (2.0 / 3.0) * (q.0 - cur.0),
                    cur.1 + (2.0 / 3.0) * (q.1 - cur.1),
                );
                let c2 = (
                    end.0 + (2.0 / 3.0) * (q.0 - end.0),
                    end.1 + (2.0 / 3.0) * (q.1 - end.1),
                );
                emit(PathCmd::Cubic {
                    p0: cur,
                    c1,
                    c2,
                    p1: end,
                    from_quad: true,
                });
                cur = end;
            }
            'C' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x3), Some(y3)) = (
                    cursor.take_num(),
                    cursor.take_num(),
                    cursor.take_num(),
                    cursor.take_num(),
                    cursor.take_num(),
                    cursor.take_num(),
                ) else {
                    break;
                };
                let c1 = resolve(cur, x1, y1);
                let c2 = resolve(cur, x2, y2);
                let end = resolve(cur, x3, y3);
                emit(PathCmd::Cubic {
                    p0: cur,
                    c1,
                    c2,
                    p1: end,
                    from_quad: false,
                });
                cur = end;
            }
            'A' => {
                let (
                    Some(rx),
                    Some(ry),
                    Some(x_rot),
                    Some(large_arc),
                    Some(sweep),
                    Some(x),
                    Some(y),
                ) = (
                    cursor.take_num(),
                    cursor.take_num(),
                    cursor.take_num(),
                    cursor.take_flag(),
                    cursor.take_flag(),
                    cursor.take_num(),
                    cursor.take_num(),
                )
                else {
                    break;
                };
                let prev = cur;
                cur = resolve(cur, x, y);
                emit_arc(prev, rx, ry, x_rot, large_arc, sweep, cur, &mut emit);
            }
            _ => break,
        }
    }
}

/// `d` attribute → measurement segments (identity transform — getTotalLength
/// is defined in user units, before viewBox/element transforms).
fn parse_path_measure(d: &str) -> Vec<MeasSeg> {
    let mut segs: Vec<MeasSeg> = Vec::new();
    walk_path(d, |cmd| match cmd {
        PathCmd::Move(_) => {}
        PathCmd::Line(a, b) | PathCmd::Close(a, b) => {
            if a != b {
                segs.push(MeasSeg::Line([a.0, a.1, b.0, b.1]));
            }
        }
        PathCmd::Cubic { p0, c1, c2, p1, .. } => {
            segs.push(MeasSeg::Cubic([
                p0.0, p0.1, c1.0, c1.1, c2.0, c2.1, p1.0, p1.1,
            ]));
        }
    });
    segs
}

/// Skia's conic measure, verbatim: recurse by halving the INTEGER t-domain
/// ([0, kMaxTValue]), gating on recursion depth, tspan size, and the
/// Chebyshev deviation of the curve's t-midpoint from the chord midpoint;
/// accepted spans accumulate endpoint-to-endpoint CHORD lengths. Evaluating
/// the original conic at the half-t (instead of chopping it) yields the same
/// point sequence Skia's rational de Casteljau chop produces.
#[allow(clippy::too_many_arguments)] // Skia's own signature, verbatim
fn compute_conic(
    pts: &[f32; 6],
    w: f32,
    mint: i32,
    minpt: (f32, f32),
    maxt: i32,
    maxpt: (f32, f32),
    depth: i32,
    spans: &mut Vec<ConicSpan>,
) {
    let halft = (mint + maxt) >> 1;
    let halfpt = conic_eval(pts, w, t_to_f(halft));
    let mid_chord = ((minpt.0 + maxpt.0) * 0.5, (minpt.1 + maxpt.1) * 0.5);
    let too_curvy = (halfpt.0 - mid_chord.0)
        .abs()
        .max((halfpt.1 - mid_chord.1).abs())
        > CHEAP_DIST_LIMIT;
    if depth < MAX_RECURSION_DEPTH && tspan_big_enough(maxt - mint) && too_curvy {
        compute_conic(pts, w, mint, minpt, halft, halfpt, depth + 1, spans);
        compute_conic(pts, w, halft, halfpt, maxt, maxpt, depth + 1, spans);
    } else {
        spans.push(ConicSpan {
            t1: t_to_f(maxt),
            len: (maxpt.0 - minpt.0).hypot(maxpt.1 - minpt.1),
        });
    }
}

/// One measured conic segment: p0 → p1 with control c (a quarter-ellipse
/// arc when c is the corner point and w = √2/2 — the exact rational form).
fn conic_seg(p0: (f32, f32), c: (f32, f32), p1: (f32, f32)) -> MeasSeg {
    let pts = [p0.0, p0.1, c.0, c.1, p1.0, p1.1];
    let mut spans = Vec::new();
    compute_conic(&pts, QUARTER_W, 0, p0, K_MAX_T, p1, 0, &mut spans);
    MeasSeg::Conic {
        pts,
        w: QUARTER_W,
        spans,
    }
}

/// Build a [`PathMeasure`] for a geometry element: `tag` + a raw attribute
/// reader. `None` for non-geometry tags (the caller reports 0 like Chrome's
/// missing-method posture).
pub fn build_path_measure(tag: &str, attr: &dyn Fn(&str) -> Option<String>) -> Option<PathMeasure> {
    let f = |name: &str, default: f32| -> f32 {
        attr(name)
            .and_then(|v| v.trim().parse::<f32>().ok().filter(|n| n.is_finite()))
            .unwrap_or(default)
    };
    let segs: Vec<MeasSeg> = match tag {
        "path" => parse_path_measure(attr("d").as_deref().unwrap_or("")),
        "line" => {
            let (x1, y1) = (f("x1", 0.0), f("y1", 0.0));
            let (x2, y2) = (f("x2", 0.0), f("y2", 0.0));
            vec![MeasSeg::Line([x1, y1, x2, y2])]
        }
        "rect" => {
            let (x, y, w, h) = (f("x", 0.0), f("y", 0.0), f("width", 0.0), f("height", 0.0));
            if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
                Vec::new()
            } else {
                let mut rx = f("rx", 0.0);
                let mut ry = f("ry", 0.0);
                if rx <= 0.0 && ry > 0.0 {
                    rx = ry;
                }
                if ry <= 0.0 && rx > 0.0 {
                    ry = rx;
                }
                rx = if rx.is_finite() {
                    rx.clamp(0.0, w / 2.0)
                } else {
                    0.0
                };
                ry = if ry.is_finite() {
                    ry.clamp(0.0, h / 2.0)
                } else {
                    0.0
                };
                let mut segs = Vec::new();
                let push_line = |segs: &mut Vec<MeasSeg>, a: (f32, f32), b: (f32, f32)| {
                    if a != b {
                        segs.push(MeasSeg::Line([a.0, a.1, b.0, b.1]));
                    }
                };
                if rx <= 0.0 || ry <= 0.0 {
                    // Square corners: 4 lines (degenerate edges drop like Chrome).
                    push_line(&mut segs, (x, y), (x + w, y));
                    push_line(&mut segs, (x + w, y), (x + w, y + h));
                    push_line(&mut segs, (x + w, y + h), (x, y + h));
                    push_line(&mut segs, (x, y + h), (x, y));
                } else {
                    // Top edge → TR corner → right edge → BR corner → bottom →
                    // BL corner → left → TL corner (closes at the start point).
                    // Corner arcs are exact quarter-ellipse conics (Skia's own
                    // rRect form) with the control at the outer rect corner.
                    segs.push(MeasSeg::Line([x + rx, y, x + w - rx, y]));
                    segs.push(conic_seg((x + w - rx, y), (x + w, y), (x + w, y + ry)));
                    segs.push(MeasSeg::Line([x + w, y + ry, x + w, y + h - ry]));
                    segs.push(conic_seg(
                        (x + w, y + h - ry),
                        (x + w, y + h),
                        (x + w - rx, y + h),
                    ));
                    segs.push(MeasSeg::Line([x + w - rx, y + h, x + rx, y + h]));
                    segs.push(conic_seg((x + rx, y + h), (x, y + h), (x, y + h - ry)));
                    segs.push(MeasSeg::Line([x, y + h - ry, x, y + ry]));
                    segs.push(conic_seg((x, y + ry), (x, y), (x + rx, y)));
                }
                segs
            }
        }
        "circle" => {
            let (cx, cy, r) = (f("cx", 0.0), f("cy", 0.0), f("r", 0.0));
            circle_ish(cx, cy, r, r)
        }
        "ellipse" => {
            let (cx, cy) = (f("cx", 0.0), f("cy", 0.0));
            circle_ish(cx, cy, f("rx", 0.0), f("ry", 0.0))
        }
        "polyline" | "polygon" => {
            let pts = poly_points(attr("points").as_deref().unwrap_or(""));
            let mut segs: Vec<MeasSeg> = Vec::new();
            for w in pts.windows(2) {
                segs.push(MeasSeg::Line([w[0].0, w[0].1, w[1].0, w[1].1]));
            }
            if tag == "polygon"
                && let (Some(first), Some(last)) = (pts.first().copied(), pts.last().copied())
                && first != last
            {
                segs.push(MeasSeg::Line([last.0, last.1, first.0, first.1]));
            }
            segs
        }
        _ => return None,
    };
    Some(finish_measure(segs))
}

/// circle/ellipse → 4 quarter-ellipse conics starting at (cx+rx, cy) and
/// sweeping clockwise on screen (right → down → left → up — Skia's oval
/// walk), controls at the (±rx, ±ry) corner points.
fn circle_ish(cx: f32, cy: f32, rx: f32, ry: f32) -> Vec<MeasSeg> {
    if rx <= 0.0 || ry <= 0.0 {
        return Vec::new();
    }
    vec![
        conic_seg((cx + rx, cy), (cx + rx, cy + ry), (cx, cy + ry)),
        conic_seg((cx, cy + ry), (cx - rx, cy + ry), (cx - rx, cy)),
        conic_seg((cx - rx, cy), (cx - rx, cy - ry), (cx, cy - ry)),
        conic_seg((cx, cy - ry), (cx + rx, cy - ry), (cx + rx, cy)),
    ]
}

/// Parse `points` (polyline/polygon): whitespace/comma-separated coordinate
/// pairs; malformed tails drop like the paint parser.
fn poly_points(raw: &str) -> Vec<(f32, f32)> {
    let nums: Vec<f32> = raw
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f32>().ok().filter(|n| n.is_finite()))
        .collect();
    nums.chunks(2)
        .filter_map(|c| c.first().zip(c.get(1)).map(|(a, b)| (*a, *b)))
        .collect()
}

/// Precompute the knot tables and totals. Per segment the knots come from
/// [`MeasSeg::knots`] — exact for lines and conics (span boundaries), uniform
/// samples rescaled to the GL8 exact length for cubics (the chord
/// underestimate distributes uniformly, so inversion stays monotone and the
/// total is integration-exact). The last knot's t is pinned to 1: a
/// depth-capped conic recursion can accept its final span before the full
/// t-domain, but the curve's endpoint is eval(1) regardless.
fn finish_measure(segs: Vec<MeasSeg>) -> PathMeasure {
    let mut starts = Vec::with_capacity(segs.len());
    let mut knots = Vec::with_capacity(segs.len());
    let mut total = 0.0f32;
    for seg in &segs {
        starts.push(total);
        let mut ks = seg.knots();
        if let Some(last) = ks.last_mut() {
            last.0 = 1.0;
        }
        knots.push(ks);
        total += seg.length();
    }
    PathMeasure {
        segs,
        starts,
        knots,
        total,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // 批240 / obscura#1100: getTotalLength/getPointAtLength — every constant
    // below is Chrome's own reading of the same shape (headless --dump-dom
    // probe, 2026-09-28). Chrome measures through SkPathMeasure: ovals as
    // exact quarter-ellipse conics with recursive chord subdivision (ported
    // verbatim — these land within ~1e-5), explicit beziers analytically
    // close to Chrome's own (finer-than-published) measure (within 0.02).
    // -----------------------------------------------------------------------

    fn measure(tag: &str, attrs: &[(&str, &str)]) -> PathMeasure {
        build_path_measure(tag, &|a| {
            attrs
                .iter()
                .find(|(k, _)| *k == a)
                .map(|(_, v)| v.to_string())
        })
        .expect("geometry tag")
    }

    #[test]
    fn path_measure_matches_chrome_totals() {
        let close = |got: f32, want: f64, name: &str| {
            assert!(
                (got as f64 - want).abs() < 0.02,
                "{name}: got {got}, Chrome {want}"
            );
        };
        // Straight path and the closing-Z double-back (Z re-walks to start).
        close(
            measure("path", &[("d", "M0,0 L100,0")]).total(),
            100.0,
            "p1",
        );
        close(
            measure("path", &[("d", "M0,0 L100,0 Z")]).total(),
            200.0,
            "p4",
        );
        // Cubic and quadratic beziers — Q rides the exact ⅔ lift.
        close(
            measure("path", &[("d", "M0,0 C50,100 100,0 100,100")]).total(),
            160.71572875976562,
            "p2",
        );
        close(
            measure("path", &[("d", "M0,0 Q50,100 100,0")]).total(),
            147.89434814453125,
            "p3",
        );
        // Basic shapes as Chrome's conic chord measure: circle r=25 reads
        // 156.067 (NOT 2πr=157.080 — 16 accepted chords of 22.5°), ellipse
        // 158.159, square rect 300, rounded 282.427 (220 straight + 4 conic
        // quarter corners).
        close(
            measure("circle", &[("r", "25")]).total(),
            156.0674285888672,
            "circle",
        );
        close(
            measure("ellipse", &[("rx", "30"), ("ry", "20")]).total(),
            158.15943908691406,
            "ellipse",
        );
        close(
            measure("rect", &[("width", "100"), ("height", "50")]).total(),
            300.0,
            "rect",
        );
        close(
            measure("rect", &[("width", "100"), ("height", "50"), ("rx", "10")]).total(),
            282.427001953125,
            "rounded rect",
        );
        close(
            measure(
                "line",
                &[("x1", "0"), ("y1", "0"), ("x2", "30"), ("y2", "40")],
            )
            .total(),
            50.0,
            "line",
        );
        close(
            measure("polygon", &[("points", "0,0 100,0 50,80")]).total(),
            288.67962646484375,
            "polygon",
        );
        // Empty d and M-only paths draw nothing.
        assert_eq!(measure("path", &[("d", "")]).total(), 0.0);
        assert_eq!(measure("path", &[("d", "M10,10 M20,20")]).total(), 0.0);
    }

    #[test]
    fn path_measure_point_at_matches_chrome_semantics() {
        let p2 = measure("path", &[("d", "M0,0 C50,100 100,0 100,100")]);
        // Chrome: zero=(0,0), mid=(58.0898,49.7112), end=over=(100,100),
        // negative clamps to the start.
        let (zx, zy) = p2.point_at(0.0);
        assert!(zx.abs() < 1e-3 && zy.abs() < 1e-3, "start {zx},{zy}");
        let (mx, my) = p2.point_at(p2.total() / 2.0);
        // Chrome: mid=(58.0898,49.7112). Our inversion is analytic (GL8),
        // Chrome's runs on its own chord table, so t lands ~0.15px apart on
        // this 100px probe — same point on the curve to animation precision.
        assert!(
            (mx - 58.0898).abs() < 0.2 && (my - 49.7112).abs() < 0.1,
            "mid {mx},{my}"
        );
        let (ex, ey) = p2.point_at(p2.total());
        assert!(
            (ex - 100.0).abs() < 1e-2 && (ey - 100.0).abs() < 1e-2,
            "end {ex},{ey}"
        );
        let (ox, oy) = p2.point_at(p2.total() + 1000.0);
        assert!(
            (ox - 100.0).abs() < 1e-2 && (oy - 100.0).abs() < 1e-2,
            "over-clamps to end"
        );
        let (nx, ny) = p2.point_at(-5.0);
        assert!(
            nx.abs() < 1e-3 && ny.abs() < 1e-3,
            "negative clamps to start"
        );
        // Empty path: (0,0), no panic.
        let empty = measure("path", &[("d", "")]);
        assert_eq!(empty.point_at(50.0), (0.0, 0.0));
    }

    #[test]
    fn path_measure_relative_and_implicit_commands() {
        // Relative walk + glued tokens measure the same ground as absolute.
        let abs = measure("path", &[("d", "M0,0L100,0L100,50")]).total();
        let rel = measure("path", &[("d", "m0,0l100,0l0,50")]).total();
        assert!(
            (abs - 150.0).abs() < 1e-3 && (rel - abs).abs() < 1e-3,
            "abs {abs} rel {rel}"
        );
        // Implicit LineTo pairs after M, H/V mixed in.
        let imp = measure("path", &[("d", "M0,0 100,0 100,50")]).total();
        assert!((imp - 150.0).abs() < 1e-3, "implicit {imp}");
        let hv = measure("path", &[("d", "M10,10 H50 V30 h10")]).total();
        // 40 (H50) + 20 (V30) + 10 (h10).
        assert!((hv - 70.0).abs() < 1e-3, "hv {hv}");
        // Semicircle of radius 30 (π*30 ≈ 94.248) + vertical 30 = 124.248.
        let arc = measure("path", &[("d", "M 0 0 A 30 30 0 0 1 60 0 L 60 30")]).total();
        let want_arc = std::f32::consts::PI * 30.0 + 30.0;
        assert!(
            (arc - want_arc).abs() < 0.05,
            "arc got {arc}, want ~{want_arc}"
        );
    }

    #[test]
    fn arc_lucide_mic_compact_flags_rotated_and_degenerate() {
        // 1. Lucide mic icon: lower semicircle (5,11) -> (19,11) through (12,18)
        //    plus stem (12,18) -> (12,21). Total length ≈ π*7 + 3 ≈ 24.991.
        let mic = measure("path", &[("d", "M5 11a7 7 0 0 0 14 0M12 18v3")]);
        let want_len = std::f32::consts::PI * 7.0 + 3.0;
        assert!(
            (mic.total() - want_len).abs() < 0.05,
            "mic total length got {}, want ~{want_len}",
            mic.total()
        );
        let (mx, my) = mic.point_at(std::f32::consts::PI * 3.5);
        assert!(
            (mx - 12.0).abs() < 0.05 && (my - 18.0).abs() < 0.05,
            "mic arc midpoint must pass through (12, 18), got ({mx}, {my})"
        );

        // Compact 1-bit flag syntax (no spaces between flags and dx) must parse identically.
        let mic_compact = measure("path", &[("d", "M5 11a7 7 0 0014 0M12 18v3")]);
        assert!(
            (mic_compact.total() - mic.total()).abs() < 1e-4,
            "compact mic total {} != spaced {}",
            mic_compact.total(),
            mic.total()
        );

        // 2. Compact flags: `M0 0a5 5 0 0110 0` (large=0, sweep=1, dx=10, dy=0).
        //    In SVG y-down coords, sweep=1 bows upward through (5, -5).
        let semi = measure("path", &[("d", "M0 0a5 5 0 0110 0")]);
        let want_semi = std::f32::consts::PI * 5.0;
        assert!(
            (semi.total() - want_semi).abs() < 0.05,
            "compact semi length got {}, want ~{want_semi}",
            semi.total()
        );
        let (sx, sy) = semi.point_at(semi.total() * 0.5);
        assert!(
            (sx - 5.0).abs() < 0.05 && (sy - (-5.0)).abs() < 0.05,
            "compact semi midpoint got ({sx}, {sy}), want (5, -5)"
        );

        // Repeated compact arc tuples with negative dx glued directly to flags.
        let two_arcs = measure("path", &[("d", "M0 0a5 5 0 0110 0 5 5 0 01-10 0")]);
        assert!(
            (two_arcs.total() - std::f32::consts::TAU * 5.0).abs() < 0.05,
            "full circle from 2 compact arcs got {}",
            two_arcs.total()
        );

        // 3. Rotated elliptical arc: 45°-rotated ellipse (rx=20, ry=10) with large-arc=1.
        let rot = measure("path", &[("d", "M10 10 A20 10 45 1 0 30 20")]);
        let chord = 20.0f32.hypot(10.0);
        assert!(
            rot.total() > chord * 2.0,
            "large rotated elliptical arc length {} must exceed 2x chord {}",
            rot.total(),
            chord * 2.0
        );
        let (rx0, ry0) = rot.point_at(0.0);
        let (rx1, ry1) = rot.point_at(rot.total());
        assert!(
            (rx0 - 10.0).abs() < 1e-2
                && (ry0 - 10.0).abs() < 1e-2
                && (rx1 - 30.0).abs() < 1e-2
                && (ry1 - 20.0).abs() < 1e-2,
            "rotated arc endpoints ({rx0},{ry0}) -> ({rx1},{ry1})"
        );

        // 4. Degenerate cases per SVG 1.1 F.6.2 & F.6.6:
        //    - identical endpoints -> skipped (0 length)
        assert_eq!(
            measure("path", &[("d", "M10 10 A5 5 0 0 1 10 10")]).total(),
            0.0
        );
        //    - zero radius -> straight line
        assert!((measure("path", &[("d", "M0 0 A0 5 0 0 1 10 0")]).total() - 10.0).abs() < 1e-3);
        //    - negative radii -> abs()
        assert!(
            (measure("path", &[("d", "M0 0 A-5 -5 0 0 1 10 0")]).total() - want_semi).abs() < 0.05
        );
        //    - undersized radii -> scaled up by sqrt(lambda) to semicircle r=5
        assert!(
            (measure("path", &[("d", "M0 0 A1 1 0 0 1 10 0")]).total() - want_semi).abs() < 0.05
        );
    }

    #[test]
    fn rounded_rect_point_at_bows_outward_and_overflow_path_stays_finite() {
        let rr = measure("rect", &[("width", "100"), ("height", "50"), ("rx", "10")]);
        // Top straight edge runs (10,0)->(90,0) of length 80; TR corner arc is
        // ~15.607 long with midpoint at distance ~87.803 from start.
        // Convex outer corner midpoint lies at (90 + 10*cos(45°), 10 - 10*sin(45°))
        // ≈ (97.071, 2.929), NOT inverted inward at (92.929, 7.071).
        let (mx, my) = rr.point_at(87.803);
        assert!(
            (mx - 97.071).abs() < 0.2 && (my - 2.929).abs() < 0.2,
            "TR rounded corner midpoint bowed inward: ({mx}, {my})"
        );
        // Overflowing f32 exponent in path data must never inject Infinity/NaN.
        let inf_path = measure("path", &[("d", "M 1e50 0 L 10 10")]);
        assert!(inf_path.total().is_finite());
        let (px, py) = inf_path.point_at(5.0);
        assert!(px.is_finite() && py.is_finite());
    }
}
