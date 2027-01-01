//! Pure-Rust software triangle/line/point rasterizer and `readPixels`
//! implementation backing `WebGLRenderingContext` / `WebGL2RenderingContext`.
//!
//! Split out of `webgl_fb.rs` so GL state/buffers and software rasterization
//! each live in a concise, single-responsibility module.

use std::cell::Cell;
use v8::Local;

use super::webgl_fb::{
    PRIV_GL_BUF_DATA, PRIV_GL_PROG_ATTR_NAMES, PRIV_GL_PROG_COLOR, PRIV_GL_PROG_GRAD,
    PRIV_GL_PROG_HAS_LIT, PRIV_GL_PROG_UNIS, active_draw_fb, active_elem_buf, active_read_fb,
    active_va_array, context_has_alpha, f_to_u8, is_color_uniform_name, read_color_mask,
    read_viewport, scissor_bounds_top_down,
};
use crate::webidl::core::v8_util::{
    as_obj, idx_f64, idx_obj, priv_get_val, priv_get_val_obj, prop_arr, prop_bool, prop_i32,
    prop_obj, prop_str_lossy, prop_u32, set_prop_bool,
};

const MAX_GL_DRAW_VERTS: usize = 131_072;

struct AttribData {
    bytes: Vec<u8>,
    size: usize,
    ty: i32,
    norm: bool,
    stride: usize,
    offset: usize,
}

impl AttribData {
    fn elem_size(&self) -> usize {
        match self.ty {
            0x1400 | 0x1401 => 1,
            0x1402 | 0x1403 => 2,
            _ => 4,
        }
    }

    fn read_comp(&self, v_idx: usize, comp: usize) -> f32 {
        if comp >= self.size {
            return if comp == 3 { 1.0 } else { 0.0 };
        }
        let es = self.elem_size();
        let stride = if self.stride > 0 {
            self.stride
        } else {
            self.size * es
        };
        let off = self.offset + v_idx.saturating_mul(stride) + comp * es;
        if off + es > self.bytes.len() {
            return if comp == 3 { 1.0 } else { 0.0 };
        }
        match self.ty {
            0x1406 => f32::from_le_bytes([
                self.bytes[off],
                self.bytes[off + 1],
                self.bytes[off + 2],
                self.bytes[off + 3],
            ]),
            0x1401 => {
                let v = f32::from(self.bytes[off]);
                if self.norm { v / 255.0 } else { v }
            }
            0x1400 => {
                let v = f32::from(self.bytes[off] as i8);
                if self.norm { (v / 127.0).max(-1.0) } else { v }
            }
            0x1403 => {
                let v = f32::from(u16::from_le_bytes([self.bytes[off], self.bytes[off + 1]]));
                if self.norm { v / 65535.0 } else { v }
            }
            0x1402 => {
                let v = f32::from(i16::from_le_bytes([self.bytes[off], self.bytes[off + 1]]));
                if self.norm {
                    (v / 32767.0).max(-1.0)
                } else {
                    v
                }
            }
            _ => 0.0,
        }
    }
}

fn read_attrib_data(
    scope: &mut v8::PinScope<'_, '_>,
    slot: Local<'_, v8::Object>,
) -> Option<AttribData> {
    if !prop_bool(scope, slot, "enabled") {
        return None;
    }
    let buf = prop_obj(scope, slot, "buf")?;
    let ab = priv_get_val(scope, buf.into(), PRIV_GL_BUF_DATA)
        .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
    let store = ab.get_backing_store();
    let bytes: Vec<u8> = store.iter().map(Cell::get).collect();
    if bytes.is_empty() {
        return None;
    }
    Some(AttribData {
        bytes,
        size: prop_i32(scope, slot, "size").unwrap_or(2).clamp(1, 4) as usize,
        ty: prop_i32(scope, slot, "type").unwrap_or(0x1406),
        norm: prop_bool(scope, slot, "norm"),
        stride: prop_i32(scope, slot, "stride").unwrap_or(0).max(0) as usize,
        offset: prop_i32(scope, slot, "offset").unwrap_or(0).max(0) as usize,
    })
}

