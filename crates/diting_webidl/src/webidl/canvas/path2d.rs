//! Native `Path2D` (pure-Rust 2D canvas path geometry + flat binary `ArrayBuffer`
//! backing store + SVG path-data parser + path hit-testing).
//!
//! Replaces: `path2d.js`

use std::cell::Cell;
use v8::{self, Local};

use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_f64, idx_obj, istr, priv_get, priv_set, prop_arr, prop_bool,
    prop_obj, webidl_cb,
};
use crate::webidl::dom::dom_wrap_sel::{mk_ctor, mk_fn};
use crate::webidl::fetch::blob_form::{get_prop, set_prop};

crate::webidl::core::v8_util::ext_refs!(cb_p2d_ctor, cb_p2d_method);

pub(crate) const MAX_PATH_SUBS: usize = 65_536;
pub(crate) const MAX_PATH_PTS_PER_SUB: usize = 65_536;
pub(crate) const MAX_PATH_TOTAL_PTS: usize = 262_144;

const PRIV_P2D_ST: &[u8] = b"diting#p2d_st";

// Flat binary layout inside `PRIV_P2D_ST` (`v8::ArrayBuffer`):
// Header (64 bytes):
//   0..4   u32 used_bytes (>= 64)
//   4..8   u32 cur_sub_off (0 = none, else >= 64)
//   8..12  u32 flags (bit 0 = has_cur, bits 1..3 = lct: 0=none, 1=cubic, 2=quad)
//  12..16  u32 total_pts
//  16..64  6 * f64 (cx, cy, sx, sy, lcx, lcy)
// Subpath records (sequential from byte 64):
//   [u32 pt_count, u32 closed (0|1), (f64 x, f64 y) * pt_count]
const HDR_BYTES: usize = 64;
const INIT_BUF_BYTES: usize = 512;
const FLAG_HAS_CUR: u32 = 1;
const LCT_SHIFT: u32 = 1;
const LCT_MASK: u32 = 0b11 << LCT_SHIFT;

/// One Canvas 2D subpath of 2D points.
#[derive(Clone, Debug)]
pub(crate) struct SubPath {
    pub(crate) pts: Vec<[f64; 2]>,
    pub(crate) closed: bool,
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_cubic(
    x0: f64,
    y0: f64,
    c1x: f64,
    c1y: f64,
    c2x: f64,
    c2y: f64,
    x: f64,
    y: f64,
) -> [[f64; 2]; 16] {
    let mut pts = [[0.0f64; 2]; 16];
    for (i, slot) in pts.iter_mut().enumerate() {
        let t = ((i + 1) as f64) / 16.0;
        let u = 1.0 - t;
        *slot = [
            u * u * u * x0 + 3.0 * u * u * t * c1x + 3.0 * u * t * t * c2x + t * t * t * x,
            u * u * u * y0 + 3.0 * u * u * t * c1y + 3.0 * u * t * t * c2y + t * t * t * y,
        ];
    }
    pts
}

#[inline]
fn sample_quad(x0: f64, y0: f64, cx: f64, cy: f64, x: f64, y: f64) -> [[f64; 2]; 16] {
    let mut pts = [[0.0f64; 2]; 16];
    for (i, slot) in pts.iter_mut().enumerate() {
        let t = ((i + 1) as f64) / 16.0;
        let u = 1.0 - t;
        *slot = [
            u * u * x0 + 2.0 * u * t * cx + t * t * x,
            u * u * y0 + 2.0 * u * t * cy + t * t * y,
        ];
    }
    pts
}

static UNIT_CIRCLE_64: std::sync::LazyLock<[(f64, f64); 64]> = std::sync::LazyLock::new(|| {
    let mut out = [(0.0, 0.0); 64];
    let inv_n = 1.0 / 64.0;
    for (idx, slot) in out.iter_mut().enumerate() {
        let (sa, ca) = (std::f64::consts::TAU * ((idx + 1) as f64) * inv_n).sin_cos();
        *slot = (ca, sa);
    }
    out
});

#[allow(clippy::too_many_arguments)]
fn sample_ellipse_pts(
    x: f64,
    y: f64,
    rx: f64,
    ry: f64,
    rot: f64,
    start: f64,
    end: f64,
    ccw: bool,
    out: &mut [[f64; 2]; 256],
) -> ([f64; 2], usize) {
    let tau = std::f64::consts::TAU;
    let sweep = if !ccw {
        if end - start >= tau {
            tau
        } else {
            (end - start).rem_euclid(tau)
        }
    } else if start - end >= tau {
        -tau
    } else {
        let d = (start - end).rem_euclid(tau);
        if d == 0.0 { 0.0 } else { -d }
    };
    if rot == 0.0 {
        if start == 0.0 && sweep == tau && (rx != 0.0 || ry != 0.0) {
            for (slot, &(ca, sa)) in out[..64].iter_mut().zip(UNIT_CIRCLE_64.iter()) {
                *slot = [x + rx * ca, y + ry * sa];
            }
            return ([x + rx, y], 64);
        }
        let (s0, c0) = start.sin_cos();
        let p0 = [x + rx * c0, y + ry * s0];
        if sweep == 0.0 || (rx == 0.0 && ry == 0.0) {
            return (p0, 0);
        }
        let n = ((sweep.abs() / (std::f64::consts::PI / 32.0)).ceil() as usize).clamp(8, 256);
        let inv_n = 1.0 / (n as f64);
        for (idx, slot) in out[..n].iter_mut().enumerate() {
            let (sa, ca) = (start + sweep * ((idx + 1) as f64) * inv_n).sin_cos();
            *slot = [x + rx * ca, y + ry * sa];
        }
        return (p0, n);
    }
    let (sin_r, cos_r) = rot.sin_cos();
    let pt_at = |a: f64| -> [f64; 2] {
        let (sa, ca) = a.sin_cos();
        let ex = rx * ca;
        let ey = ry * sa;
        [x + ex * cos_r - ey * sin_r, y + ex * sin_r + ey * cos_r]
    };
    let p0 = pt_at(start);
    if sweep == 0.0 || (rx == 0.0 && ry == 0.0) {
        return (p0, 0);
    }
    let n = ((sweep.abs() / (std::f64::consts::PI / 32.0)).ceil() as usize).clamp(8, 256);
    let inv_n = 1.0 / (n as f64);
    for (idx, slot) in out[..n].iter_mut().enumerate() {
        *slot = pt_at(start + sweep * ((idx + 1) as f64) * inv_n);
    }
    (p0, n)
}

#[allow(clippy::type_complexity)]
fn compute_arc_to(
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    r: f64,
) -> Option<(f64, f64, f64, f64, f64, f64, bool)> {
    if r == 0.0
        || (x0 == x1 && y0 == y1)
        || (x1 == x2 && y1 == y2)
        || (x1 - x0) * (y2 - y1) - (x2 - x1) * (y1 - y0) == 0.0
    {
        return None;
    }
    let d1 = (x1 - x0).hypot(y1 - y0);
    let d2 = (x2 - x1).hypot(y2 - y1);
    if d1 == 0.0 || d2 == 0.0 {
        return None;
    }
    let ux1 = (x1 - x0) / d1;
    let uy1 = (y1 - y0) / d1;
    let ux2 = (x2 - x1) / d2;
    let uy2 = (y2 - y1) / d2;
    let th = (ux1 * ux2 + uy1 * uy2).clamp(-1.0, 1.0).acos();
    let l = r / (th / 2.0).tan();
    let ax = x1 - ux1 * l;
    let ay = y1 - uy1 * l;
    let bx = x1 + ux2 * l;
    let by = y1 + uy2 * l;
    let cross = ux1 * uy2 - uy1 * ux2;
    Some((
        ax,
        ay,
        bx,
        by,
        (ay - y1).atan2(ax - x1),
        (by - y1).atan2(bx - x1),
        cross < 0.0,
    ))
}

/// Pure-Rust Canvas 2D path state (used directly as `CanvasRenderingContext2D`'s
/// active path with zero V8 object/array allocations per vertex).
#[derive(Clone, Debug, Default)]
pub(crate) struct NativePath2D {
    pub(crate) subs: Vec<SubPath>,
    spare_pts: Vec<[f64; 2]>,
    pub(crate) cur_sub: Option<usize>,
    pub(crate) cx: f64,
    pub(crate) cy: f64,
    pub(crate) sx: f64,
    pub(crate) sy: f64,
    pub(crate) lc: Option<[f64; 2]>,
    pub(crate) lct: u8,
    pub(crate) total_pts: usize,
}

impl NativePath2D {
    #[inline]
    pub(crate) fn clear(&mut self) {
        if let Some(mut first) = self.subs.drain(..).next()
            && first.pts.capacity() <= 4096
        {
            first.pts.clear();
            self.spare_pts = first.pts;
        }
        self.cur_sub = None;
        self.cx = 0.0;
        self.cy = 0.0;
        self.sx = 0.0;
        self.sy = 0.0;
        self.lc = None;
        self.lct = 0;
        self.total_pts = 0;
    }

