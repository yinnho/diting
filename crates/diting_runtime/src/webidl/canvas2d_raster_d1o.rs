//! Phase D1o: Canvas2D state backing store, 2D affine matrix algebra,
//! scanline fill/stroke rasterizer, and `Path2D` subpath extraction.

use std::cell::Cell;
use v8::Local;

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::finalize_window::{wm_get, wm_set};

pub(super) const MAX_C2D_BYTES: usize = 128 * 1024 * 1024;

/// Exact ECMAScript `Math.round(n)`.
#[inline]
pub(super) fn js_round(n: f64) -> f64 {
    if !n.is_finite() || n == 0.0 {
        return 0.0;
    }
    let f = n.floor();
    if n - f >= 0.5 {
        f + 1.0
    } else {
        f
    }
}

pub(super) fn c2d_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let wm = get_prop(scope, global, "__diting_c2d_wm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    wm_get(scope, wm, ctx.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn init_c2d_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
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

    if let Some(wm) = get_prop(scope, global, "__diting_c2d_wm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        wm_set(scope, wm, ctx.into(), st.into());
    }
    if let Some(attr_wm) = get_prop(scope, global, "__diting_c2d_attr_wm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(attr_st) =
            wm_get(scope, attr_wm, ctx.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            super::canvas_api::fill_state_defaults(scope, attr_st);
        }
    }
    if let Some(font_wm) =
        get_prop(scope, global, "_dFontSlots").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = super::blob_form_d1e::call_method(scope, font_wm, "delete", &[ctx.into()]);
    }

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

pub(super) fn mk_mat_arr<'s>(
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

pub(super) fn read_mat(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) -> [f64; 6] {
    let mut out = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    if let Some(arr) = get_prop(scope, st, "m").and_then(|v| Local::<v8::Array>::try_from(v).ok()) {
        for (i, slot) in out.iter_mut().enumerate() {
            if let Some(n) = arr
                .get_index(scope, i as u32)
                .and_then(|v| v.number_value(scope))
            {
                *slot = n;
            }
        }
    }
    out
}

pub(super) fn write_mat(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>, m: [f64; 6]) {
    let arr = mk_mat_arr(scope, m);
    set_prop(scope, st, "m", arr.into());
}

#[inline]
pub(super) fn mul_mat(m: [f64; 6], o: [f64; 6]) -> [f64; 6] {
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
pub(super) fn tp_pt(m: [f64; 6], x: f64, y: f64) -> [f64; 2] {
    [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]
}

#[inline]
pub(super) fn inv_pt(m: [f64; 6], x: f64, y: f64) -> [f64; 2] {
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
pub(super) fn c2d_set_pixel(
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
    if let Some(cm) = clip {
        if pix >= cm.len() || cm[pix].get() == 0 {
            return;
        }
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

pub(super) fn each_span(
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
pub(super) fn stamp_seg(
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

pub(super) fn ensure_p2d<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(p) = get_prop(scope, st, "p2d")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(p);
    }
    let ctor =
        get_prop(scope, global, "Path2D").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let p = ctor.new_instance(scope, &[])?;
    set_prop(scope, st, "p2d", p.into());
    Some(p)
}

pub(super) struct SubPath {
    pub(super) pts: Vec<[f64; 2]>,
    pub(super) closed: bool,
}

pub(super) fn extract_subs(
    scope: &mut v8::PinScope<'_, '_>,
    p2d_or_subs_owner: Local<'_, v8::Object>,
) -> Vec<SubPath> {
    const MAX_SUBS: u32 = 65_536;
    const MAX_PTS_PER_SUB: u32 = 65_536;
    const MAX_TOTAL_PTS: usize = 262_144;
    let Some(subs) = get_prop(scope, p2d_or_subs_owner, "_subs")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return Vec::new();
    };
    let sub_len = subs.length().min(MAX_SUBS);
    let mut out = Vec::with_capacity(sub_len.min(4096) as usize);
    let mut total_pts = 0usize;
    for i in 0..sub_len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        let Some(s) = subs
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(pa) = get_prop(scope, s, "p").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let closed = get_prop(scope, s, "c").is_some_and(|v| v.boolean_value(scope));
        let pt_len = pa.length().min(MAX_PTS_PER_SUB);
        let mut pts = Vec::with_capacity(pt_len.min(4096) as usize);
        for j in 0..pt_len {
            if total_pts >= MAX_TOTAL_PTS || ((j & 0x3ff) == 0 && scope.is_execution_terminating())
            {
                break;
            }
            if let Some(pt) = pa
                .get_index(scope, j)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let px = pt
                    .get_index(scope, 0)
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let py = pt
                    .get_index(scope, 1)
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                pts.push([px, py]);
                total_pts += 1;
            }
        }
        out.push(SubPath { pts, closed });
    }
    out
}