fn active_draw_color(
    scope: &mut v8::PinScope<'_, '_>,
    xst: Local<'_, v8::Object>,
) -> ([f32; 4], bool) {
    let mut color = [0.42f32, 0.58, 0.74, 1.0];
    let mut has_grad = false;
    if let Some(prog) = prop_obj(scope, xst, "_curProg") {
        if let Some(arr) = priv_get_val(scope, prog.into(), PRIV_GL_PROG_COLOR)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            for (i, slot) in color.iter_mut().enumerate() {
                if let Some(n) = idx_f64(scope, arr, i as u32) {
                    *slot = (n as f32).clamp(0.0, 1.0);
                }
            }
        }
        has_grad = priv_get_val(scope, prog.into(), PRIV_GL_PROG_GRAD)
            .is_some_and(|v| v.boolean_value(scope));
        let has_lit = priv_get_val(scope, prog.into(), PRIV_GL_PROG_HAS_LIT)
            .is_some_and(|v| v.boolean_value(scope));
        if let Some(unis) = priv_get_val_obj(scope, prog.into(), PRIV_GL_PROG_UNIS) {
            let picked = prop_str_lossy(scope, unis, "__lastColorHintName").or_else(|| {
                prop_str_lossy(scope, unis, "__lastColorName")
                    .filter(|nm| is_color_uniform_name(nm) || !has_lit)
            });
            if let Some(uname) = picked
                && let Some(uarr) = prop_arr(scope, unis, &uname)
            {
                let len = uarr.length();
                if len >= 3 {
                    for (i, slot) in color.iter_mut().take(len as usize).enumerate() {
                        if let Some(n) = idx_f64(scope, uarr, i as u32) {
                            *slot = (n as f32).clamp(0.0, 1.0);
                        }
                    }
                    if len == 3 {
                        color[3] = 1.0;
                    }
                }
            }
        }
    }
    (color, has_grad)
}

#[derive(Clone, Copy)]
struct ScreenVert {
    x: f32,
    y: f32,
    c: [f32; 4],
}

#[allow(clippy::too_many_arguments)]
fn put_px(
    store: &[Cell<u8>],
    fb_w: i32,
    x: i32,
    y: i32,
    c: [f32; 4],
    blend: bool,
    cm: [bool; 4],
    has_alpha: bool,
) {
    let idx = ((y as usize) * (fb_w as usize) + (x as usize)) * 4;
    if idx + 3 >= store.len() {
        return;
    }
    let sa = c[3].clamp(0.0, 1.0);
    let out = if blend {
        let inv = 1.0 - sa;
        let dr = f32::from(store[idx].get()) / 255.0;
        let dg = f32::from(store[idx + 1].get()) / 255.0;
        let db = f32::from(store[idx + 2].get()) / 255.0;
        let da = f32::from(store[idx + 3].get()) / 255.0;
        [
            f_to_u8(f64::from(c[0] * sa + dr * inv)),
            f_to_u8(f64::from(c[1] * sa + dg * inv)),
            f_to_u8(f64::from(c[2] * sa + db * inv)),
            if has_alpha {
                f_to_u8(f64::from(sa + da * inv))
            } else {
                255
            },
        ]
    } else {
        [
            f_to_u8(f64::from(c[0])),
            f_to_u8(f64::from(c[1])),
            f_to_u8(f64::from(c[2])),
            if has_alpha {
                f_to_u8(f64::from(sa))
            } else {
                255
            },
        ]
    };
    if cm[0] {
        store[idx].set(out[0]);
    }
    if cm[1] {
        store[idx + 1].set(out[1]);
    }
    if cm[2] {
        store[idx + 2].set(out[2]);
    }
    if cm[3] {
        store[idx + 3].set(out[3]);
    }
}