    #[inline]
    fn clear_lc(&mut self) {
        self.lc = None;
        self.lct = 0;
    }

    #[inline]
    pub(crate) fn move_to(&mut self, x: f64, y: f64) {
        if self.subs.len() < MAX_PATH_SUBS && self.total_pts < MAX_PATH_TOTAL_PTS {
            let mut pts = if self.spare_pts.capacity() > 0 {
                std::mem::take(&mut self.spare_pts)
            } else {
                Vec::with_capacity(8)
            };
            pts.push([x, y]);
            let idx = self.subs.len();
            self.subs.push(SubPath { pts, closed: false });
            self.cur_sub = Some(idx);
            self.total_pts += 1;
        } else {
            self.cur_sub = None;
        }
        self.cx = x;
        self.cy = y;
        self.sx = x;
        self.sy = y;
        self.clear_lc();
    }

    #[inline]
    fn push_pts(&mut self, pts: &[[f64; 2]]) {
        if let Some(idx) = self.cur_sub
            && let Some(sub) = self.subs.get_mut(idx)
        {
            let room = MAX_PATH_TOTAL_PTS
                .saturating_sub(self.total_pts)
                .min(MAX_PATH_PTS_PER_SUB.saturating_sub(sub.pts.len()));
            let take = pts.len().min(room);
            if take > 0 {
                sub.pts.extend_from_slice(&pts[..take]);
                self.total_pts += take;
            }
        }
    }

    #[inline]
    fn ensure_cur(&mut self) {
        if self.cur_sub.is_none() {
            let (cx, cy) = (self.cx, self.cy);
            self.move_to(cx, cy);
        }
    }

    #[inline]
    pub(crate) fn line_to(&mut self, x: f64, y: f64) {
        if self.subs.is_empty() {
            self.move_to(x, y);
            return;
        }
        self.ensure_cur();
        self.push_pts(&[[x, y]]);
        self.cx = x;
        self.cy = y;
        self.clear_lc();
    }

    #[inline]
    pub(crate) fn close_path(&mut self) {
        if let Some(idx) = self.cur_sub.take()
            && let Some(sub) = self.subs.get_mut(idx)
        {
            sub.closed = true;
        }
        self.cx = self.sx;
        self.cy = self.sy;
        self.clear_lc();
    }

    #[inline]
    pub(crate) fn rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        if ![x, y, w, h].iter().all(|v| v.is_finite()) {
            return;
        }
        self.move_to(x, y);
        self.push_pts(&[[x + w, y], [x + w, y + h], [x, y + h]]);
        self.close_path();
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn bezier_to(&mut self, c1x: f64, c1y: f64, c2x: f64, c2y: f64, x: f64, y: f64) {
        self.ensure_cur();
        let pts = sample_cubic(self.cx, self.cy, c1x, c1y, c2x, c2y, x, y);
        self.push_pts(&pts);
        self.cx = x;
        self.cy = y;
        self.lc = Some([c2x, c2y]);
        self.lct = 1;
    }

