//! Canvas2D state backing store, 2D affine matrix algebra,
//! scanline fill/stroke rasterizer, and `Path2D` subpath extraction.

use std::cell::Cell;
use v8::Local;

use super::canvas_api::PRIV_C2D_ATTR;
use super::canvas_font::PRIV_C2D_FONT;
use crate::webidl::core::v8_util::{
    as_obj, idx_arr, idx_f64, idx_obj, priv_get_obj, priv_set, prop_arr, prop_bool, prop_fn,
    prop_i32, set_prop_i32,
};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};

pub(crate) const MAX_C2D_BYTES: usize = 128 * 1024 * 1024;
const PRIV_C2D_ST: &[u8] = b"diting#c2d_st";

pub(crate) use crate::webidl::core::v8_helpers::js_round;

pub(crate) fn c2d_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    priv_get_obj(scope, ctx, PRIV_C2D_ST)
}

pub(crate) fn init_c2d_state(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Object>,
    w: i32,
    h: i32,
    reset_comp: bool,
) {
    let w = w.clamp(0, 16384);
    let h = h.clamp(0, 16384);
    let byte_len = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if byte_len > MAX_C2D_BYTES {
        return;
    }
    let ab = v8::ArrayBuffer::new(scope, byte_len);
    let Some(buf) = v8::Uint8ClampedArray::new(scope, ab, 0, byte_len) else {
        return;
    };
    let st = v8::Object::new(scope);
    let wv = v8::Integer::new(scope, w);
    let hv = v8::Integer::new(scope, h);
    set_prop(scope, st, "w", wv.into());
    set_prop(scope, st, "h", hv.into());
    set_prop(scope, st, "ab", ab.into());
    set_prop(scope, st, "buf", buf.into());

    let m = mk_mat_arr(scope, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    set_prop(scope, st, "m", m.into());
    let null_v: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, st, "p2d", null_v);
    set_prop(scope, st, "clip", null_v);
    let stack = v8::Array::new(scope, 0);
    set_prop(scope, st, "stack", stack.into());
    set_prop_i32(scope, st, "dirtyGen", 1);
    set_prop_i32(scope, st, "flushedGen", 0);

    priv_set(scope, ctx, PRIV_C2D_ST, st.into());
    if let Some(attr_st) = priv_get_obj(scope, ctx, PRIV_C2D_ATTR) {
        super::canvas_api::fill_state_defaults(scope, attr_st);
    }
    let undef = v8::undefined(scope);
    priv_set(scope, ctx, PRIV_C2D_FONT, undef.into());

    let blk = v8_str(scope, "#000000");
    let one = v8::Number::new(scope, 1.0);
    let fnt = v8_str(scope, "10px sans-serif");
    let start_s = v8_str(scope, "start");
    let alpha_s = v8_str(scope, "alphabetic");
    let comp = v8_str(scope, "source-over");
    let _ = reset_comp;
    set_prop(scope, ctx, "fillStyle", blk.into());
    set_prop(scope, ctx, "strokeStyle", blk.into());
    set_prop(scope, ctx, "lineWidth", one.into());
    set_prop(scope, ctx, "font", fnt.into());
    set_prop(scope, ctx, "textAlign", start_s.into());
    set_prop(scope, ctx, "textBaseline", alpha_s.into());
    set_prop(scope, ctx, "globalAlpha", one.into());
    set_prop(scope, ctx, "globalCompositeOperation", comp.into());
}

pub(crate) fn mk_mat_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    m: [f64; 6],
) -> Local<'s, v8::Array> {
    let arr = v8::Array::new(scope, 6);
    for (i, &v) in m.iter().enumerate() {
        let nv = v8::Number::new(scope, v);
        arr.set_index(scope, i as u32, nv.into());
    }
    arr
}

pub(crate) fn read_mat(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) -> [f64; 6] {
    let mut out = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    if let Some(arr) = prop_arr(scope, st, "m") {
        for (i, slot) in out.iter_mut().enumerate() {
            if let Some(n) = idx_f64(scope, arr, i as u32) {
                *slot = n;
            }
        }
    }
    out
}