#[allow(clippy::too_many_arguments)]
fn raster_tri(
    store: &[Cell<u8>],
    fb_w: i32,
    clip: (i32, i32, i32, i32),
    v0: ScreenVert,
    v1: ScreenVert,
    v2: ScreenVert,
    blend: bool,
    cm: [bool; 4],
    has_alpha: bool,
) {
    let min_x = v0.x.min(v1.x).min(v2.x).floor() as i32;
    let max_x = v0.x.max(v1.x).max(v2.x).ceil() as i32;
    let min_y = v0.y.min(v1.y).min(v2.y).floor() as i32;
    let max_y = v0.y.max(v1.y).max(v2.y).ceil() as i32;
    let x0 = min_x.max(clip.0);
    let x1 = max_x.min(clip.2 - 1);
    let y0 = min_y.max(clip.1);
    let y1 = max_y.min(clip.3 - 1);
    if x0 > x1 || y0 > y1 {
        return;
    }
    let edge = |ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32| -> f32 {
        (px - ax) * (by - ay) - (py - ay) * (bx - ax)
    };
    let area = edge(v0.x, v0.y, v1.x, v1.y, v2.x, v2.y);
    if area.abs() < 1e-6 {
        return;
    }
    let inv_area = 1.0 / area;
    let sign = if area > 0.0 { 1.0f32 } else { -1.0f32 };
    for py in y0..=y1 {
        let fy = py as f32 + 0.5;
        for px in x0..=x1 {
            let fx = px as f32 + 0.5;
            let w0 = edge(v1.x, v1.y, v2.x, v2.y, fx, fy);
            let w1 = edge(v2.x, v2.y, v0.x, v0.y, fx, fy);
            let w2 = edge(v0.x, v0.y, v1.x, v1.y, fx, fy);
            if w0 * sign >= -1e-4 && w1 * sign >= -1e-4 && w2 * sign >= -1e-4 {
                let b0 = (w0 * inv_area).clamp(0.0, 1.0);
                let b1 = (w1 * inv_area).clamp(0.0, 1.0);
                let b2 = (w2 * inv_area).clamp(0.0, 1.0);
                let c = [
                    v0.c[0] * b0 + v1.c[0] * b1 + v2.c[0] * b2,
                    v0.c[1] * b0 + v1.c[1] * b1 + v2.c[1] * b2,
                    v0.c[2] * b0 + v1.c[2] * b1 + v2.c[2] * b2,
                    v0.c[3] * b0 + v1.c[3] * b1 + v2.c[3] * b2,
                ];
                put_px(store, fb_w, px, py, c, blend, cm, has_alpha);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn raster_line(
    store: &[Cell<u8>],
    fb_w: i32,
    clip: (i32, i32, i32, i32),
    v0: ScreenVert,
    v1: ScreenVert,
    blend: bool,
    cm: [bool; 4],
    has_alpha: bool,
) {
    let steps = (v1.x - v0.x)
        .abs()
        .max((v1.y - v0.y).abs())
        .ceil()
        .min(8192.0) as i32;
    let denom = steps.max(1) as f32;
    for i in 0..=steps {
        let t = i as f32 / denom;
        let px = (v0.x + (v1.x - v0.x) * t).floor() as i32;
        let py = (v0.y + (v1.y - v0.y) * t).floor() as i32;
        if px >= clip.0 && px < clip.2 && py >= clip.1 && py < clip.3 {
            let c = [
                v0.c[0] + (v1.c[0] - v0.c[0]) * t,
                v0.c[1] + (v1.c[1] - v0.c[1]) * t,
                v0.c[2] + (v1.c[2] - v0.c[2]) * t,
                v0.c[3] + (v1.c[3] - v0.c[3]) * t,
            ];
            put_px(store, fb_w, px, py, c, blend, cm, has_alpha);
        }
    }
}

fn draw_indexed_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'s, v8::Object>,
    mode: u32,
    indices: &[usize],
) {
    if indices.is_empty() {
        return;
    }
    let Some((fb_w, fb_h, ab)) = active_draw_fb(scope, base, xst) else {
        return;
    };
    if fb_w <= 0 || fb_h <= 0 {
        return;
    }
    let Some(va) = active_va_array(scope, xst) else {
        return;
    };
    let attr_names = prop_obj(scope, xst, "_curProg")
        .and_then(|p| priv_get_val(scope, p.into(), PRIV_GL_PROG_ATTR_NAMES))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let mut slots: Vec<(String, AttribData)> = Vec::new();
    for i in 0..16u32 {
        let Some(slot) = idx_obj(scope, va, i) else {
            continue;
        };
        let Some(ad) = read_attrib_data(scope, slot) else {
            continue;
        };
        let nm = attr_names
            .and_then(|a| a.get_index(scope, i))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        slots.push((nm, ad));
    }
    let is_pos_name = |nm: &str| {
        nm.contains("pos") || nm.contains("coord") || nm.contains("vert") || nm.contains("xy")
    };
    let is_col_name = |nm: &str| nm.contains("col") || nm.contains("clr") || nm.contains("rgb");
    let mut pos_i = slots
        .iter()
        .position(|(nm, ad)| ad.size >= 2 && is_pos_name(nm));
    let mut col_i = slots.iter().enumerate().find_map(|(idx, (nm, ad))| {
        (Some(idx) != pos_i && (ad.size == 3 || ad.size == 4) && is_col_name(nm)).then_some(idx)
    });
    if pos_i.is_none() {
        pos_i = slots
            .iter()
            .enumerate()
            .find_map(|(idx, (_, ad))| (Some(idx) != col_i && ad.size >= 2).then_some(idx));
    }
    if col_i.is_none() {
        col_i = slots.iter().enumerate().find_map(|(idx, (_, ad))| {
            (Some(idx) != pos_i && (ad.size == 3 || ad.size == 4)).then_some(idx)
        });
    }
    let Some(pos_idx) = pos_i else {
        return;
    };
    let pos = &slots[pos_idx].1;
    let col_attr = col_i.map(|idx| &slots[idx].1);
    let [vx, vy, vw, vh] = read_viewport(scope, base, xst);
    let (base_col, has_grad) = active_draw_color(scope, xst);
    let clip = scissor_bounds_top_down(scope, base, xst, fb_w, fb_h);
    let blend = prop_bool(scope, xst, "_blendOn");
    let cm = read_color_mask(scope, xst);
    let draw_fbo_bound = prop_obj(scope, xst, "_drawFbo").is_some();
    let has_alpha = draw_fbo_bound || context_has_alpha(scope, base);

    let fetch_vert = |vi: usize| -> ScreenVert {
        let nx = pos.read_comp(vi, 0);
        let ny = pos.read_comp(vi, 1);
        let sx = vx as f32 + (nx * 0.5 + 0.5) * vw as f32;
        let sy = fb_h as f32 - (vy as f32 + (ny * 0.5 + 0.5) * vh as f32);
        let c = if let Some(ca) = col_attr {
            [
                ca.read_comp(vi, 0).clamp(0.0, 1.0),
                ca.read_comp(vi, 1).clamp(0.0, 1.0),
                ca.read_comp(vi, 2).clamp(0.0, 1.0),
                if ca.size >= 4 {
                    ca.read_comp(vi, 3).clamp(0.0, 1.0)
                } else {
                    1.0
                },
            ]
        } else if has_grad {
            let gx = (nx * 0.5 + 0.5).clamp(0.0, 1.0);
            let gy = (ny * 0.5 + 0.5).clamp(0.0, 1.0);
            [
                (base_col[0] * 0.65 + gx * 0.35).clamp(0.0, 1.0),
                (base_col[1] * 0.65 + gy * 0.35).clamp(0.0, 1.0),
                (base_col[2] * 0.75 + (1.0 - gx) * 0.25).clamp(0.0, 1.0),
                base_col[3],
            ]
        } else {
            base_col
        };
        ScreenVert { x: sx, y: sy, c }
    };

    let store = ab.get_backing_store();
    match mode {
        0 => {
            for &vi in indices {
                let v = fetch_vert(vi);
                let px = v.x.floor() as i32;
                let py = v.y.floor() as i32;
                if px >= clip.0 && px < clip.2 && py >= clip.1 && py < clip.3 {
                    put_px(&store, fb_w, px, py, v.c, blend, cm, has_alpha);
                }
            }
        }
        1 => {
            for pair in indices.as_chunks::<2>().0 {
                raster_line(
                    &store,
                    fb_w,
                    clip,
                    fetch_vert(pair[0]),
                    fetch_vert(pair[1]),
                    blend,
                    cm,
                    has_alpha,
                );
            }
        }
        2 if indices.len() >= 2 => {
            for w in indices.windows(2) {
                raster_line(
                    &store,
                    fb_w,
                    clip,
                    fetch_vert(w[0]),
                    fetch_vert(w[1]),
                    blend,
                    cm,
                    has_alpha,
                );
            }
            raster_line(
                &store,
                fb_w,
                clip,
                fetch_vert(*indices.last().unwrap()),
                fetch_vert(indices[0]),
                blend,
                cm,
                has_alpha,
            );
        }
        3 => {
            for w in indices.windows(2) {
                raster_line(
                    &store,
                    fb_w,
                    clip,
                    fetch_vert(w[0]),
                    fetch_vert(w[1]),
                    blend,
                    cm,
                    has_alpha,
                );
            }
        }
        4 => {
            for tri in indices.as_chunks::<3>().0 {
                raster_tri(
                    &store,
                    fb_w,
                    clip,
                    fetch_vert(tri[0]),
                    fetch_vert(tri[1]),
                    fetch_vert(tri[2]),
                    blend,
                    cm,
                    has_alpha,
                );
            }
        }
        5 => {
            for w in indices.windows(3) {
                raster_tri(
                    &store,
                    fb_w,
                    clip,
                    fetch_vert(w[0]),
                    fetch_vert(w[1]),
                    fetch_vert(w[2]),
                    blend,
                    cm,
                    has_alpha,
                );
            }
        }
        6 if indices.len() >= 3 => {
            let v0 = fetch_vert(indices[0]);
            for w in indices[1..].windows(2) {
                raster_tri(
                    &store,
                    fb_w,
                    clip,
                    v0,
                    fetch_vert(w[0]),
                    fetch_vert(w[1]),
                    blend,
                    cm,
                    has_alpha,
                );
            }
        }
        _ => {}
    }
    if !draw_fbo_bound {
        set_prop_bool(scope, xst, "_fbDirty", true);
    }
}

pub(crate) fn op_draw_arrays<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'s, v8::Object>,
    mode: u32,
    first: i32,
    count: i32,
) {
    if first < 0 || count <= 0 {
        return;
    }
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst)
        && let Some(state) = super::webgl_gpu::with_ctx(cid, |st| st.snapshot_draw_state())
    {
        let is_default = state.fbo_id == 0;
        super::webgl_gpu::push_cmd(
            cid,
            super::webgl_gpu::WebGlGpuCmd::DrawArrays {
                state: Box::new(state),
                mode,
                first: first as u32,
                count: count as u32,
                instance_count: 1,
            },
            is_default,
        );
        if is_default {
            set_prop_bool(scope, xst, "_fbDirty", true);
        }
        return;
    }
    let n = (count as usize).min(MAX_GL_DRAW_VERTS);
    let f = first as usize;
    let indices: Vec<usize> = (f..f.saturating_add(n)).collect();
    draw_indexed_list(scope, base, xst, mode, &indices);
}

pub(crate) fn op_draw_arrays_instanced<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'s, v8::Object>,
    mode: u32,
    first: i32,
    count: i32,
    instance_count: i32,
) {
    if first < 0 || count <= 0 || instance_count <= 0 {
        return;
    }
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst)
        && let Some(state) = super::webgl_gpu::with_ctx(cid, |st| st.snapshot_draw_state())
    {
        let is_default = state.fbo_id == 0;
        super::webgl_gpu::push_cmd(
            cid,
            super::webgl_gpu::WebGlGpuCmd::DrawArrays {
                state: Box::new(state),
                mode,
                first: first as u32,
                count: count as u32,
                instance_count: instance_count as u32,
            },
            is_default,
        );
        if is_default {
            set_prop_bool(scope, xst, "_fbDirty", true);
        }
        return;
    }
    op_draw_arrays(scope, base, xst, mode, first, count);
}