    pub(crate) fn quad_to(&mut self, cx: f64, cy: f64, x: f64, y: f64) {
        self.ensure_cur();
        let pts = sample_quad(self.cx, self.cy, cx, cy, x, y);
        self.push_pts(&pts);
        self.cx = x;
        self.cy = y;
        self.lc = Some([cx, cy]);
        self.lct = 2;
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ellipse(
        &mut self,
        x: f64,
        y: f64,
        rx: f64,
        ry: f64,
        rot: f64,
        start: f64,
        end: f64,
        ccw: bool,
    ) {
        let mut pts = [[0.0f64; 2]; 256];
        let ([p0x, p0y], n) = sample_ellipse_pts(x, y, rx, ry, rot, start, end, ccw, &mut pts);
        if self.cur_sub.is_none() {
            self.move_to(p0x, p0y);
        } else {
            self.line_to(p0x, p0y);
        }
        if n > 0 {
            self.push_pts(&pts[..n]);
            let [lx, ly] = pts[n - 1];
            self.cx = lx;
            self.cy = ly;
        }
        self.clear_lc();
    }

    pub(crate) fn arc_to(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, r: f64) {
        let Some((ax, ay, bx, by, sa, ea, ccw)) =
            compute_arc_to(self.cx, self.cy, x1, y1, x2, y2, r)
        else {
            self.line_to(x1, y1);
            return;
        };
        self.line_to(ax, ay);
        self.ellipse(x1, y1, r, r, 0.0, sa, ea, ccw);
        self.cx = bx;
        self.cy = by;
    }

    #[allow(clippy::too_many_arguments)]
    fn svg_arc(
        &mut self,
        mut rx: f64,
        mut ry: f64,
        rot_deg: f64,
        laf: f64,
        sf: f64,
        x2: f64,
        y2: f64,
    ) {
        let (x1, y1) = (self.cx, self.cy);
        if rx == 0.0 || ry == 0.0 || (x1 == x2 && y1 == y2) {
            self.line_to(x2, y2);
            return;
        }
        rx = rx.abs();
        ry = ry.abs();
        let phi = rot_deg * std::f64::consts::PI / 180.0;
        let (sph, cph) = phi.sin_cos();
        let dx2 = (x1 - x2) / 2.0;
        let dy2 = (y1 - y2) / 2.0;
        let x1p = cph * dx2 + sph * dy2;
        let y1p = -sph * dx2 + cph * dy2;
        let lam = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
        if lam > 1.0 {
            let s = lam.sqrt();
            rx *= s;
            ry *= s;
        }
        let den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
        let mut co = if den != 0.0 {
            ((rx * rx * ry * ry - den) / den).max(0.0).sqrt()
        } else {
            0.0
        };
        if (laf != 0.0) == (sf != 0.0) {
            co = -co;
        }
        let cxp = co * rx * y1p / ry;
        let cyp = -co * ry * x1p / rx;
        let cx = cph * cxp - sph * cyp + (x1 + x2) / 2.0;
        let cy = sph * cxp + cph * cyp + (y1 + y2) / 2.0;
        let ang = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
            let dot = ux * vx + uy * vy;
            let len_sq = (ux * ux + uy * uy) * (vx * vx + vy * vy);
            let len = if len_sq > 0.0 { len_sq.sqrt() } else { 1.0 };
            let mut a = (dot / len).clamp(-1.0, 1.0).acos();
            if ux * vy - uy * vx < 0.0 {
                a = -a;
            }
            a
        };
        let a1 = ang(1.0, 0.0, (x1p - cxp) / rx, (y1p - cyp) / ry);
        let mut da = ang(
            (x1p - cxp) / rx,
            (y1p - cyp) / ry,
            (-x1p - cxp) / rx,
            (-y1p - cyp) / ry,
        );
        let sf_on = sf != 0.0;
        if !sf_on && da > 0.0 {
            da -= std::f64::consts::TAU;
        }
        if sf_on && da < 0.0 {
            da += std::f64::consts::TAU;
        }
        if self.cur_sub.is_none() {
            let (sa1, ca1) = a1.sin_cos();
            let px = cx + rx * ca1 * cph - ry * sa1 * sph;
            let py = cy + rx * ca1 * sph + ry * sa1 * cph;
            self.move_to(px, py);
        }
        self.ellipse(cx, cy, rx, ry, phi, a1, a1 + da, !sf_on);
    }

    pub(crate) fn parse_svg(&mut self, d: &str) {
        let toks = tokenize_svg_path(d);
        let mut i = 0usize;
        let mut cmd = '\0';
        let mut pairs = 0usize;
        let next_num = |idx: &mut usize| -> f64 {
            let v = match toks.get(*idx) {
                Some(SvgTok::Num(n)) => *n,
                _ => 0.0,
            };
            *idx += 1;
            v
        };
        while i < toks.len() {
            if let SvgTok::Cmd(c) = toks[i] {
                cmd = c;
                i += 1;
                pairs = 0;
                if cmd == 'Z' || cmd == 'z' {
                    self.close_path();
                    continue;
                }
            }
            let rel = cmd.is_ascii_lowercase();
            let cu = cmd.to_ascii_uppercase();
            let (cx, cy) = (self.cx, self.cy);
            let (ox, oy) = if rel { (cx, cy) } else { (0.0, 0.0) };
            match cu {
                'M' | 'L' => {
                    let (x, y) = (next_num(&mut i) + ox, next_num(&mut i) + oy);
                    if cu == 'M' && pairs == 0 {
                        self.move_to(x, y);
                    } else {
                        self.line_to(x, y);
                    }
                    pairs += 1;
                }
                'H' => {
                    let x = next_num(&mut i) + ox;
                    self.line_to(x, cy);
                }
                'V' => {
                    let y = next_num(&mut i) + oy;
                    self.line_to(cx, y);
                }
                'C' => {
                    let (c1x, c1y) = (next_num(&mut i) + ox, next_num(&mut i) + oy);
                    let (c2x, c2y) = (next_num(&mut i) + ox, next_num(&mut i) + oy);
                    let (x, y) = (next_num(&mut i) + ox, next_num(&mut i) + oy);
                    self.bezier_to(c1x, c1y, c2x, c2y, x, y);
                }
                'S' => {
                    let (lcx, lcy) = if self.lct == 1
                        && let Some([lx, ly]) = self.lc
                    {
                        (2.0 * cx - lx, 2.0 * cy - ly)
                    } else {
                        (cx, cy)
                    };
                    let (c2x, c2y) = (next_num(&mut i) + ox, next_num(&mut i) + oy);
                    let (x, y) = (next_num(&mut i) + ox, next_num(&mut i) + oy);
                    self.bezier_to(lcx, lcy, c2x, c2y, x, y);
                }
                'Q' => {
                    let (qx, qy) = (next_num(&mut i) + ox, next_num(&mut i) + oy);
                    let (x, y) = (next_num(&mut i) + ox, next_num(&mut i) + oy);
                    self.quad_to(qx, qy, x, y);
                }
                'T' => {
                    let (lcx, lcy) = if self.lct == 2
                        && let Some([lx, ly]) = self.lc
                    {
                        (2.0 * cx - lx, 2.0 * cy - ly)
                    } else {
                        (cx, cy)
                    };
                    let (x, y) = (next_num(&mut i) + ox, next_num(&mut i) + oy);
                    self.quad_to(lcx, lcy, x, y);
                }
                'A' => {
                    let rx = next_num(&mut i);
                    let ry = next_num(&mut i);
                    let rot = next_num(&mut i);
                    let laf = next_num(&mut i);
                    let sf = next_num(&mut i);
                    let (x2, y2) = (next_num(&mut i) + ox, next_num(&mut i) + oy);
                    self.svg_arc(rx, ry, rot, laf, sf, x2, y2);
                }
                _ => {
                    i += 1;
                }
            }
        }
    }