pub(crate) fn write_mat(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>, m: [f64; 6]) {
    let arr = mk_mat_arr(scope, m);
    set_prop(scope, st, "m", arr.into());
}

#[inline]
pub(crate) fn mul_mat(m: [f64; 6], o: [f64; 6]) -> [f64; 6] {
    [
        m[0] * o[0] + m[2] * o[1],
        m[1] * o[0] + m[3] * o[1],
        m[0] * o[2] + m[2] * o[3],
        m[1] * o[2] + m[3] * o[3],
        m[0] * o[4] + m[2] * o[5] + m[4],
        m[1] * o[4] + m[3] * o[5] + m[5],
    ]
}

#[inline]
pub(crate) fn tp_pt(m: [f64; 6], x: f64, y: f64) -> [f64; 2] {
    [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]
}

#[inline]
pub(crate) fn inv_pt(m: [f64; 6], x: f64, y: f64) -> [f64; 2] {
    let det = m[0] * m[3] - m[1] * m[2];
    if det == 0.0 || !det.is_finite() {
        return [x, y];
    }
    [
        (m[3] * (x - m[4]) - m[2] * (y - m[5])) / det,
        (m[0] * (y - m[5]) - m[1] * (x - m[4])) / det,
    ]
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn c2d_set_pixel(
    buf: &[Cell<u8>],
    clip: Option<&[Cell<u8>]>,
    w: i32,
    h: i32,
    global_alpha: f64,
    x: i32,
    y: i32,
    rgba: [u8; 4],
) {
    if x < 0 || x >= w || y < 0 || y >= h {
        return;
    }
    let pix = (y as usize) * (w as usize) + (x as usize);
    if let Some(cm) = clip
        && (pix >= cm.len() || cm[pix].get() == 0)
    {
        return;
    }
    let idx = pix * 4;
    if idx + 3 >= buf.len() {
        return;
    }
    let alpha = (f64::from(rgba[3]) / 255.0) * global_alpha;
    let inv = 1.0 - alpha;
    buf[idx].set(js_round(f64::from(rgba[0]) * alpha + f64::from(buf[idx].get()) * inv) as u8);
    buf[idx + 1]
        .set(js_round(f64::from(rgba[1]) * alpha + f64::from(buf[idx + 1].get()) * inv) as u8);
    buf[idx + 2]
        .set(js_round(f64::from(rgba[2]) * alpha + f64::from(buf[idx + 2].get()) * inv) as u8);
    let a_out =
        js_round(f64::from(rgba[3]) * alpha + f64::from(buf[idx + 3].get()) * inv).min(255.0) as u8;
    buf[idx + 3].set(a_out);
}

#[inline]
pub(crate) fn mark_c2d_dirty(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) {
    let cur = prop_i32(scope, st, "dirtyGen").unwrap_or(0);
    let next = cur.wrapping_add(1);
    set_prop_i32(scope, st, "dirtyGen", if next <= 0 { 1 } else { next });
}

#[inline]
fn fill_opaque_slice(slice: &[Cell<u8>], rgba: [u8; 4]) {
    let [r, g, b, a] = rgba;
    if r == g && g == b && b == a {
        for cell in slice {
            cell.set(r);
        }
    } else {
        for px in slice.as_chunks::<4>().0 {
            px[0].set(r);
            px[1].set(g);
            px[2].set(b);
            px[3].set(a);
        }
    }
}

/// Fast bulk axis-aligned unclipped rectangle fill directly on the V8 backing
/// store (`&[Cell<u8>]`). Caller guarantees `0 <= x0 < x1 <= w` and `0 <= y0 < y1 <= h`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn c2d_fill_rect_unclipped(
    buf: &[Cell<u8>],
    w: i32,
    h: i32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    global_alpha: f64,
    rgba: [u8; 4],
) -> bool {
    if w <= 0 || h <= 0 || x0 >= x1 || y0 >= y1 || rgba[3] == 0 || global_alpha <= 0.0 {
        return false;
    }
    let stride = (w as usize).saturating_mul(4);
    let row_start_off = (x0 as usize).saturating_mul(4);
    let row_end_off = (x1 as usize).saturating_mul(4);
    let full_width = x0 == 0 && x1 == w;

    if global_alpha >= 1.0 && rgba[3] == 255 {
        if full_width {
            let start = (y0 as usize).saturating_mul(stride);
            let end = ((y1 as usize).saturating_mul(stride)).min(buf.len());
            if start >= end {
                return false;
            }
            fill_opaque_slice(&buf[start..end], rgba);
            return true;
        }
        let mut wrote = false;
        for py in (y0 as usize)..(y1 as usize) {
            let row_off = py.saturating_mul(stride);
            let start = row_off.saturating_add(row_start_off);
            let end = row_off.saturating_add(row_end_off).min(buf.len());
            if start >= end {
                break;
            }
            fill_opaque_slice(&buf[start..end], rgba);
            wrote = true;
        }
        return wrote;
    }

    let alpha = (f64::from(rgba[3]) / 255.0) * global_alpha;
    let inv = 1.0 - alpha;
    let sr = f64::from(rgba[0]) * alpha;
    let sg = f64::from(rgba[1]) * alpha;
    let sb = f64::from(rgba[2]) * alpha;
    let sa = f64::from(rgba[3]) * alpha;
    let npix = ((x1 - x0) as usize).saturating_mul((y1 - y0) as usize);

    if npix >= 64 {
        let mut lut_r = [0u8; 256];
        let mut lut_g = [0u8; 256];
        let mut lut_b = [0u8; 256];
        let mut lut_a = [0u8; 256];
        for d in 0..256usize {
            let df = (d as f64) * inv;
            lut_r[d] = js_round(sr + df) as u8;
            lut_g[d] = js_round(sg + df) as u8;
            lut_b[d] = js_round(sb + df) as u8;
            lut_a[d] = js_round(sa + df).min(255.0) as u8;
        }
        if full_width {
            let start = (y0 as usize).saturating_mul(stride);
            let end = ((y1 as usize).saturating_mul(stride)).min(buf.len());
            if start >= end {
                return false;
            }
            for px in buf[start..end].as_chunks::<4>().0 {
                px[0].set(lut_r[px[0].get() as usize]);
                px[1].set(lut_g[px[1].get() as usize]);
                px[2].set(lut_b[px[2].get() as usize]);
                px[3].set(lut_a[px[3].get() as usize]);
            }
            return true;
        }
        let mut wrote = false;
        for py in (y0 as usize)..(y1 as usize) {
            let row_off = py.saturating_mul(stride);
            let start = row_off.saturating_add(row_start_off);
            let end = row_off.saturating_add(row_end_off).min(buf.len());
            if start >= end {
                break;
            }
            for px in buf[start..end].as_chunks::<4>().0 {
                px[0].set(lut_r[px[0].get() as usize]);
                px[1].set(lut_g[px[1].get() as usize]);
                px[2].set(lut_b[px[2].get() as usize]);
                px[3].set(lut_a[px[3].get() as usize]);
            }
            wrote = true;
        }
        return wrote;
    }

    let mut wrote = false;
    for py in (y0 as usize)..(y1 as usize) {
        let row_off = py.saturating_mul(stride);
        let start = row_off.saturating_add(row_start_off);
        let end = row_off.saturating_add(row_end_off).min(buf.len());
        if start >= end {
            break;
        }
        for px in buf[start..end].as_chunks::<4>().0 {
            px[0].set(js_round(sr + f64::from(px[0].get()) * inv) as u8);
            px[1].set(js_round(sg + f64::from(px[1].get()) * inv) as u8);
            px[2].set(js_round(sb + f64::from(px[2].get()) * inv) as u8);
            px[3].set(js_round(sa + f64::from(px[3].get()) * inv).min(255.0) as u8);
        }
        wrote = true;
    }
    wrote
}