pub(crate) fn op_draw_elements<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'s, v8::Object>,
    mode: u32,
    count: i32,
    idx_type: u32,
    offset: i32,
) {
    if count <= 0 || offset < 0 {
        return;
    }
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst)
        && let Some(state) = super::webgl_gpu::with_ctx(cid, |st| st.snapshot_draw_state())
    {
        let is_default = state.fbo_id == 0;
        super::webgl_gpu::push_cmd(
            cid,
            super::webgl_gpu::WebGlGpuCmd::DrawElements {
                state: Box::new(state),
                mode,
                count: count as u32,
                index_type: idx_type,
                offset: offset as u32,
                instance_count: 1,
            },
            is_default,
        );
        if is_default {
            set_prop_bool(scope, xst, "_fbDirty", true);
        }
        return;
    }
    let Some(elem_buf) = active_elem_buf(scope, xst) else {
        return;
    };
    let Some(ab) = priv_get_val(scope, elem_buf.into(), PRIV_GL_BUF_DATA)
        .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
    else {
        return;
    };
    let store = ab.get_backing_store();
    let es: usize = match idx_type {
        0x1401 => 1,
        0x1403 => 2,
        0x1405 => 4,
        _ => return,
    };
    let n = (count as usize).min(MAX_GL_DRAW_VERTS);
    let off0 = offset as usize;
    let mut indices = Vec::with_capacity(n);
    for i in 0..n {
        let p = off0.saturating_add(i * es);
        if p + es > store.len() {
            break;
        }
        let idx = match es {
            1 => usize::from(store[p].get()),
            2 => usize::from(u16::from_le_bytes([store[p].get(), store[p + 1].get()])),
            _ => u32::from_le_bytes([
                store[p].get(),
                store[p + 1].get(),
                store[p + 2].get(),
                store[p + 3].get(),
            ]) as usize,
        };
        indices.push(idx);
    }
    draw_indexed_list(scope, base, xst, mode, &indices);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn op_draw_elements_instanced<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'s, v8::Object>,
    mode: u32,
    count: i32,
    idx_type: u32,
    offset: i32,
    instance_count: i32,
) {
    if count <= 0 || offset < 0 || instance_count <= 0 {
        return;
    }
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst)
        && let Some(state) = super::webgl_gpu::with_ctx(cid, |st| st.snapshot_draw_state())
    {
        let is_default = state.fbo_id == 0;
        super::webgl_gpu::push_cmd(
            cid,
            super::webgl_gpu::WebGlGpuCmd::DrawElements {
                state: Box::new(state),
                mode,
                count: count as u32,
                index_type: idx_type,
                offset: offset as u32,
                instance_count: instance_count as u32,
            },
            is_default,
        );
        if is_default {
            set_prop_bool(scope, xst, "_fbDirty", true);
        }
        return;
    }
    op_draw_elements(scope, base, xst, mode, count, idx_type, offset);
}