    #[inline]
    pub(crate) fn exec_cmd(&mut self, cmd: C2dPathCmd) {
        match cmd {
            C2dPathCmd::Clear => self.clear(),
            C2dPathCmd::MoveTo(x, y) => self.move_to(x, y),
            C2dPathCmd::LineTo(x, y) => self.line_to(x, y),
            C2dPathCmd::ClosePath => self.close_path(),
            C2dPathCmd::BezierTo(c1x, c1y, c2x, c2y, x, y) => {
                self.bezier_to(c1x, c1y, c2x, c2y, x, y)
            }
            C2dPathCmd::QuadTo(cx, cy, x, y) => self.quad_to(cx, cy, x, y),
            C2dPathCmd::Arc(x, y, r, s, e, ccw) => self.ellipse(x, y, r, r, 0.0, s, e, ccw),
            C2dPathCmd::ArcTo(x1, y1, x2, y2, r) => self.arc_to(x1, y1, x2, y2, r),
            C2dPathCmd::Ellipse(x, y, rx, ry, rot, s, e, ccw) => {
                self.ellipse(x, y, rx, ry, rot, s, e, ccw)
            }
            C2dPathCmd::Rect(x, y, w, h) => self.rect(x, y, w, h),
        }
    }
}

/// Parsed, V8-free Canvas 2D path command (opcodes 0..=9 matching `cb_c2d_path_fwd`)
/// so `NativePath2D` and `Path2D` share arg parsing and never hold a `RefCell`
/// borrow across JS value coercion.
pub(crate) enum C2dPathCmd {
    Clear,
    MoveTo(f64, f64),
    LineTo(f64, f64),
    ClosePath,
    BezierTo(f64, f64, f64, f64, f64, f64),
    QuadTo(f64, f64, f64, f64),
    Arc(f64, f64, f64, f64, f64, bool),
    ArcTo(f64, f64, f64, f64, f64),
    Ellipse(f64, f64, f64, f64, f64, f64, f64, bool),
    Rect(f64, f64, f64, f64),
}

pub(crate) fn parse_c2d_path_cmd(
    scope: &mut v8::PinScope<'_, '_>,
    iface: &str,
    op: i32,
    args: &v8::FunctionCallbackArguments<'_>,
) -> Option<C2dPathCmd> {
    let arg_f = |sc: &mut v8::PinScope<'_, '_>, idx: i32| -> Option<f64> {
        let v = args.get(idx);
        if v.is_undefined() {
            Some(f64::NAN)
        } else {
            v.number_value(sc)
        }
    };
    match op {
        0 => Some(C2dPathCmd::Clear),
        1 => {
            let (x, y) = (arg_f(scope, 0)?, arg_f(scope, 1)?);
            (x.is_finite() && y.is_finite()).then_some(C2dPathCmd::MoveTo(x, y))
        }
        2 => {
            let (x, y) = (arg_f(scope, 0)?, arg_f(scope, 1)?);
            (x.is_finite() && y.is_finite()).then_some(C2dPathCmd::LineTo(x, y))
        }
        3 => Some(C2dPathCmd::ClosePath),
        4 => {
            let (c1x, c1y, c2x, c2y, x, y) = (
                arg_f(scope, 0)?,
                arg_f(scope, 1)?,
                arg_f(scope, 2)?,
                arg_f(scope, 3)?,
                arg_f(scope, 4)?,
                arg_f(scope, 5)?,
            );
            [c1x, c1y, c2x, c2y, x, y]
                .iter()
                .all(|v| v.is_finite())
                .then_some(C2dPathCmd::BezierTo(c1x, c1y, c2x, c2y, x, y))
        }
        5 => {
            let (cx, cy, x, y) = (
                arg_f(scope, 0)?,
                arg_f(scope, 1)?,
                arg_f(scope, 2)?,
                arg_f(scope, 3)?,
            );
            [cx, cy, x, y]
                .iter()
                .all(|v| v.is_finite())
                .then_some(C2dPathCmd::QuadTo(cx, cy, x, y))
        }
        6 => {
            let (x, y, r, s, e) = (
                arg_f(scope, 0)?,
                arg_f(scope, 1)?,
                arg_f(scope, 2)?,
                arg_f(scope, 3)?,
                arg_f(scope, 4)?,
            );
            let ccw = args.get(5).boolean_value(scope);
            if ![x, y, r, s, e].iter().all(|v| v.is_finite()) {
                return None;
            }
            if r < 0.0 {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'arc' on '{iface}': The radius provided is negative."
                    ),
                    "IndexSizeError",
                );
                return None;
            }
            Some(C2dPathCmd::Arc(x, y, r, s, e, ccw))
        }
        7 => {
            let (x1, y1, x2, y2, r) = (
                arg_f(scope, 0)?,
                arg_f(scope, 1)?,
                arg_f(scope, 2)?,
                arg_f(scope, 3)?,
                arg_f(scope, 4)?,
            );
            if ![x1, y1, x2, y2, r].iter().all(|v| v.is_finite()) {
                return None;
            }
            if r < 0.0 {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'arcTo' on '{iface}': The radius provided is negative."
                    ),
                    "IndexSizeError",
                );
                return None;
            }
            Some(C2dPathCmd::ArcTo(x1, y1, x2, y2, r))
        }
        8 => {
            let (x, y, rx, ry, rot, s, e) = (
                arg_f(scope, 0)?,
                arg_f(scope, 1)?,
                arg_f(scope, 2)?,
                arg_f(scope, 3)?,
                arg_f(scope, 4)?,
                arg_f(scope, 5)?,
                arg_f(scope, 6)?,
            );
            let ccw = args.get(7).boolean_value(scope);
            if ![x, y, rx, ry, rot, s, e].iter().all(|v| v.is_finite()) {
                return None;
            }
            if rx < 0.0 || ry < 0.0 {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'ellipse' on '{iface}': The radius provided is negative."
                    ),
                    "IndexSizeError",
                );
                return None;
            }
            Some(C2dPathCmd::Ellipse(x, y, rx, ry, rot, s, e, ccw))
        }
        9 => {
            let (x, y, w, h) = (
                arg_f(scope, 0)?,
                arg_f(scope, 1)?,
                arg_f(scope, 2)?,
                arg_f(scope, 3)?,
            );
            [x, y, w, h]
                .iter()
                .all(|v| v.is_finite())
                .then_some(C2dPathCmd::Rect(x, y, w, h))
        }
        _ => None,
    }
}

