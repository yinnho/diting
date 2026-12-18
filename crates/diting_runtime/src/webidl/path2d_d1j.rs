//! Phase D1j: Native `Path2D` (2D canvas path geometry + SVG path-data parser).
//!
//! Replaces: `path2d.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_wrap_sel_d1h::{mk_ctor, mk_fn};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm};
use super::videoframe_d1j::vf_wm;

pub(crate) fn path2d_d1j_external_refs() -> [RawCb; 2] {
    [cb_p2d_ctor, cb_p2d_method]
}

// =========================================================================
// Path2D (path2d.js)
// =========================================================================
// State stored in WeakMap per Path2D instance as JS Array(8):
//  0: _subs (same Array also exposed as non-enumerable own `_subs` for canvas2d.js)
//  1: _cur (Object {p, c} | Null)
//  2: _cx (f64)
//  3: _cy (f64)
//  4: _sx (f64)
//  5: _sy (f64)
//  6: _lc (Array [x, y] | Null)
//  7: _lct (String "c" | "q" | Null)

fn p2d_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let wm = vf_wm(scope, global, slot)?;
    wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

fn p2d_f64(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>, idx: u32) -> f64 {
    st.get_index(scope, idx)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

fn p2d_push_pt(scope: &mut v8::PinScope<'_, '_>, cur: Local<'_, v8::Object>, x: f64, y: f64) {
    if let Some(pts) = get_prop(scope, cur, "p").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let pt = v8::Array::new(scope, 2);
        let vx = v8::Number::new(scope, x);
        let vy = v8::Number::new(scope, y);
        pt.set_index(scope, 0, vx.into());
        pt.set_index(scope, 1, vy.into());
        let len = pts.length();
        pts.set_index(scope, len, pt.into());
    }
}

fn p2d_clear_lc(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>) {
    let nv = v8::null(scope);
    st.set_index(scope, 6, nv.into());
    st.set_index(scope, 7, nv.into());
}

fn p2d_set_lc(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>, x: f64, y: f64, k: &str) {
    let pt = v8::Array::new(scope, 2);
    let vx = v8::Number::new(scope, x);
    let vy = v8::Number::new(scope, y);
    pt.set_index(scope, 0, vx.into());
    pt.set_index(scope, 1, vy.into());
    st.set_index(scope, 6, pt.into());
    let ks = v8_str(scope, k);
    st.set_index(scope, 7, ks.into());
}

fn p2d_move_to(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>, x: f64, y: f64) {
    let cur = v8::Object::new(scope);
    let pts = v8::Array::new(scope, 1);
    let pt = v8::Array::new(scope, 2);
    let vx = v8::Number::new(scope, x);
    let vy = v8::Number::new(scope, y);
    pt.set_index(scope, 0, vx.into());
    pt.set_index(scope, 1, vy.into());
    pts.set_index(scope, 0, pt.into());
    let fv = v8::Boolean::new(scope, false);
    set_prop(scope, cur, "p", pts.into());
    set_prop(scope, cur, "c", fv.into());
    if let Some(subs) = st
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let len = subs.length();
        subs.set_index(scope, len, cur.into());
    }
    st.set_index(scope, 1, cur.into());
    st.set_index(scope, 2, vx.into());
    st.set_index(scope, 3, vy.into());
    st.set_index(scope, 4, vx.into());
    st.set_index(scope, 5, vy.into());
    p2d_clear_lc(scope, st);
}

fn p2d_ensure_cur<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(c) = st
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|o| !o.is_null())
    {
        return Some(c);
    }
    let cx = p2d_f64(scope, st, 2);
    let cy = p2d_f64(scope, st, 3);
    p2d_move_to(scope, st, cx, cy);
    st.get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn p2d_line_to(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>, x: f64, y: f64) {
    let Some(cur) = p2d_ensure_cur(scope, st) else {
        return;
    };
    p2d_push_pt(scope, cur, x, y);
    let vx = v8::Number::new(scope, x);
    let vy = v8::Number::new(scope, y);
    st.set_index(scope, 2, vx.into());
    st.set_index(scope, 3, vy.into());
    p2d_clear_lc(scope, st);
}