/// Spec-compliant `gl.readPixels(x, y, width, height, format, type, dst, dstOffset?)` with
/// bottom-left WebGL origin mapping, `PACK_ALIGNMENT` / `PACK_ROW_LENGTH` / `PACK_SKIP_*`,
/// and WebGL2 `dstOffset`.
pub(crate) fn op_read_pixels(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    args: &v8::FunctionCallbackArguments<'_>,
) {
    let rx = args.get(0).int32_value(scope).unwrap_or(0);
    let ry = args.get(1).int32_value(scope).unwrap_or(0);
    let rw = args.get(2).int32_value(scope).unwrap_or(0).max(0);
    let rh = args.get(3).int32_value(scope).unwrap_or(0).max(0);
    let format = args.get(4).uint32_value(scope).unwrap_or(0x1908);
    let dst_val = args.get(6);
    if rw == 0 || rh == 0 || !dst_val.is_array_buffer_view() {
        return;
    }
    let dst_off_elems = if args.length() >= 8 {
        args.get(7).uint32_value(scope).unwrap_or(0) as usize
    } else {
        0
    };
    let comps: usize = match format {
        0x1906 | 0x1903 => 1,
        0x8227 => 2,
        0x1907 => 3,
        _ => 4,
    };
    let bpe = as_obj(dst_val)
        .and_then(|o| prop_u32(scope, o, "BYTES_PER_ELEMENT"))
        .unwrap_or(1)
        .max(1) as usize;
    let align = super::webgl_fb::prop_i32_defined(scope, xst, "_packAlign")
        .unwrap_or(4)
        .clamp(1, 8) as usize;
    let pack_row_len = prop_i32(scope, xst, "_packRowLen").unwrap_or(0).max(0) as usize;
    let skip_rows = prop_i32(scope, xst, "_packSkipRows").unwrap_or(0).max(0) as usize;
    let skip_pixels = prop_i32(scope, xst, "_packSkipPixels").unwrap_or(0).max(0) as usize;
    let row_elems = if pack_row_len > 0 {
        pack_row_len
    } else {
        rw as usize
    };
    let row_bytes = row_elems.saturating_mul(comps).saturating_mul(bpe);
    let row_stride_bytes = row_bytes.saturating_add(align - 1) & !(align - 1);
    let row_stride_elems = row_stride_bytes / bpe;
    let gpu_px = super::webgl_gpu::try_read_pixels_gpu(scope, xst);
    let fb_opt = if gpu_px.is_some() {
        None
    } else {
        active_read_fb(scope, base, xst)
    };
    let sample_rgba = |store: &[Cell<u8>], fb_w: i32, fb_h: i32, gx: i32, gy: i32| -> [u8; 4] {
        let src_y = fb_h - 1 - gy;
        if gx < 0 || gx >= fb_w || src_y < 0 || src_y >= fb_h {
            return [0, 0, 0, 0];
        }
        let idx = ((src_y as usize) * (fb_w as usize) + (gx as usize)) * 4;
        if idx + 3 >= store.len() {
            return [0, 0, 0, 0];
        }
        [
            store[idx].get(),
            store[idx + 1].get(),
            store[idx + 2].get(),
            store[idx + 3].get(),
        ]
    };
    let sample_gpu =
        |buf: &[u8], fb_w: i32, fb_h: i32, flip_y: bool, gx: i32, gy: i32| -> [u8; 4] {
            let src_y = if flip_y { fb_h - 1 - gy } else { gy };
            if gx < 0 || gx >= fb_w || src_y < 0 || src_y >= fb_h {
                return [0, 0, 0, 0];
            }
            let idx = ((src_y as usize) * (fb_w as usize) + (gx as usize)) * 4;
            if idx + 3 >= buf.len() {
                return [0, 0, 0, 0];
            }
            [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
        };

    let is_u8_view = dst_val.is_uint8_array() || dst_val.is_uint8_clamped_array();
    if is_u8_view && let Ok(view) = Local::<v8::ArrayBufferView>::try_from(dst_val) {
        let byte_off = view.byte_offset();
        let byte_len = view.byte_length();
        if let Some(dst_ab) = view.buffer(scope) {
            let dst_store = dst_ab.get_backing_store();
            let fb_meta = fb_opt.map(|(w, h, ab)| (w, h, ab.get_backing_store()));
            for row in 0..(rh as usize) {
                let dst_row_base = dst_off_elems
                    .saturating_add(
                        skip_rows
                            .saturating_add(row)
                            .saturating_mul(row_stride_bytes),
                    )
                    .saturating_add(skip_pixels.saturating_mul(comps));
                if dst_row_base >= byte_len {
                    break;
                }
                let gy = ry.saturating_add(row as i32);
                for col in 0..(rw as usize) {
                    let gx = rx.saturating_add(col as i32);
                    let px = if let Some((gw, gh, is_def, ref gbuf)) = gpu_px {
                        sample_gpu(gbuf, gw as i32, gh as i32, is_def, gx, gy)
                    } else if let Some((fb_w, fb_h, ref fb_store)) = fb_meta {
                        sample_rgba(fb_store, fb_w, fb_h, gx, gy)
                    } else {
                        [0, 0, 0, 0]
                    };
                    let pix_base = dst_row_base.saturating_add(col.saturating_mul(comps));
                    for c in 0..comps {
                        let rel = pix_base.saturating_add(c);
                        if rel >= byte_len || byte_off + rel >= dst_store.len() {
                            break;
                        }
                        let byte = if format == 0x1906 { px[3] } else { px[c] };
                        dst_store[byte_off + rel].set(byte);
                    }
                }
            }
            return;
        }
    }

    let is_float = dst_val.is_float32_array();
    if let Some(d) = as_obj(dst_val) {
        let len = prop_u32(scope, d, "length").unwrap_or(0) as usize;
        let fb_meta = fb_opt.map(|(w, h, ab)| (w, h, ab.get_backing_store()));
        for row in 0..(rh as usize) {
            let dst_row_base = dst_off_elems
                .saturating_add(
                    skip_rows
                        .saturating_add(row)
                        .saturating_mul(row_stride_elems),
                )
                .saturating_add(skip_pixels.saturating_mul(comps));
            if dst_row_base >= len {
                break;
            }
            let gy = ry.saturating_add(row as i32);
            for col in 0..(rw as usize) {
                let gx = rx.saturating_add(col as i32);
                let px = if let Some((gw, gh, is_def, ref gbuf)) = gpu_px {
                    sample_gpu(gbuf, gw as i32, gh as i32, is_def, gx, gy)
                } else if let Some((fb_w, fb_h, ref fb_store)) = fb_meta {
                    sample_rgba(fb_store, fb_w, fb_h, gx, gy)
                } else {
                    [0, 0, 0, 0]
                };
                let pix_base = dst_row_base.saturating_add(col.saturating_mul(comps));
                for c in 0..comps {
                    let elem_i = pix_base.saturating_add(c);
                    if elem_i >= len {
                        break;
                    }
                    let byte = if format == 0x1906 { px[3] } else { px[c] };
                    let val: Local<v8::Value> = if is_float {
                        v8::Number::new(scope, f64::from(byte) / 255.0).into()
                    } else {
                        v8::Integer::new(scope, i32::from(byte)).into()
                    };
                    d.set_index(scope, elem_i as u32, val);
                }
            }
        }
    }
}