/// Pure-Rust `isPointInPath` hit test on `&[SubPath]`.
pub(crate) fn hit_test_path(subs: &[SubPath], ux: f64, uy: f64, evenodd: bool) -> bool {
    let mut wind = 0i32;
    for s in subs {
        if s.pts.len() < 2 {
            continue;
        }
        let mut j = s.pts.len() - 1;
        for i in 0..s.pts.len() {
            let yi = s.pts[i][1];
            let yj = s.pts[j][1];
            if (yi > uy) != (yj > uy) {
                let xint = s.pts[j][0] + (uy - yj) * (s.pts[i][0] - s.pts[j][0]) / (yi - yj);
                if ux < xint {
                    wind += if evenodd || yi > yj { 1 } else { -1 };
                }
            }
            j = i;
        }
    }
    if evenodd { wind % 2 != 0 } else { wind != 0 }
}

/// Pure-Rust `isPointInStroke` hit test on `&[SubPath]`.
pub(crate) fn hit_test_stroke(subs: &[SubPath], ux: f64, uy: f64, tol: f64) -> bool {
    for s in subs {
        if s.pts.len() < 2 {
            continue;
        }
        let n = if s.closed {
            s.pts.len()
        } else {
            s.pts.len() - 1
        };
        for i in 0..n {
            let p1 = s.pts[i];
            let p2 = s.pts[(i + 1) % s.pts.len()];
            let dx = p2[0] - p1[0];
            let dy = p2[1] - p1[1];
            let len2 = dx * dx + dy * dy;
            let t = if len2 != 0.0 {
                (((ux - p1[0]) * dx + (uy - p1[1]) * dy) / len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let px = p1[0] + dx * t;
            let py = p1[1] + dy * t;
            if (ux - px).hypot(uy - py) <= tol {
                return true;
            }
        }
    }
    false
}

// =========================================================================
// Flat binary `v8::ArrayBuffer` codec for JS `Path2D` instances
// =========================================================================

#[inline]
fn rd_u32(bs: &[Cell<u8>], off: usize) -> u32 {
    u32::from_ne_bytes([
        bs[off].get(),
        bs[off + 1].get(),
        bs[off + 2].get(),
        bs[off + 3].get(),
    ])
}

#[inline]
fn wr_u32(bs: &[Cell<u8>], off: usize, v: u32) {
    let b = v.to_ne_bytes();
    bs[off].set(b[0]);
    bs[off + 1].set(b[1]);
    bs[off + 2].set(b[2]);
    bs[off + 3].set(b[3]);
}

#[inline]
fn rd_f64(bs: &[Cell<u8>], off: usize) -> f64 {
    f64::from_ne_bytes([
        bs[off].get(),
        bs[off + 1].get(),
        bs[off + 2].get(),
        bs[off + 3].get(),
        bs[off + 4].get(),
        bs[off + 5].get(),
        bs[off + 6].get(),
        bs[off + 7].get(),
    ])
}

#[inline]
fn wr_f64(bs: &[Cell<u8>], off: usize, v: f64) {
    let b = v.to_ne_bytes();
    for (k, &byte) in b.iter().enumerate() {
        bs[off + k].set(byte);
    }
}

fn new_p2d_ab<'s>(scope: &mut v8::PinScope<'s, '_>, cap: usize) -> Local<'s, v8::ArrayBuffer> {
    let ab = v8::ArrayBuffer::new(scope, cap.max(HDR_BYTES));
    wr_u32(&ab.get_backing_store(), 0, HDR_BYTES as u32);
    ab
}

fn ensure_p2d_cap<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    ab: Local<'s, v8::ArrayBuffer>,
    extra: usize,
) -> Local<'s, v8::ArrayBuffer> {
    let (used, cur_cap) = {
        let bs = ab.get_backing_store();
        (rd_u32(&bs, 0) as usize, bs.len())
    };
    let needed = used.saturating_add(extra);
    if needed <= cur_cap {
        return ab;
    }
    let mut next_cap = cur_cap.max(INIT_BUF_BYTES);
    while next_cap < needed {
        next_cap = next_cap.saturating_mul(2);
    }
    let next_ab = v8::ArrayBuffer::new(scope, next_cap);
    {
        let src = ab.get_backing_store();
        let dst = next_ab.get_backing_store();
        let copy_len = used.min(src.len()).min(dst.len());
        for i in 0..copy_len {
            dst[i].set(src[i].get());
        }
    }
    priv_set(scope, this, PRIV_P2D_ST, next_ab.into());
    next_ab
}

fn ab_p2d_move_to<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    ab: Local<'s, v8::ArrayBuffer>,
    x: f64,
    y: f64,
) -> Local<'s, v8::ArrayBuffer> {
    let ab = ensure_p2d_cap(scope, this, ab, 24);
    let bs = ab.get_backing_store();
    let used = rd_u32(&bs, 0) as usize;
    let total_pts = rd_u32(&bs, 12) as usize;
    if total_pts < MAX_PATH_TOTAL_PTS && used + 24 <= bs.len() {
        wr_u32(&bs, used, 1);
        wr_u32(&bs, used + 4, 0);
        wr_f64(&bs, used + 8, x);
        wr_f64(&bs, used + 16, y);
        wr_u32(&bs, 0, (used + 24) as u32);
        wr_u32(&bs, 4, used as u32);
        wr_u32(&bs, 8, FLAG_HAS_CUR);
        wr_u32(&bs, 12, (total_pts + 1) as u32);
    } else {
        wr_u32(&bs, 4, 0);
        wr_u32(&bs, 8, 0);
    }
    wr_f64(&bs, 16, x);
    wr_f64(&bs, 24, y);
    wr_f64(&bs, 32, x);
    wr_f64(&bs, 40, y);
    ab
}

fn ab_p2d_ensure_cur<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    ab: Local<'s, v8::ArrayBuffer>,
) -> Local<'s, v8::ArrayBuffer> {
    let (has_cur, cx, cy) = {
        let bs = ab.get_backing_store();
        (
            (rd_u32(&bs, 8) & FLAG_HAS_CUR) != 0,
            rd_f64(&bs, 16),
            rd_f64(&bs, 24),
        )
    };
    if has_cur {
        ab
    } else {
        ab_p2d_move_to(scope, this, ab, cx, cy)
    }
}

fn ab_p2d_push_pts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    ab: Local<'s, v8::ArrayBuffer>,
    pts: &[[f64; 2]],
) -> Local<'s, v8::ArrayBuffer> {
    if pts.is_empty() {
        return ab;
    }
    let ab = ensure_p2d_cap(scope, this, ab, pts.len().saturating_mul(16));
    let bs = ab.get_backing_store();
    let cur_off = rd_u32(&bs, 4) as usize;
    if cur_off < HDR_BYTES || cur_off + 8 > bs.len() {
        return ab;
    }
    let mut used = rd_u32(&bs, 0) as usize;
    let mut total_pts = rd_u32(&bs, 12) as usize;
    let mut sub_pts = rd_u32(&bs, cur_off) as usize;
    for &[px, py] in pts {
        if total_pts >= MAX_PATH_TOTAL_PTS
            || sub_pts >= MAX_PATH_PTS_PER_SUB
            || used + 16 > bs.len()
        {
            break;
        }
        wr_f64(&bs, used, px);
        wr_f64(&bs, used + 8, py);
        used += 16;
        sub_pts += 1;
        total_pts += 1;
    }
    wr_u32(&bs, cur_off, sub_pts as u32);
    wr_u32(&bs, 0, used as u32);
    wr_u32(&bs, 12, total_pts as u32);
    ab
}