fn p2d_close_path(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>) {
    if let Some(cur) = st
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|o| !o.is_null())
    {
        let tv = v8::Boolean::new(scope, true);
        set_prop(scope, cur, "c", tv.into());
        let nv = v8::null(scope);
        st.set_index(scope, 1, nv.into());
    }
    let sx = p2d_f64(scope, st, 4);
    let sy = p2d_f64(scope, st, 5);
    let vx = v8::Number::new(scope, sx);
    let vy = v8::Number::new(scope, sy);
    st.set_index(scope, 2, vx.into());
    st.set_index(scope, 3, vy.into());
    p2d_clear_lc(scope, st);
}

#[allow(clippy::too_many_arguments)]
fn p2d_bezier_to(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    c1x: f64,
    c1y: f64,
    c2x: f64,
    c2y: f64,
    x: f64,
    y: f64,
) {
    let Some(cur) = p2d_ensure_cur(scope, st) else {
        return;
    };
    let x0 = p2d_f64(scope, st, 2);
    let y0 = p2d_f64(scope, st, 3);
    for i in 1..=16 {
        let t = (i as f64) / 16.0;
        let u = 1.0 - t;
        let px = u * u * u * x0 + 3.0 * u * u * t * c1x + 3.0 * u * t * t * c2x + t * t * t * x;
        let py = u * u * u * y0 + 3.0 * u * u * t * c1y + 3.0 * u * t * t * c2y + t * t * t * y;
        p2d_push_pt(scope, cur, px, py);
    }
    let vx = v8::Number::new(scope, x);
    let vy = v8::Number::new(scope, y);
    st.set_index(scope, 2, vx.into());
    st.set_index(scope, 3, vy.into());
    p2d_set_lc(scope, st, c2x, c2y, "c");
}

fn p2d_quad_to(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    cx: f64,
    cy: f64,
    x: f64,
    y: f64,
) {
    let Some(cur) = p2d_ensure_cur(scope, st) else {
        return;
    };
    let x0 = p2d_f64(scope, st, 2);
    let y0 = p2d_f64(scope, st, 3);
    for i in 1..=16 {
        let t = (i as f64) / 16.0;
        let u = 1.0 - t;
        let px = u * u * x0 + 2.0 * u * t * cx + t * t * x;
        let py = u * u * y0 + 2.0 * u * t * cy + t * t * y;
        p2d_push_pt(scope, cur, px, py);
    }
    let vx = v8::Number::new(scope, x);
    let vy = v8::Number::new(scope, y);
    st.set_index(scope, 2, vx.into());
    st.set_index(scope, 3, vy.into());
    p2d_set_lc(scope, st, cx, cy, "q");
}

#[allow(clippy::too_many_arguments)]
fn p2d_ellipse(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    x: f64,
    y: f64,
    rx: f64,
    ry: f64,
    rot: f64,
    start: f64,
    end: f64,
    ccw: bool,
) {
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
        if d == 0.0 {
            0.0
        } else {
            -d
        }
    };
    let cos_r = rot.cos();
    let sin_r = rot.sin();
    let pt_at = |a: f64| -> (f64, f64) {
        let ex = rx * a.cos();
        let ey = ry * a.sin();
        (x + ex * cos_r - ey * sin_r, y + ex * sin_r + ey * cos_r)
    };
    let has_cur = st
        .get_index(scope, 1)
        .is_some_and(|v| v.is_object() && !v.is_null());
    let (p0x, p0y) = pt_at(start);
    if !has_cur {
        p2d_move_to(scope, st, p0x, p0y);
    } else {
        p2d_line_to(scope, st, p0x, p0y);
    }
    if sweep == 0.0 || (rx == 0.0 && ry == 0.0) {
        p2d_clear_lc(scope, st);
        return;
    }
    let n = ((sweep.abs() / (std::f64::consts::PI / 32.0)).ceil() as usize).clamp(8, 256);
    for i in 1..=n {
        let (px, py) = pt_at(start + sweep * (i as f64) / (n as f64));
        if let Some(cur) = st
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|o| !o.is_null())
        {
            p2d_push_pt(scope, cur, px, py);
        } else {
            p2d_move_to(scope, st, px, py);
        }
        let vx = v8::Number::new(scope, px);
        let vy = v8::Number::new(scope, py);
        st.set_index(scope, 2, vx.into());
        st.set_index(scope, 3, vy.into());
    }
    p2d_clear_lc(scope, st);
}