/// Fast bulk axis-aligned unclipped zero-fill for `clearRect`.
pub(crate) fn c2d_clear_rect_unclipped(
    buf: &[Cell<u8>],
    w: i32,
    h: i32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) -> bool {
    if w <= 0 || h <= 0 || x0 >= x1 || y0 >= y1 {
        return false;
    }
    let stride = (w as usize).saturating_mul(4);
    if x0 == 0 && x1 == w {
        let start = (y0 as usize).saturating_mul(stride);
        let end = ((y1 as usize).saturating_mul(stride)).min(buf.len());
        if start >= end {
            return false;
        }
        for cell in &buf[start..end] {
            cell.set(0);
        }
        return true;
    }
    let row_start_off = (x0 as usize).saturating_mul(4);
    let row_end_off = (x1 as usize).saturating_mul(4);
    let mut wrote = false;
    for py in (y0 as usize)..(y1 as usize) {
        let row_off = py.saturating_mul(stride);
        let start = row_off.saturating_add(row_start_off);
        let end = row_off.saturating_add(row_end_off).min(buf.len());
        if start >= end {
            break;
        }
        for cell in &buf[start..end] {
            cell.set(0);
        }
        wrote = true;
    }
    wrote
}

pub(crate) fn each_span(
    polys: &[Vec<[f64; 2]>],
    evenodd: bool,
    w: i32,
    h: i32,
    mut f: impl FnMut(i32, i32, i32),
) {
    let mut edges: Vec<[f64; 4]> = Vec::new();
    let mut ylo = f64::INFINITY;
    let mut yhi = f64::NEG_INFINITY;
    let mut push = |x1: f64, y1: f64, x2: f64, y2: f64| {
        if y1 == y2 {
            return;
        }
        edges.push([x1, y1, x2, y2]);
        ylo = ylo.min(y1).min(y2);
        yhi = yhi.max(y1).max(y2);
    };
    for pts in polys {
        if pts.len() < 2 {
            continue;
        }
        let mut p = pts[0];
        for &pt in &pts[1..] {
            push(p[0], p[1], pt[0], pt[1]);
            p = pt;
        }
        push(p[0], p[1], pts[0][0], pts[0][1]);
    }
    if edges.is_empty() || !ylo.is_finite() || !yhi.is_finite() {
        return;
    }
    let py0 = (ylo.floor() as i32).max(0);
    let py1 = (yhi.ceil() as i32).min(h - 1);
    let mut evs: Vec<(f64, i32)> = Vec::new();
    for py in py0..=py1 {
        let yc = py as f64 + 0.5;
        evs.clear();
        for e in &edges {
            if (e[1] <= yc && yc < e[3]) || (e[3] <= yc && yc < e[1]) {
                let t = (yc - e[1]) / (e[3] - e[1]);
                evs.push((e[0] + t * (e[2] - e[0]), if e[3] > e[1] { 1 } else { -1 }));
            }
        }
        if evs.is_empty() {
            continue;
        }
        evs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut wind = 0i32;
        let mut span = 0.0;
        let mut open = false;
        for &(ex, dw) in &evs {
            wind += dw;
            let inside = if evenodd { wind % 2 != 0 } else { wind != 0 };
            if inside && !open {
                span = ex;
                open = true;
            } else if !inside && open {
                let px0 = ((span - 0.5).ceil() as i32).max(0);
                let px1 = ((ex - 0.5).ceil() as i32).min(w);
                f(py, px0, px1);
                open = false;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn stamp_seg(
    buf: &[Cell<u8>],
    clip: Option<&[Cell<u8>]>,
    w: i32,
    h: i32,
    g_alpha: f64,
    p: [f64; 2],
    q: [f64; 2],
    rad: i32,
    rgba: [u8; 4],
) {
    if ![p[0], p[1], q[0], q[1]].iter().all(|v| v.is_finite()) || w <= 0 || h <= 0 {
        return;
    }
    let rad = rad.clamp(1, w.max(h).max(1));
    let min_x = p[0].min(q[0]) - rad as f64;
    let max_x = p[0].max(q[0]) + rad as f64;
    let min_y = p[1].min(q[1]) - rad as f64;
    let max_y = p[1].max(q[1]) + rad as f64;
    if max_x < 0.0 || min_x >= w as f64 || max_y < 0.0 || min_y >= h as f64 {
        return;
    }
    let dx = q[0] - p[0];
    let dy = q[1] - p[1];
    // For thick strokes (`rad > 2`), scan the clipped canvas bounding box once
    // instead of sweeping a `(2*rad+1)^2` stamp at every step along the line
    // (which hit 275B iterations on a 4096px thick diagonal stroke).
    if rad > 2 {
        let bx0 = (min_x.floor() as i32).max(0);
        let bx1 = (max_x.ceil() as i32).min(w - 1);
        let by0 = (min_y.floor() as i32).max(0);
        let by1 = (max_y.ceil() as i32).min(h - 1);
        let len2 = dx * dx + dy * dy;
        let reach = rad as f64 + 0.5;
        for py in by0..=by1 {
            let fy = py as f64;
            for px in bx0..=bx1 {
                let fx = px as f64;
                let t = if len2 > 0.0 {
                    (((fx - p[0]) * dx + (fy - p[1]) * dy) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let cx = p[0] + dx * t;
                let cy = p[1] + dy * t;
                if (fx - cx).abs() <= reach && (fy - cy).abs() <= reach {
                    c2d_set_pixel(buf, clip, w, h, g_alpha, px, py, rgba);
                }
            }
        }
        return;
    }
    let steps = (((dx.abs() + dy.abs()) * 2.0).ceil() as i64).clamp(1, 32768) as i32;
    for i in 0..=steps {
        let x = p[0] + dx * (i as f64) / (steps as f64);
        let y = p[1] + dy * (i as f64) / (steps as f64);
        for oy in -rad..=rad {
            for ox in -rad..=rad {
                c2d_set_pixel(
                    buf,
                    clip,
                    w,
                    h,
                    g_alpha,
                    js_round(x + ox as f64) as i32,
                    js_round(y + oy as f64) as i32,
                    rgba,
                );
            }
        }
    }
}

pub(crate) fn ensure_p2d<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(p) = get_prop(scope, st, "p2d")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj)
    {
        return Some(p);
    }
    let ctor = prop_fn(scope, global, "Path2D")?;
    let p = ctor.new_instance(scope, &[])?;
    set_prop(scope, st, "p2d", p.into());
    Some(p)
}

pub(crate) struct SubPath {
    pub(crate) pts: Vec<[f64; 2]>,
    pub(crate) closed: bool,
}

pub(crate) fn extract_subs(
    scope: &mut v8::PinScope<'_, '_>,
    p2d_or_subs_owner: Local<'_, v8::Object>,
) -> Vec<SubPath> {
    const MAX_SUBS: u32 = 65_536;
    const MAX_PTS_PER_SUB: u32 = 65_536;
    const MAX_TOTAL_PTS: usize = 262_144;
    let Some(subs) = prop_arr(scope, p2d_or_subs_owner, "_subs") else {
        return Vec::new();
    };
    let sub_len = subs.length().min(MAX_SUBS);
    let mut out = Vec::with_capacity(sub_len.min(4096) as usize);
    let mut total_pts = 0usize;
    for i in 0..sub_len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        let Some(s) = idx_obj(scope, subs, i) else {
            continue;
        };
        let Some(pa) = prop_arr(scope, s, "p") else {
            continue;
        };
        let closed = prop_bool(scope, s, "c");
        let pt_len = pa.length().min(MAX_PTS_PER_SUB);
        let mut pts = Vec::with_capacity(pt_len.min(4096) as usize);
        for j in 0..pt_len {
            if total_pts >= MAX_TOTAL_PTS || ((j & 0x3ff) == 0 && scope.is_execution_terminating())
            {
                break;
            }
            if let Some(pt) = idx_arr(scope, pa, j) {
                let px = idx_f64(scope, pt, 0).unwrap_or(0.0);
                let py = idx_f64(scope, pt, 1).unwrap_or(0.0);
                pts.push([px, py]);
                total_pts += 1;
            }
        }
        out.push(SubPath { pts, closed });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_buf(w: i32, h: i32, fill: [u8; 4]) -> Vec<Cell<u8>> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            for b in fill {
                out.push(Cell::new(b));
            }
        }
        out
    }

    fn snap(buf: &[Cell<u8>]) -> Vec<u8> {
        buf.iter().map(Cell::get).collect()
    }

    #[test]
    fn bulk_fill_and_clear_rect_match_pixel_reference() {
        let (w, h) = (24, 16);
        let init = [10u8, 40, 90, 200];

        // 1. Opaque full-width fill (non-uniform & uniform white)
        for rgba in [[12, 34, 56, 255], [255, 255, 255, 255]] {
            let fast = mk_buf(w, h, init);
            let ref_buf = mk_buf(w, h, init);
            assert!(c2d_fill_rect_unclipped(&fast, w, h, 0, 2, w, 12, 1.0, rgba));
            for py in 2..12 {
                for px in 0..w {
                    c2d_set_pixel(&ref_buf, None, w, h, 1.0, px, py, rgba);
                }
            }
            assert_eq!(snap(&fast), snap(&ref_buf));
        }

        // 2. Opaque sub-rect fill
        let fast = mk_buf(w, h, init);
        let ref_buf = mk_buf(w, h, init);
        let rgba = [200, 100, 50, 255];
        assert!(c2d_fill_rect_unclipped(
            &fast, w, h, 3, 4, 19, 13, 1.0, rgba
        ));
        for py in 4..13 {
            for px in 3..19 {
                c2d_set_pixel(&ref_buf, None, w, h, 1.0, px, py, rgba);
            }
        }
        assert_eq!(snap(&fast), snap(&ref_buf));

        // 3. Partial alpha (< 64 px direct path and >= 64 px LUT path) bit-exact vs c2d_set_pixel
        for (x0, y0, x1, y1, ga, rgba) in [
            (1, 1, 6, 5, 0.5, [240, 80, 30, 255]),     // 20 px (direct)
            (2, 2, 20, 14, 0.75, [15, 220, 130, 180]), // 216 px (LUT)
            (0, 0, w, h, 0.35, [250, 10, 200, 128]),   // full-width LUT
        ] {
            let mut fast = mk_buf(w, h, init);
            let ref_buf = mk_buf(w, h, init);
            // Vary initial pixel bytes across the buffer to exercise all LUT buckets
            for (i, c) in fast.iter_mut().enumerate() {
                let v = ((i * 37) % 256) as u8;
                c.set(v);
                ref_buf[i].set(v);
            }
            assert!(c2d_fill_rect_unclipped(
                &fast, w, h, x0, y0, x1, y1, ga, rgba
            ));
            for py in y0..y1 {
                for px in x0..x1 {
                    c2d_set_pixel(&ref_buf, None, w, h, ga, px, py, rgba);
                }
            }
            assert_eq!(snap(&fast), snap(&ref_buf));
        }

        // 4. Zero-alpha / zero-globalAlpha early no-op
        let fast = mk_buf(w, h, init);
        assert!(!c2d_fill_rect_unclipped(
            &fast,
            w,
            h,
            0,
            0,
            w,
            h,
            1.0,
            [100, 100, 100, 0]
        ));
        assert!(!c2d_fill_rect_unclipped(
            &fast,
            w,
            h,
            0,
            0,
            w,
            h,
            0.0,
            [100, 100, 100, 255]
        ));
        assert_eq!(snap(&fast), snap(&mk_buf(w, h, init)));

        // 5. clearRect (sub-rect & full-width) zeroes only target pixels
        let buf = mk_buf(w, h, [77, 88, 99, 255]);
        assert!(c2d_clear_rect_unclipped(&buf, w, h, 5, 3, 15, 10));
        for py in 0..h {
            for px in 0..w {
                let idx = ((py * w + px) * 4) as usize;
                let got = [
                    buf[idx].get(),
                    buf[idx + 1].get(),
                    buf[idx + 2].get(),
                    buf[idx + 3].get(),
                ];
                let expected = if (5..15).contains(&px) && (3..10).contains(&py) {
                    [0, 0, 0, 0]
                } else {
                    [77, 88, 99, 255]
                };
                assert_eq!(got, expected, "pixel ({px},{py})");
            }
        }
        assert!(c2d_clear_rect_unclipped(&buf, w, h, 0, 0, w, h));
        assert!(buf.iter().all(|c| c.get() == 0));
    }
}