fn ab_p2d_line_to<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    ab: Local<'s, v8::ArrayBuffer>,
    x: f64,
    y: f64,
) -> Local<'s, v8::ArrayBuffer> {
    let ab = ab_p2d_ensure_cur(scope, this, ab);
    let ab = ab_p2d_push_pts(scope, this, ab, &[[x, y]]);
    let bs = ab.get_backing_store();
    wr_f64(&bs, 16, x);
    wr_f64(&bs, 24, y);
    wr_u32(&bs, 8, rd_u32(&bs, 8) & !LCT_MASK);
    ab
}

fn ab_p2d_close_path(ab: Local<'_, v8::ArrayBuffer>) {
    let bs = ab.get_backing_store();
    let cur_off = rd_u32(&bs, 4) as usize;
    if cur_off >= HDR_BYTES && cur_off + 8 <= bs.len() {
        wr_u32(&bs, cur_off + 4, 1);
    }
    wr_u32(&bs, 4, 0);
    wr_u32(&bs, 8, 0);
    let (sx, sy) = (rd_f64(&bs, 32), rd_f64(&bs, 40));
    wr_f64(&bs, 16, sx);
    wr_f64(&bs, 24, sy);
}

#[allow(clippy::too_many_arguments)]
fn ab_p2d_ellipse<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    ab: Local<'s, v8::ArrayBuffer>,
    x: f64,
    y: f64,
    rx: f64,
    ry: f64,
    rot: f64,
    start: f64,
    end: f64,
    ccw: bool,
) -> Local<'s, v8::ArrayBuffer> {
    let mut pts = [[0.0f64; 2]; 256];
    let ([p0x, p0y], n) = sample_ellipse_pts(x, y, rx, ry, rot, start, end, ccw, &mut pts);
    let has_cur = (rd_u32(&ab.get_backing_store(), 8) & FLAG_HAS_CUR) != 0;
    let ab = if !has_cur {
        ab_p2d_move_to(scope, this, ab, p0x, p0y)
    } else {
        ab_p2d_line_to(scope, this, ab, p0x, p0y)
    };
    let ab = if n > 0 {
        let ab = ab_p2d_push_pts(scope, this, ab, &pts[..n]);
        let [lx, ly] = pts[n - 1];
        let bs = ab.get_backing_store();
        wr_f64(&bs, 16, lx);
        wr_f64(&bs, 24, ly);
        ab
    } else {
        ab
    };
    let bs = ab.get_backing_store();
    wr_u32(&bs, 8, rd_u32(&bs, 8) & !LCT_MASK);
    ab
}

fn ab_p2d_write_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    ab: Local<'s, v8::ArrayBuffer>,
    np: &NativePath2D,
) -> Local<'s, v8::ArrayBuffer> {
    let mut need = HDR_BYTES;
    for s in &np.subs {
        need = need
            .saturating_add(8)
            .saturating_add(s.pts.len().saturating_mul(16));
    }
    let ab = if ab.byte_length() < need {
        let next = v8::ArrayBuffer::new(scope, need.next_power_of_two().max(INIT_BUF_BYTES));
        priv_set(scope, this, PRIV_P2D_ST, next.into());
        next
    } else {
        ab
    };
    let bs = ab.get_backing_store();
    let mut off = HDR_BYTES;
    let mut cur_sub_off = 0u32;
    let mut total_pts = 0u32;
    for (si, s) in np.subs.iter().enumerate() {
        if off + 8 > bs.len() {
            break;
        }
        if np.cur_sub == Some(si) {
            cur_sub_off = off as u32;
        }
        let rec_off = off;
        off += 8;
        let mut cnt = 0u32;
        for &[px, py] in &s.pts {
            if off + 16 > bs.len() || (total_pts as usize) >= MAX_PATH_TOTAL_PTS {
                break;
            }
            wr_f64(&bs, off, px);
            wr_f64(&bs, off + 8, py);
            off += 16;
            cnt += 1;
            total_pts += 1;
        }
        wr_u32(&bs, rec_off, cnt);
        wr_u32(&bs, rec_off + 4, u32::from(s.closed));
    }
    let mut flags = (u32::from(np.lct) << LCT_SHIFT) & LCT_MASK;
    if cur_sub_off != 0 {
        flags |= FLAG_HAS_CUR;
    }
    wr_u32(&bs, 0, off as u32);
    wr_u32(&bs, 4, cur_sub_off);
    wr_u32(&bs, 8, flags);
    wr_u32(&bs, 12, total_pts);
    wr_f64(&bs, 16, np.cx);
    wr_f64(&bs, 24, np.cy);
    wr_f64(&bs, 32, np.sx);
    wr_f64(&bs, 40, np.sy);
    if let Some([lx, ly]) = np.lc {
        wr_f64(&bs, 48, lx);
        wr_f64(&bs, 56, ly);
    }
    ab
}

fn decode_ab_subs(ab: Local<'_, v8::ArrayBuffer>) -> Vec<SubPath> {
    let bs = ab.get_backing_store();
    if bs.len() < HDR_BYTES {
        return Vec::new();
    }
    let used = (rd_u32(&bs, 0) as usize).min(bs.len());
    let mut out = Vec::new();
    let mut off = HDR_BYTES;
    let mut total_pts = 0usize;
    while off + 8 <= used && out.len() < MAX_PATH_SUBS && total_pts < MAX_PATH_TOTAL_PTS {
        let cnt = (rd_u32(&bs, off) as usize).min(MAX_PATH_PTS_PER_SUB);
        let closed = rd_u32(&bs, off + 4) != 0;
        off += 8;
        let max_cnt = (used.saturating_sub(off) / 16)
            .min(cnt)
            .min(MAX_PATH_TOTAL_PTS.saturating_sub(total_pts));
        let mut pts = Vec::with_capacity(max_cnt.min(4096));
        for _ in 0..max_cnt {
            pts.push([rd_f64(&bs, off), rd_f64(&bs, off + 8)]);
            off += 16;
            total_pts += 1;
        }
        out.push(SubPath { pts, closed });
        off = off.saturating_add(cnt.saturating_sub(max_cnt).saturating_mul(16));
    }
    out
}

