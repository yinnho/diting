//! Phase D1o: Native `CanvasRenderingContext2D` drawing, CSS color parser,
//! 2D affine transforms, Path2D forwarding, scanline rasterizer, clip masks,
//! ImageData transfer, and `save`/`restore`.

use std::cell::Cell;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::canvas2d_elem_d1o::parse_css_color;
use super::convert::{throw_dom_exception, throw_type_error};
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};

const MAX_C2D_BYTES: usize = 128 * 1024 * 1024;

pub(crate) fn canvas2d_draw_external_refs() -> [RawCb; 4] {
    [
        cb_c2d_buf_get,
        cb_c2d_resize,
        cb_c2d_draw_op,
        cb_c2d_path_fwd,
    ]
}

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

    let blk = v8_str(scope, "#000000");
    let one = v8::Number::new(scope, 1.0);
    let fnt = v8_str(scope, "10px sans-serif");
    let start_s = v8_str(scope, "start");
    let alpha_s = v8_str(scope, "alphabetic");
    set_prop(scope, ctx, "fillStyle", blk.into());
    set_prop(scope, ctx, "strokeStyle", blk.into());
    set_prop(scope, ctx, "lineWidth", one.into());
    set_prop(scope, ctx, "font", fnt.into());
    set_prop(scope, ctx, "textAlign", start_s.into());
    set_prop(scope, ctx, "textBaseline", alpha_s.into());
    set_prop(scope, ctx, "globalAlpha", one.into());
    if reset_comp {
        let comp = v8_str(scope, "source-over");
        set_prop(scope, ctx, "globalCompositeOperation", comp.into());
    }
}

fn mk_mat_arr<'s>(scope: &mut v8::PinScope<'s, '_>, m: [f64; 6]) -> Local<'s, v8::Array> {
    let arr = v8::Array::new(scope, 6);
    for (i, &v) in m.iter().enumerate() {
        let nv = v8::Number::new(scope, v);
        arr.set_index(scope, i as u32, nv.into());
    }
    arr
}