#[allow(clippy::too_many_arguments)]
fn p2d_svg_arc(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    mut rx: f64,
    mut ry: f64,
    rot_deg: f64,
    laf: f64,
    sf: f64,
    x2: f64,
    y2: f64,
) {
    let x1 = p2d_f64(scope, st, 2);
    let y1 = p2d_f64(scope, st, 3);
    if rx == 0.0 || ry == 0.0 || (x1 == x2 && y1 == y2) {
        p2d_line_to(scope, st, x2, y2);
        return;
    }
    rx = rx.abs();
    ry = ry.abs();
    let phi = rot_deg * std::f64::consts::PI / 180.0;
    let cph = phi.cos();
    let sph = phi.sin();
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
    let has_cur = st
        .get_index(scope, 1)
        .is_some_and(|v| v.is_object() && !v.is_null());
    if !has_cur {
        let px = cx + rx * a1.cos() * cph - ry * a1.sin() * sph;
        let py = cy + rx * a1.cos() * sph + ry * a1.sin() * cph;
        p2d_move_to(scope, st, px, py);
    }
    p2d_ellipse(scope, st, cx, cy, rx, ry, phi, a1, a1 + da, !sf_on);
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

fn p2d_parse_svg(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>, d: &str) {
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
                p2d_close_path(scope, st);
                continue;
            }
        }
        let rel = cmd.is_ascii_lowercase();
        let cu = cmd.to_ascii_uppercase();
        let cx = p2d_f64(scope, st, 2);
        let cy = p2d_f64(scope, st, 3);
        match cu {
            'M' | 'L' => {
                let x = next_num(&mut i) + if rel { cx } else { 0.0 };
                let y = next_num(&mut i) + if rel { cy } else { 0.0 };
                if cu == 'M' && pairs == 0 {
                    p2d_move_to(scope, st, x, y);
                } else {
                    p2d_line_to(scope, st, x, y);
                }
                pairs += 1;
            }
            'H' => {
                let x = next_num(&mut i) + if rel { cx } else { 0.0 };
                p2d_line_to(scope, st, x, cy);
            }
            'V' => {
                let y = next_num(&mut i) + if rel { cy } else { 0.0 };
                p2d_line_to(scope, st, cx, y);
            }
            'C' => {
                let ox = if rel { cx } else { 0.0 };
                let oy = if rel { cy } else { 0.0 };
                let c1x = next_num(&mut i) + ox;
                let c1y = next_num(&mut i) + oy;
                let c2x = next_num(&mut i) + ox;
                let c2y = next_num(&mut i) + oy;
                let x = next_num(&mut i) + ox;
                let y = next_num(&mut i) + oy;
                p2d_bezier_to(scope, st, c1x, c1y, c2x, c2y, x, y);
            }
            'S' => {
                let (lcx, lcy) = if st
                    .get_index(scope, 7)
                    .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == "c")
                {
                    if let Some(lc) = st
                        .get_index(scope, 6)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        let lx = lc
                            .get_index(scope, 0)
                            .and_then(|v| v.number_value(scope))
                            .unwrap_or(cx);
                        let ly = lc
                            .get_index(scope, 1)
                            .and_then(|v| v.number_value(scope))
                            .unwrap_or(cy);
                        (2.0 * cx - lx, 2.0 * cy - ly)
                    } else {
                        (cx, cy)
                    }
                } else {
                    (cx, cy)
                };
                let ox = if rel { cx } else { 0.0 };
                let oy = if rel { cy } else { 0.0 };
                let c2x = next_num(&mut i) + ox;
                let c2y = next_num(&mut i) + oy;
                let x = next_num(&mut i) + ox;
                let y = next_num(&mut i) + oy;
                p2d_bezier_to(scope, st, lcx, lcy, c2x, c2y, x, y);
            }
            'Q' => {
                let ox = if rel { cx } else { 0.0 };
                let oy = if rel { cy } else { 0.0 };
                let qx = next_num(&mut i) + ox;
                let qy = next_num(&mut i) + oy;
                let x = next_num(&mut i) + ox;
                let y = next_num(&mut i) + oy;
                p2d_quad_to(scope, st, qx, qy, x, y);
            }
            'T' => {
                let (lcx, lcy) = if st
                    .get_index(scope, 7)
                    .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == "q")
                {
                    if let Some(lc) = st
                        .get_index(scope, 6)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        let lx = lc
                            .get_index(scope, 0)
                            .and_then(|v| v.number_value(scope))
                            .unwrap_or(cx);
                        let ly = lc
                            .get_index(scope, 1)
                            .and_then(|v| v.number_value(scope))
                            .unwrap_or(cy);
                        (2.0 * cx - lx, 2.0 * cy - ly)
                    } else {
                        (cx, cy)
                    }
                } else {
                    (cx, cy)
                };
                let ox = if rel { cx } else { 0.0 };
                let oy = if rel { cy } else { 0.0 };
                let x = next_num(&mut i) + ox;
                let y = next_num(&mut i) + oy;
                p2d_quad_to(scope, st, lcx, lcy, x, y);
            }
            'A' => {
                let rx = next_num(&mut i);
                let ry = next_num(&mut i);
                let rot = next_num(&mut i);
                let laf = next_num(&mut i);
                let sf = next_num(&mut i);
                let x2 = next_num(&mut i) + if rel { cx } else { 0.0 };
                let y2 = next_num(&mut i) + if rel { cy } else { 0.0 };
                p2d_svg_arc(scope, st, rx, ry, rot, laf, sf, x2, y2);
            }
            _ => {
                i += 1;
            }
        }
    }
}