#[inline]
pub(crate) fn is_native_p2d(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> bool {
    priv_get(scope, obj, PRIV_P2D_ST).is_some_and(|v| v.is_array_buffer())
}

#[inline]
pub(crate) fn is_path2d_like(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> bool {
    is_native_p2d(scope, obj) || get_prop(scope, obj, "_subs").is_some()
}

/// Extract subpaths from a JS `Path2D` (or custom `{ _subs }` object).
/// Decodes the native binary `ArrayBuffer` unless user JS assigned an own `_subs`.
pub(crate) fn extract_p2d_subs(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Vec<SubPath> {
    let subs_k = istr(scope, b"_subs");
    let has_own_subs = obj.has_own_property(scope, subs_k.into()) == Some(true);
    if !has_own_subs
        && let Some(ab) = priv_get(scope, obj, PRIV_P2D_ST)
            .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
    {
        return decode_ab_subs(ab);
    }
    let mut out = Vec::new();
    let Some(subs) = prop_arr(scope, obj, "_subs") else {
        return out;
    };
    let sub_len = subs.length().min(MAX_PATH_SUBS as u32);
    let mut total_pts = 0usize;
    for i in 0..sub_len {
        if total_pts >= MAX_PATH_TOTAL_PTS || ((i & 0x3ff) == 0 && scope.is_execution_terminating())
        {
            break;
        }
        let Some(s) = idx_obj(scope, subs, i) else {
            continue;
        };
        let Some(pa) = prop_arr(scope, s, "p") else {
            continue;
        };
        let closed = prop_bool(scope, s, "c");
        let pt_len = pa.length().min(MAX_PATH_PTS_PER_SUB as u32);
        let mut pts = Vec::with_capacity(pt_len.min(4096) as usize);
        for j in 0..pt_len {
            if total_pts >= MAX_PATH_TOTAL_PTS
                || ((j & 0x3ff) == 0 && scope.is_execution_terminating())
            {
                break;
            }
            if let Some(pt) = idx_arr(scope, pa, j) {
                pts.push([
                    idx_f64(scope, pt, 0).unwrap_or(0.0),
                    idx_f64(scope, pt, 1).unwrap_or(0.0),
                ]);
                total_pts += 1;
            }
        }
        out.push(SubPath { pts, closed });
    }
    out
}

enum SvgTok {
    Cmd(char),
    Num(f64),
}

fn tokenize_svg_path(d: &str) -> Vec<SvgTok> {
    let mut out = Vec::new();
    let bytes = d.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(
            b,
            b'M' | b'm'
                | b'Z'
                | b'z'
                | b'L'
                | b'l'
                | b'H'
                | b'h'
                | b'V'
                | b'v'
                | b'C'
                | b'c'
                | b'S'
                | b's'
                | b'Q'
                | b'q'
                | b'T'
                | b't'
                | b'A'
                | b'a'
        ) {
            out.push(SvgTok::Cmd(b as char));
            i += 1;
            continue;
        }
        if b == b'+' || b == b'-' || b == b'.' || b.is_ascii_digit() {
            let start = i;
            if bytes[i] == b'+' || bytes[i] == b'-' {
                i += 1;
            }
            let mut has_digit = false;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                has_digit = true;
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'.' {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    has_digit = true;
                    i += 1;
                }
            }
            if has_digit && i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                let save = i;
                i += 1;
                if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                    i += 1;
                }
                let mut exp_digits = false;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    exp_digits = true;
                    i += 1;
                }
                if !exp_digits {
                    i = save;
                }
            }
            if has_digit {
                if let Ok(v) = d[start..i].parse::<f64>() {
                    out.push(SvgTok::Num(if v.is_finite() { v } else { 0.0 }));
                }
                continue;
            }
        }
        i += 1;
    }
    out
}

fn p2d_ab<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::ArrayBuffer>> {
    priv_get(scope, this, PRIV_P2D_ST).and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
}

webidl_cb!(fn cb_p2d_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(scope,
            "Failed to construct 'Path2D': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let this = args.this();
    let ab = new_p2d_ab(scope, INIT_BUF_BYTES);
    priv_set(scope, this, PRIV_P2D_ST, ab.into());

    let d = args.get(0);
    if d.is_string() {
        let s = d.to_rust_string_lossy(scope);
        if !s.is_empty() {
            let mut np = NativePath2D::default();
            np.parse_svg(&s);
            let _ = ab_p2d_write_native(scope, this, ab, &np);
        }
    } else if let Some(other) = as_obj(d)
        && is_path2d_like(scope, other)
    {
        let subs = extract_p2d_subs(scope, other);
        let mut np = NativePath2D::default();
        for s in subs {
            np.total_pts += s.pts.len();
            np.subs.push(s);
        }
        let _ = ab_p2d_write_native(scope, this, ab, &np);
    }
    rv.set(this.into());
});