fn read_mat(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) -> [f64; 6] {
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

fn write_mat(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>, m: [f64; 6]) {
    let arr = mk_mat_arr(scope, m);
    set_prop(scope, st, "m", arr.into());
}

#[inline]
fn mul_mat(m: [f64; 6], o: [f64; 6]) -> [f64; 6] {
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
fn tp_pt(m: [f64; 6], x: f64, y: f64) -> [f64; 2] {
    [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]
}

#[inline]
fn inv_pt(m: [f64; 6], x: f64, y: f64) -> [f64; 2] {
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

fn each_span(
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
fn stamp_seg(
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

fn ensure_p2d<'s>(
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

struct SubPath {
    pts: Vec<[f64; 2]>,
    closed: bool,
}

fn extract_subs(
    scope: &mut v8::PinScope<'_, '_>,
    p2d_or_subs_owner: Local<'_, v8::Object>,
) -> Vec<SubPath> {
    let Some(subs) = get_prop(scope, p2d_or_subs_owner, "_subs")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(subs.length() as usize);
    for i in 0..subs.length() {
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
        let mut pts = Vec::with_capacity(pa.length() as usize);
        for j in 0..pa.length() {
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
            }
        }
        out.push(SubPath { pts, closed });
    }
    out
}

unsafe extern "C" fn cb_c2d_buf_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(st) = c2d_state(scope, global, args.this()) {
        if let Some(buf) = get_prop(scope, st, "buf") {
            rv.set(buf);
        }
    }
}

unsafe extern "C" fn cb_c2d_resize(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let w = args.get(0).int32_value(scope).unwrap_or(300);
    let h = args.get(1).int32_value(scope).unwrap_or(150);
    init_c2d_state(scope, global, args.this(), w, h, false);
}

unsafe extern "C" fn cb_c2d_path_fwd(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = c2d_state(scope, global, args.this()) else {
        return;
    };
    let op = args.data().int32_value(scope).unwrap_or(-1);
    if op == 0 {
        // beginPath()
        if let Some(ctor) =
            get_prop(scope, global, "Path2D").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(p) = ctor.new_instance(scope, &[]) {
                set_prop(scope, st, "p2d", p.into());
            }
        }
        return;
    }
    let mname = match op {
        1 => "moveTo",
        2 => "lineTo",
        3 => "closePath",
        4 => "bezierCurveTo",
        5 => "quadraticCurveTo",
        6 => "arc",
        7 => "arcTo",
        8 => "ellipse",
        9 => "rect",
        _ => return,
    };
    let Some(p2d) = ensure_p2d(scope, global, st) else {
        return;
    };
    let n = args.length();
    let mut argv = Vec::with_capacity(n as usize);
    for i in 0..n {
        argv.push(args.get(i));
    }
    if let Some(f) =
        get_prop(scope, p2d, mname).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = f.call(scope, p2d.into(), &argv);
    }
}

unsafe extern "C" fn cb_c2d_draw_op(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);

    // createImageData(w, h) or createImageData(imagedata)
    if op == 5 {
        let (wf, hf) = if args.length() == 1 {
            let Ok(im) = Local::<v8::Object>::try_from(args.get(0)) else {
                throw_type_error(
                    scope,
                    "Failed to execute 'createImageData' on 'CanvasRenderingContext2D': parameter 1 is not of type 'ImageData'.",
                );
                return;
            };
            let (Some(iw), Some(ih)) = (
                get_prop(scope, im, "width").and_then(|v| v.number_value(scope)),
                get_prop(scope, im, "height").and_then(|v| v.number_value(scope)),
            ) else {
                return;
            };
            (iw, ih)
        } else {
            let Some(wf) = args.get(0).number_value(scope) else {
                return;
            };
            let Some(hf) = args.get(1).number_value(scope) else {
                return;
            };
            (wf, hf)
        };
        if !wf.is_finite() || !hf.is_finite() {
            throw_dom_exception(
                scope,
                "Failed to execute 'createImageData' on 'CanvasRenderingContext2D': The source width or height is non-finite.",
                "NotSupportedError",
            );
            return;
        }
        let w = wf.abs().trunc();
        let h = hf.abs().trunc();
        if w < 1.0 || h < 1.0 {
            throw_dom_exception(
                scope,
                "Failed to execute 'createImageData' on 'CanvasRenderingContext2D': The source width or height is zero.",
                "IndexSizeError",
            );
            return;
        }
        let wu = w as usize;
        let hu = h as usize;
        let Some(blen) = wu
            .checked_mul(hu)
            .and_then(|n| n.checked_mul(4))
            .filter(|&n| n <= MAX_C2D_BYTES)
        else {
            throw_dom_exception(
                scope,
                "Failed to execute 'createImageData' on 'CanvasRenderingContext2D': Requested ImageData size exceeds maximum.",
                "IndexSizeError",
            );
            return;
        };
        let ab = v8::ArrayBuffer::new(scope, blen);
        if let Some(data) = v8::Uint8ClampedArray::new(scope, ab, 0, blen) {
            let out = v8::Object::new(scope);
            let wv = v8::Number::new(scope, wu as f64);
            let hv = v8::Number::new(scope, hu as f64);
            set_prop(scope, out, "data", data.into());
            set_prop(scope, out, "width", wv.into());
            set_prop(scope, out, "height", hv.into());
            rv.set(out.into());
        }
        return;
    }

    let Some(st) = c2d_state(scope, global, this) else {
        return;
    };
    let w = get_prop(scope, st, "w")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(300);
    let h = get_prop(scope, st, "h")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(150);
    let m = read_mat(scope, st);

    match op {
        0 => {
            // fillRect(x, y, rw, rh)
            let (Some(x), Some(y), Some(rw), Some(rh)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
                args.get(3).number_value(scope),
            ) else {
                return;
            };
            let fs = get_prop(scope, this, "fillStyle")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let rgba = parse_css_color(&fs);
            let ga = get_prop(scope, this, "globalAlpha")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(1.0);
            let Some(ab) =
                get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
            else {
                return;
            };
            let clip_ab = get_prop(scope, st, "clip")
                .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                .and_then(|vw| vw.buffer(scope));
            let store = ab.get_backing_store();
            let cstore = clip_ab.as_ref().map(|c| c.get_backing_store());
            if m[1] == 0.0 && m[2] == 0.0 {
                let x0 = m[0] * x + m[4];
                let x1 = m[0] * (x + rw) + m[4];
                let y0 = m[3] * y + m[5];
                let y1 = m[3] * (y + rh) + m[5];
                let rx = js_round(x0.min(x1)) as i32;
                let ry = js_round(y0.min(y1)) as i32;
                let rwi = js_round((x1 - x0).abs()) as i32;
                let rhi = js_round((y1 - y0).abs()) as i32;
                for py in ry.max(0)..h.min(ry.saturating_add(rhi)) {
                    for px in rx.max(0)..w.min(rx.saturating_add(rwi)) {
                        c2d_set_pixel(
                            &store,
                            cstore.as_deref().map(|v| &**v),
                            w,
                            h,
                            ga,
                            px,
                            py,
                            rgba,
                        );
                    }
                }
            } else {
                let poly = vec![
                    tp_pt(m, x, y),
                    tp_pt(m, x + rw, y),
                    tp_pt(m, x + rw, y + rh),
                    tp_pt(m, x, y + rh),
                ];
                each_span(&[poly], false, w, h, |py, px0, px1| {
                    for px in px0..px1 {
                        c2d_set_pixel(
                            &store,
                            cstore.as_deref().map(|v| &**v),
                            w,
                            h,
                            ga,
                            px,
                            py,
                            rgba,
                        );
                    }
                });
            }
        }
        1 => {
            // clearRect(x, y, rw, rh)
            let (Some(x), Some(y), Some(rw), Some(rh)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
                args.get(3).number_value(scope),
            ) else {
                return;
            };
            if m[1] == 0.0 && m[2] == 0.0 {
                let Some(ab) = get_prop(scope, st, "ab")
                    .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
                else {
                    return;
                };
                let clip_ab = get_prop(scope, st, "clip")
                    .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                    .and_then(|vw| vw.buffer(scope));
                let store = ab.get_backing_store();
                let cstore = clip_ab.as_ref().map(|c| c.get_backing_store());
                let x0 = m[0] * x + m[4];
                let x1 = m[0] * (x + rw) + m[4];
                let y0 = m[3] * y + m[5];
                let y1 = m[3] * (y + rh) + m[5];
                let rx = js_round(x0.min(x1)) as i32;
                let ry = js_round(y0.min(y1)) as i32;
                let rwi = js_round((x1 - x0).abs()) as i32;
                let rhi = js_round((y1 - y0).abs()) as i32;
                for py in ry.max(0)..h.min(ry.saturating_add(rhi)) {
                    for px in rx.max(0)..w.min(rx.saturating_add(rwi)) {
                        let pix = (py as usize) * (w as usize) + (px as usize);
                        if let Some(cm) = cstore.as_deref().map(|v| &**v) {
                            if pix >= cm.len() || cm[pix].get() == 0 {
                                continue;
                            }
                        }
                        let idx = pix * 4;
                        if idx + 3 < store.len() {
                            store[idx].set(0);
                            store[idx + 1].set(0);
                            store[idx + 2].set(0);
                            store[idx + 3].set(0);
                        }
                    }
                }
            }
        }
        2 => {
            // strokeRect(x, y, rw, rh)
            let (Some(x), Some(y), Some(rw), Some(rh)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
                args.get(3).number_value(scope),
            ) else {
                return;
            };
            let ss = get_prop(scope, this, "strokeStyle")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let rgba = parse_css_color(&ss);
            let lw = get_prop(scope, this, "lineWidth")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(1.0);
            let ga = get_prop(scope, this, "globalAlpha")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(1.0);
            let rad = (js_round(lw.max(1.0) / 2.0) as i32).max(1);
            let Some(ab) =
                get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
            else {
                return;
            };
            let clip_ab = get_prop(scope, st, "clip")
                .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                .and_then(|vw| vw.buffer(scope));
            let store = ab.get_backing_store();
            let cstore = clip_ab.as_ref().map(|c| c.get_backing_store());
            let pts = [
                tp_pt(m, x, y),
                tp_pt(m, x + rw, y),
                tp_pt(m, x + rw, y + rh),
                tp_pt(m, x, y + rh),
            ];
            for i in 0..4 {
                stamp_seg(
                    &store,
                    cstore.as_deref().map(|v| &**v),
                    w,
                    h,
                    ga,
                    pts[i],
                    pts[(i + 1) % 4],
                    rad,
                    rgba,
                );
            }
        }
        3 => {
            // getImageData(x, y, rw, rh)
            let (Some(xf), Some(yf), Some(wf), Some(hf)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
                args.get(3).number_value(scope),
            ) else {
                return;
            };
            if ![xf, yf, wf, hf].iter().all(|v| v.is_finite()) {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'getImageData' on 'CanvasRenderingContext2D': The source rectangle contains non-finite values.",
                    "NotSupportedError",
                );
                return;
            }
            let sw_i = wf.trunc();
            let sh_i = hf.trunc();
            if sw_i == 0.0 || sh_i == 0.0 {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'getImageData' on 'CanvasRenderingContext2D': The source width or height is zero.",
                    "IndexSizeError",
                );
                return;
            }
            let x = js_round(if sw_i < 0.0 { xf + sw_i } else { xf }) as i64;
            let y = js_round(if sh_i < 0.0 { yf + sh_i } else { yf }) as i64;
            let rw = sw_i.abs() as usize;
            let rh = sh_i.abs() as usize;
            let Some(dst_len) = rw
                .checked_mul(rh)
                .and_then(|n| n.checked_mul(4))
                .filter(|&n| n <= MAX_C2D_BYTES)
            else {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'getImageData' on 'CanvasRenderingContext2D': Requested ImageData size exceeds maximum.",
                    "IndexSizeError",
                );
                return;
            };
            let Some(src_ab) =
                get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
            else {
                return;
            };
            let dst_ab = v8::ArrayBuffer::new(scope, dst_len);
            {
                let src = src_ab.get_backing_store();
                let dst = dst_ab.get_backing_store();
                let py_lo = (-y).clamp(0, rh as i64) as usize;
                let py_hi = ((h as i64) - y).clamp(0, rh as i64) as usize;
                let px_lo = (-x).clamp(0, rw as i64) as usize;
                let px_hi = ((w as i64) - x).clamp(0, rw as i64) as usize;
                for py in py_lo..py_hi {
                    for px in px_lo..px_hi {
                        let sx = (x + px as i64) as usize;
                        let sy = (y + py as i64) as usize;
                        let si = (sy * (w as usize) + sx) * 4;
                        let di = (py * rw + px) * 4;
                        if si + 3 < src.len() && di + 3 < dst.len() {
                            dst[di].set(src[si].get());
                            dst[di + 1].set(src[si + 1].get());
                            dst[di + 2].set(src[si + 2].get());
                            dst[di + 3].set(src[si + 3].get());
                        }
                    }
                }
            }
            if let Some(data) = v8::Uint8ClampedArray::new(scope, dst_ab, 0, dst_len) {
                let out = v8::Object::new(scope);
                let wv = v8::Number::new(scope, rw as f64);
                let hv = v8::Number::new(scope, rh as f64);
                set_prop(scope, out, "data", data.into());
                set_prop(scope, out, "width", wv.into());
                set_prop(scope, out, "height", hv.into());
                rv.set(out.into());
            }
        }
        4 => {
            // putImageData(imageData, dx, dy)
            let Some(im) = Local::<v8::Object>::try_from(args.get(0)).ok() else {
                return;
            };
            let (Some(dxf), Some(dyf)) = (
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
            ) else {
                return;
            };
            let dx = js_round(dxf) as i32;
            let dy = js_round(dyf) as i32;
            let iw = get_prop(scope, im, "width")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let ih = get_prop(scope, im, "height")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let Some(d_val) = get_prop(scope, im, "data") else {
                return;
            };
            let src_bytes = super::fetch_helpers_d1j::read_bytes_from_val(scope, d_val);
            let Some(dst_ab) =
                get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
            else {
                return;
            };
            let dst = dst_ab.get_backing_store();
            let iw = iw.max(0);
            let ih = ih.max(0);
            let py_lo = (-dy).clamp(0, ih);
            let py_hi = (h - dy).clamp(0, ih);
            let px_lo = (-dx).clamp(0, iw);
            let px_hi = (w - dx).clamp(0, iw);
            for py in py_lo..py_hi {
                for px in px_lo..px_hi {
                    let x = dx + px;
                    let y = dy + py;
                    let si = ((py as usize) * (iw as usize) + (px as usize)) * 4;
                    let di = ((y as usize) * (w as usize) + (x as usize)) * 4;
                    if si + 3 < src_bytes.len() && di + 3 < dst.len() {
                        dst[di].set(src_bytes[si]);
                        dst[di + 1].set(src_bytes[si + 1]);
                        dst[di + 2].set(src_bytes[si + 2]);
                        dst[di + 3].set(src_bytes[si + 3]);
                    }
                }
            }
        }
        6 => {
            // drawImage(img, sx, sy, sw, sh, dx, dy, dw, dh)
            let Some(img) = Local::<v8::Object>::try_from(args.get(0)).ok() else {
                return;
            };
            let Some(src_ctx) =
                get_prop(scope, img, "_ctx").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let Some(src_st) = c2d_state(scope, global, src_ctx) else {
                return;
            };
            let src_w = get_prop(scope, src_st, "w")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let src_h = get_prop(scope, src_st, "h")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let (sx, sy, sw, sh, dx, dy, dw, dh) = if args.length() < 9 {
                let Some(dx) = args.get(1).number_value(scope) else {
                    return;
                };
                let Some(dy) = args.get(2).number_value(scope) else {
                    return;
                };
                let dw = if args.get(3).is_null_or_undefined() {
                    src_w as f64
                } else {
                    args.get(3).number_value(scope).unwrap_or(0.0)
                };
                let dh = if args.get(4).is_null_or_undefined() {
                    src_h as f64
                } else {
                    args.get(4).number_value(scope).unwrap_or(0.0)
                };
                (0.0, 0.0, src_w as f64, src_h as f64, dx, dy, dw, dh)
            } else {
                let (Some(sx), Some(sy), Some(sw), Some(sh), Some(dx), Some(dy)) = (
                    args.get(1).number_value(scope),
                    args.get(2).number_value(scope),
                    args.get(3).number_value(scope),
                    args.get(4).number_value(scope),
                    args.get(5).number_value(scope),
                    args.get(6).number_value(scope),
                ) else {
                    return;
                };
                let dw = if args.get(7).is_null_or_undefined() {
                    sw
                } else {
                    args.get(7).number_value(scope).unwrap_or(0.0)
                };
                let dh = if args.get(8).is_null_or_undefined() {
                    sh
                } else {
                    args.get(8).number_value(scope).unwrap_or(0.0)
                };
                (sx, sy, sw, sh, dx, dy, dw, dh)
            };
            if m[1] != 0.0 || m[2] != 0.0 {
                return;
            }
            let cap_dx = m[0] * dx + m[4];
            let cap_dy = m[3] * dy + m[5];
            let cap_dw = (m[0] * dw).abs();
            let cap_dh = (m[3] * dh).abs();
            if !cap_dw.is_finite() || cap_dw <= 0.0 || !cap_dh.is_finite() || cap_dh <= 0.0 {
                return;
            }
            let fx = sw / cap_dw;
            let fy = sh / cap_dh;
            let ga = get_prop(scope, this, "globalAlpha")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(1.0);
            let (Some(dst_ab), Some(src_ab)) = (
                get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok()),
                get_prop(scope, src_st, "ab")
                    .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok()),
            ) else {
                return;
            };
            let clip_ab = get_prop(scope, st, "clip")
                .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                .and_then(|vw| vw.buffer(scope));
            // Copy src buffer first if self-drawing (`dst_ab === src_ab`)
            let src_copy: Vec<u8> = src_ab.get_backing_store().iter().map(Cell::get).collect();
            let dst = dst_ab.get_backing_store();
            let cstore = clip_ab.as_ref().map(|c| c.get_backing_store());
            let dw_lim = (cap_dw.ceil() as i64).clamp(0, i64::MAX);
            let dh_lim = (cap_dh.ceil() as i64).clamp(0, i64::MAX);
            let x0_i64 = js_round(cap_dx) as i64;
            let y0_i64 = js_round(cap_dy) as i64;
            let py_lo = (-y0_i64).clamp(0, dh_lim);
            let py_hi = ((h as i64) - y0_i64).clamp(0, dh_lim);
            let px_lo = (-x0_i64).clamp(0, dw_lim);
            let px_hi = ((w as i64) - x0_i64).clamp(0, dw_lim);
            for py in py_lo..py_hi {
                if (py as f64) >= cap_dh {
                    break;
                }
                for px in px_lo..px_hi {
                    if (px as f64) >= cap_dw {
                        break;
                    }
                    let src_x = (sx + (px as f64) * fx).floor() as i64;
                    let src_y = (sy + (py as f64) * fy).floor() as i64;
                    if src_x >= 0 && src_x < src_w as i64 && src_y >= 0 && src_y < src_h as i64 {
                        let si = ((src_y as usize) * (src_w as usize) + (src_x as usize)) * 4;
                        if si + 3 < src_copy.len() {
                            c2d_set_pixel(
                                &dst,
                                cstore.as_deref().map(|v| &**v),
                                w,
                                h,
                                ga,
                                (x0_i64 + px) as i32,
                                (y0_i64 + py) as i32,
                                [
                                    src_copy[si],
                                    src_copy[si + 1],
                                    src_copy[si + 2],
                                    src_copy[si + 3],
                                ],
                            );
                        }
                    }
                }
            }
        }
        7 => {
            // translate(x, y)
            let (Some(x), Some(y)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
            ) else {
                return;
            };
            write_mat(scope, st, mul_mat(m, [1.0, 0.0, 0.0, 1.0, x, y]));
        }
        8 => {
            // scale(x, y)
            let Some(x) = args.get(0).number_value(scope) else {
                return;
            };
            let y = if args.length() < 2 {
                x
            } else {
                let Some(yv) = args.get(1).number_value(scope) else {
                    return;
                };
                yv
            };
            write_mat(scope, st, mul_mat(m, [x, 0.0, 0.0, y, 0.0, 0.0]));
        }
        9 => {
            // rotate(a)
            let Some(a) = args.get(0).number_value(scope) else {
                return;
            };
            let (s, c) = a.sin_cos();
            write_mat(scope, st, mul_mat(m, [c, s, -s, c, 0.0, 0.0]));
        }
        10 => {
            // transform(a, b, c, d, e, f)
            let mut o = [0.0; 6];
            for (i, slot) in o.iter_mut().enumerate() {
                let Some(n) = args.get(i as i32).number_value(scope) else {
                    return;
                };
                *slot = n;
            }
            write_mat(scope, st, mul_mat(m, o));
        }
        11 => {
            // setTransform(a, b, c, d, e, f)
            if args.length() >= 6 {
                let mut o = [0.0; 6];
                for (i, slot) in o.iter_mut().enumerate() {
                    let Some(n) = args.get(i as i32).number_value(scope) else {
                        return;
                    };
                    *slot = n;
                }
                write_mat(scope, st, o);
            } else {
                write_mat(scope, st, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
            }
        }
        12 => {
            // resetTransform()
            write_mat(scope, st, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        }
        13 => {
            // getTransform()
            let out = v8::Object::new(scope);
            for (k, v) in [
                ("a", m[0]),
                ("b", m[1]),
                ("c", m[2]),
                ("d", m[3]),
                ("e", m[4]),
                ("f", m[5]),
            ] {
                let nv = v8::Number::new(scope, v);
                set_prop(scope, out, k, nv.into());
            }
            rv.set(out.into());
        }
        14 => {
            // fill(path?, rule?)
            let a0 = args.get(0);
            let (path_opt, rule_val) = if a0.is_string() {
                (None, a0)
            } else {
                let po = Local::<v8::Object>::try_from(a0)
                    .ok()
                    .filter(|o| get_prop(scope, *o, "_subs").is_some());
                (po, args.get(1))
            };
            let evenodd = rule_val.is_string() && rule_val.to_rust_string_lossy(scope) == "evenodd";
            let Some(owner) = path_opt.or_else(|| ensure_p2d(scope, global, st)) else {
                return;
            };
            let subs = extract_subs(scope, owner);
            let polys: Vec<Vec<[f64; 2]>> = subs
                .into_iter()
                .filter(|s| s.pts.len() >= 2)
                .map(|s| s.pts.into_iter().map(|p| tp_pt(m, p[0], p[1])).collect())
                .collect();
            let fs = get_prop(scope, this, "fillStyle")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let rgba = parse_css_color(&fs);
            let ga = get_prop(scope, this, "globalAlpha")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(1.0);
            let Some(ab) =
                get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
            else {
                return;
            };
            let clip_ab = get_prop(scope, st, "clip")
                .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                .and_then(|vw| vw.buffer(scope));
            let store = ab.get_backing_store();
            let cstore = clip_ab.as_ref().map(|c| c.get_backing_store());
            each_span(&polys, evenodd, w, h, |py, px0, px1| {
                for px in px0..px1 {
                    c2d_set_pixel(
                        &store,
                        cstore.as_deref().map(|v| &**v),
                        w,
                        h,
                        ga,
                        px,
                        py,
                        rgba,
                    );
                }
            });
        }
        15 => {
            // stroke(path?)
            let path_opt = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .filter(|o| get_prop(scope, *o, "_subs").is_some());
            let Some(owner) = path_opt.or_else(|| ensure_p2d(scope, global, st)) else {
                return;
            };
            let subs = extract_subs(scope, owner);
            let ss = get_prop(scope, this, "strokeStyle")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let rgba = parse_css_color(&ss);
            let lw = get_prop(scope, this, "lineWidth")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(1.0);
            let ga = get_prop(scope, this, "globalAlpha")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(1.0);
            let rad = (js_round(lw.max(1.0) / 2.0) as i32).max(1);
            let Some(ab) =
                get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
            else {
                return;
            };
            let clip_ab = get_prop(scope, st, "clip")
                .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                .and_then(|vw| vw.buffer(scope));
            let store = ab.get_backing_store();
            let cstore = clip_ab.as_ref().map(|c| c.get_backing_store());
            for s in subs {
                if s.pts.len() < 2 {
                    continue;
                }
                let tpts: Vec<[f64; 2]> = s.pts.iter().map(|p| tp_pt(m, p[0], p[1])).collect();
                for i in 0..tpts.len() - 1 {
                    stamp_seg(
                        &store,
                        cstore.as_deref().map(|v| &**v),
                        w,
                        h,
                        ga,
                        tpts[i],
                        tpts[i + 1],
                        rad,
                        rgba,
                    );
                }
                if s.closed {
                    stamp_seg(
                        &store,
                        cstore.as_deref().map(|v| &**v),
                        w,
                        h,
                        ga,
                        *tpts.last().unwrap(),
                        tpts[0],
                        rad,
                        rgba,
                    );
                }
            }
        }
        16 => {
            // clip(path?, rule?)
            let a0 = args.get(0);
            let (path_opt, rule_val) = if a0.is_string() {
                (None, a0)
            } else {
                let po = Local::<v8::Object>::try_from(a0)
                    .ok()
                    .filter(|o| get_prop(scope, *o, "_subs").is_some());
                (po, args.get(1))
            };
            let evenodd = rule_val.is_string() && rule_val.to_rust_string_lossy(scope) == "evenodd";
            let Some(owner) = path_opt.or_else(|| ensure_p2d(scope, global, st)) else {
                return;
            };
            let subs = extract_subs(scope, owner);
            let polys: Vec<Vec<[f64; 2]>> = subs
                .into_iter()
                .filter(|s| s.pts.len() >= 2)
                .map(|s| s.pts.into_iter().map(|p| tp_pt(m, p[0], p[1])).collect())
                .collect();
            let mask_len = (w as usize).saturating_mul(h as usize);
            let nm_ab = v8::ArrayBuffer::new(scope, mask_len);
            {
                let nm = nm_ab.get_backing_store();
                each_span(&polys, evenodd, w, h, |py, px0, px1| {
                    let row = (py as usize) * (w as usize);
                    for px in px0..px1 {
                        let idx = row + (px as usize);
                        if idx < nm.len() {
                            nm[idx].set(1);
                        }
                    }
                });
                if let Some(cur_ab) = get_prop(scope, st, "clip")
                    .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                    .and_then(|vw| vw.buffer(scope))
                {
                    let cur = cur_ab.get_backing_store();
                    for i in 0..nm.len().min(cur.len()) {
                        nm[i].set(cur[i].get() & nm[i].get());
                    }
                }
            }
            if let Some(u8a) = v8::Uint8Array::new(scope, nm_ab, 0, mask_len) {
                set_prop(scope, st, "clip", u8a.into());
            }
        }
        17 => {
            // isPointInPath(a, b, c)
            let a0 = args.get(0);
            let path_opt = Local::<v8::Object>::try_from(a0)
                .ok()
                .filter(|o| get_prop(scope, *o, "_subs").is_some());
            let (xv, yv, rule_v) = if path_opt.is_some() {
                (
                    args.get(1),
                    args.get(2),
                    if args.length() > 3 {
                        args.get(3)
                    } else {
                        v8::undefined(scope).into()
                    },
                )
            } else {
                (args.get(0), args.get(1), args.get(2))
            };
            let (Some(x), Some(y)) = (xv.number_value(scope), yv.number_value(scope)) else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            let [ux, uy] = inv_pt(m, x, y);
            let Some(owner) = path_opt.or_else(|| ensure_p2d(scope, global, st)) else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            let subs = extract_subs(scope, owner);
            let evenodd = rule_v.is_string() && rule_v.to_rust_string_lossy(scope) == "evenodd";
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
                        let xint =
                            s.pts[j][0] + (uy - yj) * (s.pts[i][0] - s.pts[j][0]) / (yi - yj);
                        if ux < xint {
                            wind += if evenodd || yi > yj { 1 } else { -1 };
                        }
                    }
                    j = i;
                }
            }
            let hit = if evenodd { wind % 2 != 0 } else { wind != 0 };
            rv.set(v8::Boolean::new(scope, hit).into());
        }
        18 => {
            // isPointInStroke(a, b, c?)
            let a0 = args.get(0);
            let path_opt = Local::<v8::Object>::try_from(a0)
                .ok()
                .filter(|o| get_prop(scope, *o, "_subs").is_some());
            let (xv, yv) = if path_opt.is_some() {
                (args.get(1), args.get(2))
            } else {
                (args.get(0), args.get(1))
            };
            if yv.is_undefined() {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
            let (Some(x), Some(y)) = (xv.number_value(scope), yv.number_value(scope)) else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            let [ux, uy] = inv_pt(m, x, y);
            let Some(owner) = path_opt.or_else(|| ensure_p2d(scope, global, st)) else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            let subs = extract_subs(scope, owner);
            let lw = get_prop(scope, this, "lineWidth")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(1.0);
            let tol = (lw / 2.0).max(0.5);
            let mut hit = false;
            'outer: for s in subs {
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
                        hit = true;
                        break 'outer;
                    }
                }
            }
            rv.set(v8::Boolean::new(scope, hit).into());
        }
        19 => {
            // save()
            let Some(stack) =
                get_prop(scope, st, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let snap = v8::Object::new(scope);
            for prop in [
                "fillStyle",
                "strokeStyle",
                "globalAlpha",
                "font",
                "lineWidth",
                "textAlign",
                "textBaseline",
            ] {
                if let Some(v) = get_prop(scope, this, prop) {
                    set_prop(scope, snap, prop, v);
                }
            }
            let ma = mk_mat_arr(scope, m);
            set_prop(scope, snap, "_m", ma.into());
            let clip_v = get_prop(scope, st, "clip").unwrap_or_else(|| v8::null(scope).into());
            set_prop(scope, snap, "_clip", clip_v);
            let l = stack.length();
            stack.set_index(scope, l, snap.into());
        }
        20 => {
            // restore()
            let Some(stack) =
                get_prop(scope, st, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let Some(snap) = call_method(scope, stack.into(), "pop", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            for prop in [
                "fillStyle",
                "strokeStyle",
                "globalAlpha",
                "font",
                "lineWidth",
                "textAlign",
                "textBaseline",
            ] {
                if let Some(v) = get_prop(scope, snap, prop) {
                    set_prop(scope, this, prop, v);
                }
            }
            if let Some(ma) = get_prop(scope, snap, "_m") {
                set_prop(scope, st, "m", ma);
            }
            if let Some(cv) = get_prop(scope, snap, "_clip") {
                set_prop(scope, st, "clip", cv);
            }
        }
        _ => {}
    }
}

pub(super) fn install_c2d_draw_methods(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    p: Local<'_, v8::Object>,
) {
    // Hidden `_buf` prototype getter and `_resize` prototype method (hidden by `hide_underscore`)
    if let Some(gf) = make_native_fn(scope, cb_c2d_buf_get, "get _buf", 0, None) {
        def_acc_on(scope, global, p, "_buf", gf, None);
        if let Some(oc) =
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let desc = v8::Object::new(scope);
            let f = v8::Boolean::new(scope, false);
            let t = v8::Boolean::new(scope, true);
            set_prop(scope, desc, "get", gf.into());
            set_prop(scope, desc, "enumerable", f.into());
            set_prop(scope, desc, "configurable", t.into());
            let bk = v8_str(scope, "_buf");
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[p.into(), bk.into(), desc.into()],
            );
        }
    }
    if let Some(rf) = make_native_fn(scope, cb_c2d_resize, "_resize", 2, None) {
        let rk = v8_str(scope, "_resize");
        let _ = p.define_own_property(scope, rk.into(), rf.into(), PropertyAttribute::DONT_ENUM);
    }

    for (name, len, op) in [
        ("fillRect", 4, 0),
        ("clearRect", 4, 1),
        ("strokeRect", 4, 2),
        ("getImageData", 4, 3),
        ("putImageData", 3, 4),
        ("createImageData", 2, 5),
        ("drawImage", 9, 6),
        ("translate", 2, 7),
        ("scale", 2, 8),
        ("rotate", 1, 9),
        ("transform", 6, 10),
        ("setTransform", 6, 11),
        ("resetTransform", 0, 12),
        ("getTransform", 0, 13),
        ("fill", 2, 14),
        ("stroke", 1, 15),
        ("clip", 2, 16),
        ("isPointInPath", 3, 17),
        ("isPointInStroke", 2, 18),
        ("save", 0, 19),
        ("restore", 0, 20),
    ] {
        let ov = v8::Integer::new(scope, op);
        if let Some(f) = make_native_fn(scope, cb_c2d_draw_op, name, len, Some(ov.into())) {
            let k = v8_str(scope, name);
            let _ = p.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }

    for (name, len, op) in [
        ("beginPath", 0, 0),
        ("moveTo", 2, 1),
        ("lineTo", 2, 2),
        ("closePath", 0, 3),
        ("bezierCurveTo", 6, 4),
        ("quadraticCurveTo", 4, 5),
        ("arc", 6, 6),
        ("arcTo", 5, 7),
        ("ellipse", 8, 8),
        ("rect", 4, 9),
    ] {
        let ov = v8::Integer::new(scope, op);
        if let Some(f) = make_native_fn(scope, cb_c2d_path_fwd, name, len, Some(ov.into())) {
            let k = v8_str(scope, name);
            let _ = p.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }
}