unsafe extern "C" fn cb_p2d_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(scope,
            "Failed to construct 'Path2D': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) = vf_wm(scope, global, slot) else {
        return;
    };
    let this = args.this();
    let subs = v8::Array::new(scope, 0);
    let st = v8::Array::new(scope, 8);
    let nv = v8::null(scope);
    let z = v8::Number::new(scope, 0.0);
    st.set_index(scope, 0, subs.into());
    st.set_index(scope, 1, nv.into());
    st.set_index(scope, 2, z.into());
    st.set_index(scope, 3, z.into());
    st.set_index(scope, 4, z.into());
    st.set_index(scope, 5, z.into());
    st.set_index(scope, 6, nv.into());
    st.set_index(scope, 7, nv.into());
    wm_set(scope, wm, this.into(), st.into());

    // Keep `_subs` as non-enumerable own property for canvas2d.js compatibility
    if let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let desc = v8::Object::new(scope);
        let t = v8::Boolean::new(scope, true);
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, desc, "value", subs.into());
        set_prop(scope, desc, "writable", t.into());
        set_prop(scope, desc, "enumerable", fl.into());
        set_prop(scope, desc, "configurable", t.into());
        let sk = v8_str(scope, "_subs");
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[this.into(), sk.into(), desc.into()],
        );
    }

    let d = args.get(0);
    if d.is_string() {
        let s = d.to_rust_string_lossy(scope);
        if !s.is_empty() {
            p2d_parse_svg(scope, st, &s);
        }
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_p2d_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 4, packed & 15);
    const P2D_ARITY: [(&str, u8); 10] = [
        ("moveTo", 2),
        ("lineTo", 2),
        ("closePath", 0),
        ("rect", 4),
        ("bezierCurveTo", 6),
        ("quadraticCurveTo", 4),
        ("arc", 5),
        ("ellipse", 7),
        ("arcTo", 5),
        ("addPath", 1),
    ];
    if let Some(&(mname, min_args)) = P2D_ARITY.get(kind as usize) {
        if min_args > 0
            && !super::finalize_ladders::check_min_args(
                scope,
                args.length(),
                i32::from(min_args),
                "Path2D",
                mname,
            )
        {
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    let Some(st) = p2d_state(scope, global, slot, args.this()) else {
        return;
    };
    let arg_f = |sc: &mut v8::PinScope<'_, '_>, idx: i32| -> Option<f64> {
        let v = args.get(idx);
        if v.is_undefined() {
            Some(f64::NAN)
        } else {
            v.number_value(sc)
        }
    };
    match kind {
        0 => {
            let (Some(x), Some(y)) = (arg_f(scope, 0), arg_f(scope, 1)) else {
                return;
            };
            p2d_move_to(scope, st, x, y);
        }
        1 => {
            let (Some(x), Some(y)) = (arg_f(scope, 0), arg_f(scope, 1)) else {
                return;
            };
            p2d_line_to(scope, st, x, y);
        }
        2 => p2d_close_path(scope, st),
        3 => {
            let (Some(x), Some(y), Some(w), Some(h)) = (
                arg_f(scope, 0),
                arg_f(scope, 1),
                arg_f(scope, 2),
                arg_f(scope, 3),
            ) else {
                return;
            };
            if ![x, y, w, h].iter().all(|v| v.is_finite()) {
                return;
            }
            p2d_move_to(scope, st, x, y);
            p2d_line_to(scope, st, x + w, y);
            p2d_line_to(scope, st, x + w, y + h);
            p2d_line_to(scope, st, x, y + h);
            p2d_close_path(scope, st);
        }
        4 => {
            let (Some(c1x), Some(c1y), Some(c2x), Some(c2y), Some(x), Some(y)) = (
                arg_f(scope, 0),
                arg_f(scope, 1),
                arg_f(scope, 2),
                arg_f(scope, 3),
                arg_f(scope, 4),
                arg_f(scope, 5),
            ) else {
                return;
            };
            p2d_bezier_to(scope, st, c1x, c1y, c2x, c2y, x, y);
        }
        5 => {
            let (Some(cx), Some(cy), Some(x), Some(y)) = (
                arg_f(scope, 0),
                arg_f(scope, 1),
                arg_f(scope, 2),
                arg_f(scope, 3),
            ) else {
                return;
            };
            p2d_quad_to(scope, st, cx, cy, x, y);
        }
        6 => {
            let (Some(x), Some(y), Some(r), Some(s), Some(e)) = (
                arg_f(scope, 0),
                arg_f(scope, 1),
                arg_f(scope, 2),
                arg_f(scope, 3),
                arg_f(scope, 4),
            ) else {
                return;
            };
            let ccw = args.get(5).boolean_value(scope);
            if ![x, y, r, s, e].iter().all(|v| v.is_finite()) {
                return;
            }
            if r < 0.0 {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'arc' on 'Path2D': The radius provided is negative.",
                    "IndexSizeError",
                );
                return;
            }
            p2d_ellipse(scope, st, x, y, r, r, 0.0, s, e, ccw);
        }
        7 => {
            let (Some(x), Some(y), Some(rx), Some(ry), Some(rot), Some(s), Some(e)) = (
                arg_f(scope, 0),
                arg_f(scope, 1),
                arg_f(scope, 2),
                arg_f(scope, 3),
                arg_f(scope, 4),
                arg_f(scope, 5),
                arg_f(scope, 6),
            ) else {
                return;
            };
            let ccw = args.get(7).boolean_value(scope);
            if ![x, y, rx, ry, rot, s, e].iter().all(|v| v.is_finite()) {
                return;
            }
            if rx < 0.0 || ry < 0.0 {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'ellipse' on 'Path2D': The radius provided is negative.",
                    "IndexSizeError",
                );
                return;
            }
            p2d_ellipse(scope, st, x, y, rx, ry, rot, s, e, ccw);
        }
        8 => {
            let (Some(x1), Some(y1), Some(x2), Some(y2), Some(r)) = (
                arg_f(scope, 0),
                arg_f(scope, 1),
                arg_f(scope, 2),
                arg_f(scope, 3),
                arg_f(scope, 4),
            ) else {
                return;
            };
            if ![x1, y1, x2, y2, r].iter().all(|v| v.is_finite()) {
                return;
            }
            if r < 0.0 {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'arcTo' on 'Path2D': The radius provided is negative.",
                    "IndexSizeError",
                );
                return;
            }
            let x0 = p2d_f64(scope, st, 2);
            let y0 = p2d_f64(scope, st, 3);
            if r == 0.0
                || (x0 == x1 && y0 == y1)
                || (x1 == x2 && y1 == y2)
                || (x1 - x0) * (y2 - y1) - (x2 - x1) * (y1 - y0) == 0.0
            {
                p2d_line_to(scope, st, x1, y1);
                return;
            }
            let d1 = (x1 - x0).hypot(y1 - y0);
            let d2 = (x2 - x1).hypot(y2 - y1);
            if d1 == 0.0 || d2 == 0.0 {
                p2d_line_to(scope, st, x1, y1);
                return;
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
            p2d_line_to(scope, st, ax, ay);
            let cross = ux1 * uy2 - uy1 * ux2;
            p2d_ellipse(
                scope,
                st,
                x1,
                y1,
                r,
                r,
                0.0,
                (ay - y1).atan2(ax - x1),
                (by - y1).atan2(bx - x1),
                cross < 0.0,
            );
            let vbx = v8::Number::new(scope, bx);
            let vby = v8::Number::new(scope, by);
            st.set_index(scope, 2, vbx.into());
            st.set_index(scope, 3, vby.into());
        }
        9 => {
            let Ok(path) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let Some(other_subs) =
                get_prop(scope, path, "_subs").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let xf: Option<[f64; 6]> = Local::<v8::Object>::try_from(args.get(1)).ok().map(|m| {
                if let Ok(ma) = Local::<v8::Array>::try_from(m) {
                    let g = |sc: &mut v8::PinScope<'_, '_>, idx: u32, def: f64| {
                        ma.get_index(sc, idx)
                            .and_then(|v| v.number_value(sc))
                            .unwrap_or(def)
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
            let Some(my_subs) = st
                .get_index(scope, 0)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            const MAX_ADD_SUBS: u32 = 65_536;
            const MAX_ADD_PTS_PER_SUB: u32 = 65_536;
            const MAX_ADD_TOTAL_PTS: usize = 262_144;
            let mut total_pts = 0usize;
            for i in 0..other_subs.length().min(MAX_ADD_SUBS) {
                if total_pts >= MAX_ADD_TOTAL_PTS
                    || ((i & 0x3ff) == 0 && scope.is_execution_terminating())
                {
                    break;
                }
                let Some(sub) = other_subs
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let Some(pts) =
                    get_prop(scope, sub, "p").and_then(|v| Local::<v8::Array>::try_from(v).ok())
                else {
                    continue;
                };
                let c_val = get_prop(scope, sub, "c")
                    .unwrap_or_else(|| v8::Boolean::new(scope, false).into());
                let pt_len = pts
                    .length()
                    .min(MAX_ADD_PTS_PER_SUB)
                    .min(MAX_ADD_TOTAL_PTS.saturating_sub(total_pts) as u32);
                let npts = v8::Array::new(scope, pt_len as i32);
                for j in 0..pt_len {
                    if (j & 0x3ff) == 0 && scope.is_execution_terminating() {
                        break;
                    }
                    if let Some(pt) = pts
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
                        let (nx, ny) = match xf {
                            Some(m) => (m[0] * px + m[2] * py + m[4], m[1] * px + m[3] * py + m[5]),
                            None => (px, py),
                        };
                        let npt = v8::Array::new(scope, 2);
                        let vx = v8::Number::new(scope, nx);
                        let vy = v8::Number::new(scope, ny);
                        npt.set_index(scope, 0, vx.into());
                        npt.set_index(scope, 1, vy.into());
                        npts.set_index(scope, j, npt.into());
                        total_pts += 1;
                    }
                }
                let nsub = v8::Object::new(scope);
                set_prop(scope, nsub, "p", npts.into());
                set_prop(scope, nsub, "c", c_val);
                let len = my_subs.length();
                my_subs.set_index(scope, len, nsub.into());
            }
            let nv = v8::null(scope);
            st.set_index(scope, 1, nv.into());
        }
        _ => {}
    }
}

pub fn install_path2d(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if get_prop(scope, global, "Path2D").is_some_and(|v| !v.is_undefined()) {
        return;
    }
    let wm = new_wm(scope, global).unwrap();
    let slot = alloc_patch_slot(scope, global, wm.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let ctor = mk_ctor(scope, cb_p2d_ctor, "Path2D", 0, slot_v);
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();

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
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 4) | kind).into();
        let f = mk_fn(scope, cb_p2d_method, name, len, d);
        if len > 0 {
            super::finalize_ladders::mark_self_arity(scope, f, "Path2D", name, len as u8, false);
        }
        set_prop(scope, proto, name, f.into());
    }
    set_prop(scope, global, "Path2D", ctor.into());
}