webidl_cb!(fn cb_p2d_method(scope, args) -> Option<()> {
    let kind = args.data().int32_value(scope).unwrap_or(0);
    #[rustfmt::skip]
    const P2D_ARITY: [(&str, u8, i32); 10] = [
        ("moveTo", 2, 1), ("lineTo", 2, 2), ("closePath", 0, 3), ("rect", 4, 9),
        ("bezierCurveTo", 6, 4), ("quadraticCurveTo", 4, 5), ("arc", 5, 6),
        ("ellipse", 7, 8), ("arcTo", 5, 7), ("addPath", 1, -1),
    ];
    let &(mname, min_args, c2d_op) = P2D_ARITY.get(kind as usize)?;
    if min_args > 0
        && !crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            args.length(),
            i32::from(min_args),
            "Path2D",
            mname,
        )
    {
        return None;
    }
    let this = args.this();
    let ab = p2d_ab(scope, this)?;
    if c2d_op >= 0 {
        let cmd = parse_c2d_path_cmd(scope, "Path2D", c2d_op, &args)?;
        match cmd {
            C2dPathCmd::MoveTo(x, y) => {
                let _ = ab_p2d_move_to(scope, this, ab, x, y);
            }
            C2dPathCmd::LineTo(x, y) => {
                let _ = ab_p2d_line_to(scope, this, ab, x, y);
            }
            C2dPathCmd::ClosePath => ab_p2d_close_path(ab),
            C2dPathCmd::Rect(x, y, w, h) => {
                let ab = ab_p2d_move_to(scope, this, ab, x, y);
                let ab = ab_p2d_push_pts(scope, this, ab, &[[x + w, y], [x + w, y + h], [x, y + h]]);
                ab_p2d_close_path(ab);
            }
            C2dPathCmd::BezierTo(c1x, c1y, c2x, c2y, x, y) => {
                let ab = ab_p2d_ensure_cur(scope, this, ab);
                let (x0, y0) = {
                    let bs = ab.get_backing_store();
                    (rd_f64(&bs, 16), rd_f64(&bs, 24))
                };
                let pts = sample_cubic(x0, y0, c1x, c1y, c2x, c2y, x, y);
                let ab = ab_p2d_push_pts(scope, this, ab, &pts);
                let bs = ab.get_backing_store();
                wr_f64(&bs, 16, x);
                wr_f64(&bs, 24, y);
                wr_f64(&bs, 48, c2x);
                wr_f64(&bs, 56, c2y);
                wr_u32(&bs, 8, (rd_u32(&bs, 8) & !LCT_MASK) | (1 << LCT_SHIFT));
            }
            C2dPathCmd::QuadTo(cx, cy, x, y) => {
                let ab = ab_p2d_ensure_cur(scope, this, ab);
                let (x0, y0) = {
                    let bs = ab.get_backing_store();
                    (rd_f64(&bs, 16), rd_f64(&bs, 24))
                };
                let pts = sample_quad(x0, y0, cx, cy, x, y);
                let ab = ab_p2d_push_pts(scope, this, ab, &pts);
                let bs = ab.get_backing_store();
                wr_f64(&bs, 16, x);
                wr_f64(&bs, 24, y);
                wr_f64(&bs, 48, cx);
                wr_f64(&bs, 56, cy);
                wr_u32(&bs, 8, (rd_u32(&bs, 8) & !LCT_MASK) | (2 << LCT_SHIFT));
            }
            C2dPathCmd::Arc(x, y, r, s, e, ccw) => {
                let _ = ab_p2d_ellipse(scope, this, ab, x, y, r, r, 0.0, s, e, ccw);
            }
            C2dPathCmd::Ellipse(x, y, rx, ry, rot, s, e, ccw) => {
                let _ = ab_p2d_ellipse(scope, this, ab, x, y, rx, ry, rot, s, e, ccw);
            }
            C2dPathCmd::ArcTo(x1, y1, x2, y2, r) => {
                let (x0, y0) = {
                    let bs = ab.get_backing_store();
                    (rd_f64(&bs, 16), rd_f64(&bs, 24))
                };
                let Some((ax, ay, bx, by, sa, ea, ccw)) = compute_arc_to(x0, y0, x1, y1, x2, y2, r)
                else {
                    let _ = ab_p2d_line_to(scope, this, ab, x1, y1);
                    return None;
                };
                let ab = ab_p2d_line_to(scope, this, ab, ax, ay);
                let ab = ab_p2d_ellipse(scope, this, ab, x1, y1, r, r, 0.0, sa, ea, ccw);
                let bs = ab.get_backing_store();
                wr_f64(&bs, 16, bx);
                wr_f64(&bs, 24, by);
            }
            C2dPathCmd::Clear => {}
        }
        return None;
    }
    // addPath(path, transform?)
    let path = as_obj(args.get(0))?;
    if !is_path2d_like(scope, path) {
        return None;
    }
    let xf: Option<[f64; 6]> = as_obj(args.get(1)).map(|m| {
        if let Some(ma) = as_arr(m) {
            let g = |sc: &mut v8::PinScope<'_, '_>, idx: u32, def: f64| {
                idx_f64(sc, ma, idx).unwrap_or(def)
            };
            [
                g(scope, 0, 1.0),
                g(scope, 1, 0.0),
                g(scope, 2, 0.0),
                g(scope, 3, 1.0),
                g(scope, 4, 0.0),
                g(scope, 5, 0.0),
            ]
        } else {
            let g = |sc: &mut v8::PinScope<'_, '_>, k: &str, def: f64| {
                get_prop(sc, m, k)
                    .filter(|v| !v.is_null_or_undefined())
                    .and_then(|v| v.number_value(sc))
                    .unwrap_or(def)
            };
            [
                g(scope, "a", 1.0),
                g(scope, "b", 0.0),
                g(scope, "c", 0.0),
                g(scope, "d", 1.0),
                g(scope, "e", 0.0),
                g(scope, "f", 0.0),
            ]
        }
    });
    let other_subs = extract_p2d_subs(scope, path);
    let mut extra = 0usize;
    for s in &other_subs {
        extra = extra
            .saturating_add(8)
            .saturating_add(s.pts.len().saturating_mul(16));
    }
    let ab = ensure_p2d_cap(scope, this, ab, extra);
    let bs = ab.get_backing_store();
    let mut used = rd_u32(&bs, 0) as usize;
    let mut total_pts = rd_u32(&bs, 12) as usize;
    for s in other_subs {
        if total_pts >= MAX_PATH_TOTAL_PTS || used + 8 > bs.len() {
            break;
        }
        let rec_off = used;
        used += 8;
        let mut cnt = 0u32;
        for [px, py] in s.pts {
            if total_pts >= MAX_PATH_TOTAL_PTS || used + 16 > bs.len() {
                break;
            }
            let (nx, ny) = match xf {
                Some(m) => (m[0] * px + m[2] * py + m[4], m[1] * px + m[3] * py + m[5]),
                None => (px, py),
            };
            wr_f64(&bs, used, nx);
            wr_f64(&bs, used + 8, ny);
            used += 16;
            cnt += 1;
            total_pts += 1;
        }
        wr_u32(&bs, rec_off, cnt);
        wr_u32(&bs, rec_off + 4, u32::from(s.closed));
    }
    wr_u32(&bs, 0, used as u32);
    wr_u32(&bs, 4, 0);
    wr_u32(&bs, 8, 0);
    wr_u32(&bs, 12, total_pts as u32);
});

pub fn install_path2d(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if get_prop(scope, global, "Path2D").is_some_and(|v| !v.is_undefined()) {
        return;
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let ctor = mk_ctor(scope, cb_p2d_ctor, "Path2D", 0, undef);
    let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();

    let methods = [
        ("moveTo", 2, 0),
        ("lineTo", 2, 1),
        ("closePath", 0, 2),
        ("rect", 4, 3),
        ("bezierCurveTo", 6, 4),
        ("quadraticCurveTo", 4, 5),
        ("arc", 5, 6),
        ("ellipse", 7, 7),
        ("arcTo", 5, 8),
        ("addPath", 1, 9),
    ];
    for (name, len, kind) in methods {
        let d: Local<v8::Value> = v8::Integer::new(scope, kind).into();
        let f = mk_fn(scope, cb_p2d_method, name, len, d);
        set_prop(scope, proto, name, f.into());
    }
    set_prop(scope, global, "Path2D", ctor.into());
}
