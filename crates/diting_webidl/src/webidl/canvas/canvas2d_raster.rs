//! Canvas2D state backing store, 2D affine matrix algebra,
//! scanline fill/stroke rasterizer, and `Path2D` subpath extraction.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use v8::Local;

use super::canvas_api::PRIV_C2D_ATTR;
use super::canvas_font::PRIV_C2D_FONT;
use super::canvas2d_elem::parse_css_color;
pub(crate) use super::path2d::{NativePath2D, SubPath, extract_p2d_subs as extract_subs};
use crate::webidl::core::v8_util::{
    priv_get, priv_get_obj, priv_set, prop_f64, prop_i32, set_prop_f64, set_prop_i32,
};
use crate::webidl::fetch::blob_form::{set_prop, v8_str};

pub(crate) const MAX_C2D_BYTES: usize = 128 * 1024 * 1024;
const PRIV_C2D_ST: &[u8] = b"diting#c2d_st";
const PRIV_C2D_ID: &[u8] = b"diting#c2d_id";

pub(crate) use crate::webidl::core::v8_helpers::js_round;

static NEXT_C2D_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub(crate) struct CachedC2dFont {
    pub(crate) raw_input: String,
    pub(crate) px: f64,
    pub(crate) fam_class: &'static str,
    pub(crate) fams: Vec<(String, bool)>,
    pub(crate) weight: i32,
    pub(crate) weight_num: bool,
    pub(crate) italic: bool,
    pub(crate) bold: bool,
    pub(crate) small_caps: bool,
    pub(crate) raster_size: i32,
    pub(crate) raster_bold: bool,
    pub(crate) raster_mono: bool,
    pub(crate) sig: u64,
}

pub(crate) struct NativeC2dState {
    pub(crate) w: i32,
    pub(crate) h: i32,
    pub(crate) mat: [f64; 6],
    pub(crate) mat_stack: Vec<[f64; 6]>,
    pub(crate) path: NativePath2D,
    pub(crate) last_fill_str: String,
    pub(crate) last_fill_rgba: [u8; 4],
    pub(crate) last_stroke_str: String,
    pub(crate) last_stroke_rgba: [u8; 4],
    pub(crate) font: Option<CachedC2dFont>,
    pub(crate) font_platform: Option<&'static str>,
}

impl NativeC2dState {
    fn new(w: i32, h: i32) -> Self {
        Self {
            w,
            h,
            mat: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            mat_stack: Vec::new(),
            path: NativePath2D::default(),
            last_fill_str: "#000000".to_string(),
            last_fill_rgba: [0, 0, 0, 255],
            last_stroke_str: "#000000".to_string(),
            last_stroke_rgba: [0, 0, 0, 255],
            font: None,
            font_platform: None,
        }
    }
}

thread_local! {
    static C2D_NATIVE: RefCell<HashMap<u64, NativeC2dState>> = RefCell::new(HashMap::new());
}

#[inline]
pub(crate) fn c2d_id_of(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Object>,
) -> Option<u64> {
    let v = priv_get(scope, ctx, PRIV_C2D_ID)?;
    let n = v.number_value(scope)?;
    (n.is_finite() && n >= 1.0).then_some(n as u64)
}

#[inline]
pub(crate) fn c2d_id_of_st(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
) -> Option<u64> {
    let n = prop_f64(scope, st, "c2dId")?;
    (n.is_finite() && n >= 1.0).then_some(n as u64)
}

#[inline]
pub(crate) fn with_c2d_native<R>(id: u64, f: impl FnOnce(&NativeC2dState) -> R) -> Option<R> {
    C2D_NATIVE.with(|map| map.borrow().get(&id).map(f))
}

#[inline]
pub(crate) fn with_c2d_native_mut<R>(
    id: u64,
    f: impl FnOnce(&mut NativeC2dState) -> R,
) -> Option<R> {
    C2D_NATIVE.with(|map| map.borrow_mut().get_mut(&id).map(f))
}

#[inline]
pub(crate) fn parse_color_cached_fill(id: u64, raw: &str) -> [u8; 4] {
    if raw.is_empty() {
        return [0, 0, 0, 255];
    }
    C2D_NATIVE.with(|map| {
        if let Some(ns) = map.borrow_mut().get_mut(&id) {
            if ns.last_fill_str == raw {
                return ns.last_fill_rgba;
            }
            let rgba = parse_css_color(raw);
            ns.last_fill_str.clear();
            ns.last_fill_str.push_str(raw);
            ns.last_fill_rgba = rgba;
            return rgba;
        }
        parse_css_color(raw)
    })
}

#[inline]
pub(crate) fn parse_color_cached_stroke(id: u64, raw: &str) -> [u8; 4] {
    if raw.is_empty() {
        return [0, 0, 0, 255];
    }
    C2D_NATIVE.with(|map| {
        if let Some(ns) = map.borrow_mut().get_mut(&id) {
            if ns.last_stroke_str == raw {
                return ns.last_stroke_rgba;
            }
            let rgba = parse_css_color(raw);
            ns.last_stroke_str.clear();
            ns.last_stroke_str.push_str(raw);
            ns.last_stroke_rgba = rgba;
            return rgba;
        }
        parse_css_color(raw)
    })
}

pub(crate) fn c2d_invalidate_font(scope: &mut v8::PinScope<'_, '_>, ctx: Local<'_, v8::Object>) {
    if let Some(id) = c2d_id_of(scope, ctx) {
        let _ = with_c2d_native_mut(id, |ns| ns.font = None);
    }
}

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
    let prev_st = priv_get_obj(scope, ctx, PRIV_C2D_ST);
    let old_id = c2d_id_of(scope, ctx);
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

    let c2d_id = if let Some(id) = old_id {
        C2D_NATIVE.with(|map| {
            map.borrow_mut().insert(id, NativeC2dState::new(w, h));
        });
        id
    } else {
        let id = NEXT_C2D_ID.fetch_add(1, Ordering::Relaxed);
        C2D_NATIVE.with(|map| {
            map.borrow_mut().insert(id, NativeC2dState::new(w, h));
        });
        let id_v = v8::Number::new(scope, id as f64);
        priv_set(scope, ctx, PRIV_C2D_ID, id_v.into());
        id
    };
    set_prop_f64(scope, st, "c2dId", c2d_id as f64);

    let null_v: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, st, "clip", null_v);
    let stack = v8::Array::new(scope, 0);
    set_prop(scope, st, "stack", stack.into());
    set_prop_i32(scope, st, "dirtyGen", 1);
    set_prop_i32(scope, st, "flushedGen", 0);
    super::canvas2d_gpu::init_gpu_canvas(scope, prev_st, st, w, h);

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

#[inline]
pub(crate) fn read_mat_native(id: u64) -> [f64; 6] {
    with_c2d_native(id, |ns| ns.mat).unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
}

#[inline]
pub(crate) fn write_mat_native(id: u64, m: [f64; 6]) {
    let _ = with_c2d_native_mut(id, |ns| ns.mat = m);
}

#[inline]
pub(crate) fn write_mat(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>, m: [f64; 6]) {
    if let Some(id) = c2d_id_of_st(scope, st) {
        write_mat_native(id, m);
    }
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
#[allow(clippy::too_many_arguments, dead_code)] // Retained as single-pixel reference helper for direct callers & tests.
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
    if rgba[3] == 0 || global_alpha <= 0.0 || x < 0 || x >= w || y < 0 || y >= h {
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
    if rgba[3] == 255 && global_alpha >= 1.0 {
        buf[idx].set(rgba[0]);
        buf[idx + 1].set(rgba[1]);
        buf[idx + 2].set(rgba[2]);
        buf[idx + 3].set(255);
        return;
    }
    let alpha = if rgba[3] == 255 {
        global_alpha
    } else {
        (f64::from(rgba[3]) / 255.0) * global_alpha
    };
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

#[allow(clippy::large_enum_variant)] // Stack-allocated once per draw call to avoid per-draw heap allocation.
enum BlendMode {
    Transparent,
    Opaque([u8; 4]),
    Lut {
        r: [u8; 256],
        g: [u8; 256],
        b: [u8; 256],
        a: [u8; 256],
    },
}

/// Precomputed per-draw-call source-over blend style.
///
/// Built once per Canvas 2D draw call so spans and pixels skip per-pixel `f64`
/// divisions and `js_round` calls while staying byte-for-byte identical to
/// `c2d_set_pixel`.
pub(crate) struct BlendStyle(BlendMode);

fn build_blend_lut(rgba: [u8; 4], global_alpha: f64) -> BlendMode {
    let alpha = if rgba[3] == 255 {
        global_alpha
    } else {
        (f64::from(rgba[3]) / 255.0) * global_alpha
    };
    let inv = 1.0 - alpha;
    let sr = f64::from(rgba[0]) * alpha;
    let sg = f64::from(rgba[1]) * alpha;
    let sb = f64::from(rgba[2]) * alpha;
    let sa = f64::from(rgba[3]) * alpha;
    let mut r = [0u8; 256];
    let mut g = [0u8; 256];
    let mut b = [0u8; 256];
    let mut a = [0u8; 256];
    for d in 0..256usize {
        let df = (d as f64) * inv;
        r[d] = js_round(sr + df) as u8;
        g[d] = js_round(sg + df) as u8;
        b[d] = js_round(sb + df) as u8;
        a[d] = js_round(sa + df).min(255.0) as u8;
    }
    BlendMode::Lut { r, g, b, a }
}

impl BlendStyle {
    #[inline]
    pub(crate) fn new(rgba: [u8; 4], global_alpha: f64) -> Self {
        if rgba[3] == 0 || global_alpha <= 0.0 {
            return Self(BlendMode::Transparent);
        }
        if rgba[3] == 255 && global_alpha >= 1.0 {
            return Self(BlendMode::Opaque(rgba));
        }
        Self(build_blend_lut(rgba, global_alpha))
    }

    #[inline]
    pub(crate) fn is_transparent(&self) -> bool {
        matches!(self.0, BlendMode::Transparent)
    }

    #[inline]
    pub(crate) fn fill_span_unclipped(
        &self,
        buf: &[Cell<u8>],
        w: i32,
        h: i32,
        py: i32,
        px0: i32,
        px1: i32,
    ) -> bool {
        if w <= 0 || h <= 0 || py < 0 || py >= h {
            return false;
        }
        let x0 = px0.max(0);
        let x1 = px1.min(w);
        if x0 >= x1 {
            return false;
        }
        let row_off = (py as usize).saturating_mul((w as usize).saturating_mul(4));
        let start = row_off.saturating_add((x0 as usize).saturating_mul(4));
        let end = row_off
            .saturating_add((x1 as usize).saturating_mul(4))
            .min(buf.len());
        let n_bytes = end.saturating_sub(start) & !3;
        if n_bytes == 0 {
            return false;
        }
        let slice = &buf[start..start + n_bytes];
        match &self.0 {
            BlendMode::Transparent => false,
            BlendMode::Opaque(rgba) => {
                fill_opaque_slice(slice, *rgba);
                true
            }
            BlendMode::Lut { r, g, b, a } => {
                for px in slice.as_chunks::<4>().0 {
                    px[0].set(r[px[0].get() as usize]);
                    px[1].set(g[px[1].get() as usize]);
                    px[2].set(b[px[2].get() as usize]);
                    px[3].set(a[px[3].get() as usize]);
                }
                true
            }
        }
    }

    #[inline]
    pub(crate) fn set_pixel(
        &self,
        buf: &[Cell<u8>],
        clip: Option<&[Cell<u8>]>,
        w: i32,
        h: i32,
        x: i32,
        y: i32,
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
        self.write_at(buf, idx);
    }

    #[inline]
    fn write_at(&self, buf: &[Cell<u8>], idx: usize) {
        match &self.0 {
            BlendMode::Transparent => {}
            BlendMode::Opaque([r, g, b, a]) => {
                buf[idx].set(*r);
                buf[idx + 1].set(*g);
                buf[idx + 2].set(*b);
                buf[idx + 3].set(*a);
            }
            BlendMode::Lut { r, g, b, a } => {
                buf[idx].set(r[buf[idx].get() as usize]);
                buf[idx + 1].set(g[buf[idx + 1].get() as usize]);
                buf[idx + 2].set(b[buf[idx + 2].get() as usize]);
                buf[idx + 3].set(a[buf[idx + 3].get() as usize]);
            }
        }
    }
}

#[inline]
fn blend_rgba_onto_cell(dp: &[Cell<u8>; 4], sr: u8, sg: u8, sb: u8, sa: u8, ga: f64) {
    let alpha = if sa == 255 {
        ga
    } else {
        (f64::from(sa) / 255.0) * ga
    };
    let inv = 1.0 - alpha;
    dp[0].set(js_round(f64::from(sr) * alpha + f64::from(dp[0].get()) * inv) as u8);
    dp[1].set(js_round(f64::from(sg) * alpha + f64::from(dp[1].get()) * inv) as u8);
    dp[2].set(js_round(f64::from(sb) * alpha + f64::from(dp[2].get()) * inv) as u8);
    dp[3].set(js_round(f64::from(sa) * alpha + f64::from(dp[3].get()) * inv).min(255.0) as u8);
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

#[derive(Clone, Copy)]
struct ScanEdge {
    y_min: f64,
    y_max: f64,
    x1: f64,
    y1: f64,
    dx_per_y: f64,
    dir: i32,
}

pub(crate) fn each_span(
    polys: &[Vec<[f64; 2]>],
    evenodd: bool,
    w: i32,
    h: i32,
    mut f: impl FnMut(i32, i32, i32),
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let est: usize = polys.iter().map(Vec::len).sum();
    let mut edges: Vec<ScanEdge> = Vec::with_capacity(est);
    let mut ylo = f64::INFINITY;
    let mut yhi = f64::NEG_INFINITY;
    let h_max_yc = (h - 1) as f64 + 0.5;
    let mut push = |x1: f64, y1: f64, x2: f64, y2: f64| {
        if y1 == y2 || !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
            return;
        }
        let (y_min, y_max, dir) = if y2 > y1 { (y1, y2, 1) } else { (y2, y1, -1) };
        if y_max <= 0.5 || y_min > h_max_yc {
            return;
        }
        let dx_per_y = (x2 - x1) / (y2 - y1);
        if !dx_per_y.is_finite() {
            return;
        }
        edges.push(ScanEdge {
            y_min,
            y_max,
            x1,
            y1,
            dx_per_y,
            dir,
        });
        ylo = ylo.min(y_min);
        yhi = yhi.max(y_max);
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
    if py0 > py1 {
        return;
    }
    let use_active = edges.len() > 16;
    if use_active {
        edges.sort_by(|a, b| a.y_min.total_cmp(&b.y_min));
    }
    let mut active: Vec<ScanEdge> = if use_active {
        Vec::with_capacity(edges.len().min(32))
    } else {
        Vec::new()
    };
    let mut next_edge = 0usize;
    let mut evs: Vec<(f64, i32)> = Vec::with_capacity(edges.len().min(32));
    for py in py0..=py1 {
        let yc = py as f64 + 0.5;
        evs.clear();
        if use_active {
            while next_edge < edges.len() && edges[next_edge].y_min <= yc {
                let e = edges[next_edge];
                next_edge += 1;
                if yc < e.y_max {
                    active.push(e);
                }
            }
            active.retain(|e| yc < e.y_max);
            for e in &active {
                evs.push((e.x1 + (yc - e.y1) * e.dx_per_y, e.dir));
            }
        } else {
            for e in &edges {
                if e.y_min <= yc && yc < e.y_max {
                    evs.push((e.x1 + (yc - e.y1) * e.dx_per_y, e.dir));
                }
            }
        }
        if evs.is_empty() {
            continue;
        }
        if evs.len() == 2 {
            if evs[0].0.total_cmp(&evs[1].0) == std::cmp::Ordering::Greater {
                evs.swap(0, 1);
            }
        } else if evs.len() > 2 {
            evs.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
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
                if px0 < px1 {
                    f(py, px0, px1);
                }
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
    p: [f64; 2],
    q: [f64; 2],
    rad: i32,
    style: &BlendStyle,
) {
    if style.is_transparent()
        || ![p[0], p[1], q[0], q[1]].iter().all(|v| v.is_finite())
        || w <= 0
        || h <= 0
    {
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
    let reach = rad as f64 + 0.5;
    let bx0 = (min_x.floor() as i32).max(0);
    let bx1 = (max_x.ceil() as i32).min(w - 1);
    let by0 = (min_y.floor() as i32).max(0);
    let by1 = (max_y.ceil() as i32).min(h - 1);
    if bx0 > bx1 || by0 > by1 {
        return;
    }
    let unclipped = clip.is_none();
    // Single-pass axis-aligned fast path (horizontal/vertical gridlines & box
    // strokes): visits every pixel at most once with zero distance math and
    // zero translucent overdraw.
    if dy == 0.0 || dx == 0.0 {
        let x_lo_f = p[0].min(q[0]);
        let x_hi_f = p[0].max(q[0]);
        let y_lo_f = p[1].min(q[1]);
        let y_hi_f = p[1].max(q[1]);
        let mut rx0 = ((x_lo_f - reach).ceil() as i32).max(bx0);
        let mut rx1 = ((x_hi_f + reach).floor() as i32).min(bx1);
        let mut ry0 = ((y_lo_f - reach).ceil() as i32).max(by0);
        let mut ry1 = ((y_hi_f + reach).floor() as i32).min(by1);
        while rx0 <= rx1 && (x_lo_f - rx0 as f64) > reach {
            rx0 += 1;
        }
        while rx1 >= rx0 && (rx1 as f64 - x_hi_f) > reach {
            rx1 -= 1;
        }
        while ry0 <= ry1 && (y_lo_f - ry0 as f64) > reach {
            ry0 += 1;
        }
        while ry1 >= ry0 && (ry1 as f64 - y_hi_f) > reach {
            ry1 -= 1;
        }
        if rx0 > rx1 || ry0 > ry1 {
            return;
        }
        if unclipped {
            for py in ry0..=ry1 {
                style.fill_span_unclipped(buf, w, h, py, rx0, rx1 + 1);
            }
        } else {
            for py in ry0..=ry1 {
                for px in rx0..=rx1 {
                    style.set_pixel(buf, clip, w, h, px, py);
                }
            }
        }
        return;
    }
    // Single-pass scanline rasterizer for all non-axis-aligned strokes (every
    // radius >= 1), visiting each pixel at most once regardless of alpha so
    // thin translucent strokes never suffer 9-18x overdraw.
    let len2 = dx * dx + dy * dy;
    let inv_len2 = if len2 > 0.0 { 1.0 / len2 } else { 0.0 };
    for py in by0..=by1 {
        let fy = py as f64;
        let (row_x0, row_x1) = if dy.abs() > 1e-9 && dx.abs() < 1e12 {
            let ta = (fy - reach - p[1]) / dy;
            let tb = (fy + reach - p[1]) / dy;
            let t_min_raw = ta.min(tb);
            let t_max_raw = ta.max(tb);
            if t_max_raw < -1e-6 || t_min_raw > 1.0 + 1e-6 {
                continue;
            }
            let t_lo = t_min_raw.clamp(0.0, 1.0);
            let t_hi = t_max_raw.clamp(0.0, 1.0);
            let cx_a = p[0] + dx * t_lo;
            let cx_b = p[0] + dx * t_hi;
            let rx0 = ((cx_a.min(cx_b) - reach - 1.0).floor() as i32).max(bx0);
            let rx1 = ((cx_a.max(cx_b) + reach + 1.0).ceil() as i32).min(bx1);
            if rx0 > rx1 {
                continue;
            }
            (rx0, rx1)
        } else {
            (bx0, bx1)
        };
        let dy_term = (fy - p[1]) * dy;
        if unclipped {
            let mut run_start: Option<i32> = None;
            for px in row_x0..=row_x1 {
                let fx = px as f64;
                let t = (((fx - p[0]) * dx + dy_term) * inv_len2).clamp(0.0, 1.0);
                let cx = p[0] + dx * t;
                let cy = p[1] + dy * t;
                if (fx - cx).abs() <= reach && (fy - cy).abs() <= reach {
                    if run_start.is_none() {
                        run_start = Some(px);
                    }
                } else if let Some(s) = run_start.take() {
                    style.fill_span_unclipped(buf, w, h, py, s, px);
                }
            }
            if let Some(s) = run_start {
                style.fill_span_unclipped(buf, w, h, py, s, row_x1 + 1);
            }
        } else {
            for px in row_x0..=row_x1 {
                let fx = px as f64;
                let t = (((fx - p[0]) * dx + dy_term) * inv_len2).clamp(0.0, 1.0);
                let cx = p[0] + dx * t;
                let cy = p[1] + dy * t;
                if (fx - cx).abs() <= reach && (fy - cy).abs() <= reach {
                    style.set_pixel(buf, clip, w, h, px, py);
                }
            }
        }
    }
}

/// Fast row-oriented `putImageData` copy into the canvas backing store.
#[allow(clippy::too_many_arguments)]
pub(crate) fn c2d_put_image_data(
    dst: &[Cell<u8>],
    w: i32,
    h: i32,
    src: &[Cell<u8>],
    iw: i32,
    ih: i32,
    dx: i64,
    dy: i64,
) -> bool {
    if w <= 0 || h <= 0 || iw <= 0 || ih <= 0 {
        return false;
    }
    let iw64 = iw as i64;
    let ih64 = ih as i64;
    let py_lo = dy.saturating_neg().clamp(0, ih64);
    let py_hi = (h as i64).saturating_sub(dy).clamp(0, ih64);
    let px_lo = dx.saturating_neg().clamp(0, iw64);
    let px_hi = (w as i64).saturating_sub(dx).clamp(0, iw64);
    if py_lo >= py_hi || px_lo >= px_hi {
        return false;
    }
    let cols = (px_hi - px_lo) as usize;
    let src_stride = (iw as usize).saturating_mul(4);
    let dst_stride = (w as usize).saturating_mul(4);
    let src_x_off = (px_lo as usize).saturating_mul(4);
    let dst_x_off = ((dx + px_lo) as usize).saturating_mul(4);
    let row_bytes = cols.saturating_mul(4);
    let mut touched = false;
    for py in py_lo..py_hi {
        let s0 = (py as usize)
            .saturating_mul(src_stride)
            .saturating_add(src_x_off);
        let d0 = ((dy + py) as usize)
            .saturating_mul(dst_stride)
            .saturating_add(dst_x_off);
        let s_avail = src.len().saturating_sub(s0);
        let d_avail = dst.len().saturating_sub(d0);
        let n = row_bytes.min(s_avail).min(d_avail) & !3;
        if n == 0 {
            continue;
        }
        for (d, s) in dst[d0..d0 + n].iter().zip(src[s0..s0 + n].iter()) {
            d.set(s.get());
        }
        touched = true;
    }
    touched
}

/// Fast axis-aligned `drawImage` blit with hoisted row bounds, precomputed `sx_lut`,
/// 1:1 unscaled fast path, transparent skip, opaque 4-byte copy, and repeated `sy`
/// row reuse when unclipped & opaque.
#[allow(clippy::too_many_arguments)]
pub(crate) fn c2d_draw_image_blit(
    dst: &[Cell<u8>],
    clip: Option<&[Cell<u8>]>,
    w: i32,
    h: i32,
    src: &[Cell<u8>],
    src_w: i32,
    src_h: i32,
    sx: f64,
    sy: f64,
    sw: f64,
    sh: f64,
    cap_dx: f64,
    cap_dy: f64,
    cap_dw: f64,
    cap_dh: f64,
    ga: f64,
) -> bool {
    if w <= 0
        || h <= 0
        || src_w <= 0
        || src_h <= 0
        || ga <= 0.0
        || ![sx, sy, sw, sh, cap_dx, cap_dy, cap_dw, cap_dh]
            .iter()
            .all(|v| v.is_finite())
        || cap_dw <= 0.0
        || cap_dh <= 0.0
    {
        return false;
    }
    let fx = sw / cap_dw;
    let fy = sh / cap_dh;
    let dw_lim = (cap_dw.ceil() as i64).clamp(0, i64::MAX);
    let dh_lim = (cap_dh.ceil() as i64).clamp(0, i64::MAX);
    let x0_i64 = js_round(cap_dx) as i64;
    let y0_i64 = js_round(cap_dy) as i64;
    let py_lo = y0_i64.saturating_neg().clamp(0, dh_lim);
    let mut py_hi = (h as i64).saturating_sub(y0_i64).clamp(0, dh_lim);
    while py_hi > py_lo && ((py_hi - 1) as f64) >= cap_dh {
        py_hi -= 1;
    }
    let px_lo = x0_i64.saturating_neg().clamp(0, dw_lim);
    let mut px_hi = (w as i64).saturating_sub(x0_i64).clamp(0, dw_lim);
    while px_hi > px_lo && ((px_hi - 1) as f64) >= cap_dw {
        px_hi -= 1;
    }
    if py_lo >= py_hi || px_lo >= px_hi {
        return false;
    }

    let span_w = (px_hi - px_lo) as usize;
    let mut sx_lut: Vec<i32> = Vec::with_capacity(span_w);
    let mut first_valid: Option<usize> = None;
    let mut last_valid: usize = 0;
    for i in 0..span_w {
        let px = px_lo + i as i64;
        let src_x = (sx + (px as f64) * fx).floor() as i64;
        if src_x >= 0 && src_x < src_w as i64 {
            if first_valid.is_none() {
                first_valid = Some(i);
            }
            last_valid = i;
            sx_lut.push(src_x as i32);
        } else {
            sx_lut.push(-1);
        }
    }
    let Some(first_col) = first_valid else {
        return false;
    };
    let sx_slice = &sx_lut[first_col..=last_valid];
    let col_count = sx_slice.len();
    let dst_x_base = (x0_i64 + px_lo + first_col as i64) as usize;
    let identity_sx0: Option<usize> = if sx_slice[0] >= 0 {
        let s0 = sx_slice[0];
        if sx_slice
            .iter()
            .enumerate()
            .all(|(i, &v)| v == s0 + i as i32)
        {
            Some(s0 as usize)
        } else {
            None
        }
    } else {
        None
    };

    let wu = w as usize;
    let src_stride = (src_w as usize).saturating_mul(4);
    let opaque_ga = ga >= 1.0;
    let mut touched = false;
    let mut prev_src_y: i64 = -1;
    let mut prev_dst_row_start: usize = 0;
    let mut prev_cols: usize = 0;
    let mut prev_row_all_opaque = false;

    for py in py_lo..py_hi {
        let src_y = (sy + (py as f64) * fy).floor() as i64;
        if src_y < 0 || src_y >= src_h as i64 {
            continue;
        }
        let src_row_base = (src_y as usize).saturating_mul(src_stride);
        let src_row_end = src_row_base.saturating_add(src_stride).min(src.len());
        if src_row_base >= src_row_end {
            continue;
        }
        let src_row = &src[src_row_base..src_row_end];
        let dst_y = (y0_i64 + py) as usize;
        let dst_pix_base = dst_y.saturating_mul(wu).saturating_add(dst_x_base);
        let dst_row_start = dst_pix_base.saturating_mul(4);
        let cols = col_count.min(dst.len().saturating_sub(dst_row_start) / 4);
        if cols == 0 {
            continue;
        }

        if let Some(cm) = clip {
            let dst_pxs = dst[dst_row_start..dst_row_start + cols * 4]
                .as_chunks::<4>()
                .0;
            for (col, (&sx_i, dp)) in sx_slice[..cols].iter().zip(dst_pxs.iter()).enumerate() {
                if sx_i < 0 {
                    continue;
                }
                let cm_idx = dst_pix_base + col;
                if cm_idx >= cm.len() || cm[cm_idx].get() == 0 {
                    continue;
                }
                let si = (sx_i as usize) * 4;
                if si + 3 >= src_row.len() {
                    continue;
                }
                let sa = src_row[si + 3].get();
                if sa == 0 {
                    continue;
                }
                touched = true;
                if opaque_ga && sa == 255 {
                    dp[0].set(src_row[si].get());
                    dp[1].set(src_row[si + 1].get());
                    dp[2].set(src_row[si + 2].get());
                    dp[3].set(255);
                } else {
                    blend_rgba_onto_cell(
                        dp,
                        src_row[si].get(),
                        src_row[si + 1].get(),
                        src_row[si + 2].get(),
                        sa,
                        ga,
                    );
                }
            }
            continue;
        }

        if prev_row_all_opaque && src_y == prev_src_y && cols == prev_cols {
            let n_bytes = cols * 4;
            let prev_row = &dst[prev_dst_row_start..prev_dst_row_start + n_bytes];
            let cur_row = &dst[dst_row_start..dst_row_start + n_bytes];
            for (d, s) in cur_row.iter().zip(prev_row.iter()) {
                d.set(s.get());
            }
            touched = true;
            continue;
        }

        let dst_pxs = dst[dst_row_start..dst_row_start + cols * 4]
            .as_chunks::<4>()
            .0;
        let mut row_all_opaque = opaque_ga;

        if let Some(s0) = identity_sx0
            && (s0 + cols) * 4 <= src_row.len()
        {
            let src_pxs = src_row[s0 * 4..(s0 + cols) * 4].as_chunks::<4>().0;
            for (sp, dp) in src_pxs.iter().zip(dst_pxs.iter()) {
                let sa = sp[3].get();
                if sa == 0 {
                    row_all_opaque = false;
                    continue;
                }
                touched = true;
                if opaque_ga && sa == 255 {
                    dp[0].set(sp[0].get());
                    dp[1].set(sp[1].get());
                    dp[2].set(sp[2].get());
                    dp[3].set(255);
                } else {
                    row_all_opaque = false;
                    blend_rgba_onto_cell(dp, sp[0].get(), sp[1].get(), sp[2].get(), sa, ga);
                }
            }
        } else {
            for (&sx_i, dp) in sx_slice[..cols].iter().zip(dst_pxs.iter()) {
                if sx_i < 0 {
                    row_all_opaque = false;
                    continue;
                }
                let si = (sx_i as usize) * 4;
                if si + 3 >= src_row.len() {
                    row_all_opaque = false;
                    continue;
                }
                let sa = src_row[si + 3].get();
                if sa == 0 {
                    row_all_opaque = false;
                    continue;
                }
                touched = true;
                if opaque_ga && sa == 255 {
                    dp[0].set(src_row[si].get());
                    dp[1].set(src_row[si + 1].get());
                    dp[2].set(src_row[si + 2].get());
                    dp[3].set(255);
                } else {
                    row_all_opaque = false;
                    blend_rgba_onto_cell(
                        dp,
                        src_row[si].get(),
                        src_row[si + 1].get(),
                        src_row[si + 2].get(),
                        sa,
                        ga,
                    );
                }
            }
        }
        prev_src_y = src_y;
        prev_dst_row_start = dst_row_start;
        prev_cols = cols;
        prev_row_all_opaque = row_all_opaque;
    }
    touched
}

/// Fast 1:1 RGBA tile blit for `fillText`/`strokeText` glyph tiles.
///
/// Hoists row/column bounds outside the pixel loops, skips zero-alpha background
/// pixels, directly copies opaque pixels without `f64` math, and uses exact
/// `js_round` blending for anti-aliased glyph edges.
#[allow(clippy::too_many_arguments)]
pub(crate) fn c2d_blit_rgba_tile(
    dst: &[Cell<u8>],
    clip: Option<&[Cell<u8>]>,
    w: i32,
    h: i32,
    tile: &[Cell<u8>],
    tw: i32,
    th: i32,
    x0: i64,
    y0: i64,
    g_alpha: f64,
) -> bool {
    if w <= 0 || h <= 0 || tw <= 0 || th <= 0 || g_alpha <= 0.0 {
        return false;
    }
    let ty_lo = y0.saturating_neg().clamp(0, th as i64) as usize;
    let ty_hi = (h as i64).saturating_sub(y0).clamp(0, th as i64) as usize;
    let tx_lo = x0.saturating_neg().clamp(0, tw as i64) as usize;
    let tx_hi = (w as i64).saturating_sub(x0).clamp(0, tw as i64) as usize;
    if ty_lo >= ty_hi || tx_lo >= tx_hi {
        return false;
    }

    let wu = w as usize;
    let src_stride = (tw as usize).saturating_mul(4);
    let src_x_off = tx_lo.saturating_mul(4);
    let dst_x_base = (x0 + tx_lo as i64) as usize;
    let row_cols = tx_hi - tx_lo;
    let row_bytes = row_cols.saturating_mul(4);
    let opaque_ga = g_alpha >= 1.0;
    let mut wrote = false;

    if let Some(cm) = clip {
        for ty in ty_lo..ty_hi {
            let s_row = ty.saturating_mul(src_stride).saturating_add(src_x_off);
            let dst_pix_base = ((y0 + ty as i64) as usize)
                .saturating_mul(wu)
                .saturating_add(dst_x_base);
            let d_row = dst_pix_base.saturating_mul(4);
            let valid_bytes = row_bytes
                .min(tile.len().saturating_sub(s_row))
                .min(dst.len().saturating_sub(d_row))
                & !3;
            if valid_bytes == 0 {
                continue;
            }
            let src_pxs = tile[s_row..s_row + valid_bytes].as_chunks::<4>().0;
            let dst_pxs = dst[d_row..d_row + valid_bytes].as_chunks::<4>().0;
            for (col, (sp, dp)) in src_pxs.iter().zip(dst_pxs.iter()).enumerate() {
                let sa = sp[3].get();
                if sa == 0 {
                    continue;
                }
                let cm_idx = dst_pix_base + col;
                if cm_idx >= cm.len() || cm[cm_idx].get() == 0 {
                    continue;
                }
                wrote = true;
                if opaque_ga && sa == 255 {
                    dp[0].set(sp[0].get());
                    dp[1].set(sp[1].get());
                    dp[2].set(sp[2].get());
                    dp[3].set(255);
                } else {
                    blend_rgba_onto_cell(dp, sp[0].get(), sp[1].get(), sp[2].get(), sa, g_alpha);
                }
            }
        }
        return wrote;
    }

    for ty in ty_lo..ty_hi {
        let s_row = ty.saturating_mul(src_stride).saturating_add(src_x_off);
        let d_row = ((y0 + ty as i64) as usize)
            .saturating_mul(wu)
            .saturating_add(dst_x_base)
            .saturating_mul(4);
        let valid_bytes = row_bytes
            .min(tile.len().saturating_sub(s_row))
            .min(dst.len().saturating_sub(d_row))
            & !3;
        if valid_bytes == 0 {
            continue;
        }
        let src_pxs = tile[s_row..s_row + valid_bytes].as_chunks::<4>().0;
        let dst_pxs = dst[d_row..d_row + valid_bytes].as_chunks::<4>().0;
        for (sp, dp) in src_pxs.iter().zip(dst_pxs.iter()) {
            let sa = sp[3].get();
            if sa == 0 {
                continue;
            }
            wrote = true;
            if opaque_ga && sa == 255 {
                dp[0].set(sp[0].get());
                dp[1].set(sp[1].get());
                dp[2].set(sp[2].get());
                dp[3].set(255);
            } else {
                blend_rgba_onto_cell(dp, sp[0].get(), sp[1].get(), sp[2].get(), sa, g_alpha);
            }
        }
    }
    wrote
}

/// Blit a cached pure-Rust RGBA byte slice tile onto the canvas backing store.
#[allow(clippy::too_many_arguments)]
pub(crate) fn c2d_blit_rgba_u8_tile(
    dst: &[Cell<u8>],
    clip: Option<&[Cell<u8>]>,
    w: i32,
    h: i32,
    tile: &[u8],
    tw: i32,
    th: i32,
    x0: i64,
    y0: i64,
    g_alpha: f64,
) -> bool {
    if w <= 0 || h <= 0 || tw <= 0 || th <= 0 || g_alpha <= 0.0 {
        return false;
    }
    let ty_lo = y0.saturating_neg().clamp(0, th as i64);
    let ty_hi = (h as i64).saturating_sub(y0).clamp(0, th as i64);
    let tx_lo = x0.saturating_neg().clamp(0, tw as i64);
    let tx_hi = (w as i64).saturating_sub(x0).clamp(0, tw as i64);
    if ty_lo >= ty_hi || tx_lo >= tx_hi {
        return false;
    }
    let wu = w as usize;
    let twu = tw as usize;
    let opaque_ga = g_alpha >= 1.0;
    let mut wrote = false;
    for ty in ty_lo..ty_hi {
        let dy = (y0 + ty) as usize;
        let dst_row = dy * wu;
        let src_row = (ty as usize) * twu;
        for tx in tx_lo..tx_hi {
            let dpix = dst_row + (x0 + tx) as usize;
            if let Some(cm) = clip
                && (dpix >= cm.len() || cm[dpix].get() == 0)
            {
                continue;
            }
            let si = (src_row + tx as usize) * 4;
            let di = dpix * 4;
            if si + 3 >= tile.len() || di + 3 >= dst.len() {
                continue;
            }
            let sa = tile[si + 3];
            if sa == 0 {
                continue;
            }
            wrote = true;
            let Ok(dp) = <&[Cell<u8>; 4]>::try_from(&dst[di..di + 4]) else {
                continue;
            };
            if opaque_ga && sa == 255 {
                dp[0].set(tile[si]);
                dp[1].set(tile[si + 1]);
                dp[2].set(tile[si + 2]);
                dp[3].set(255);
            } else {
                blend_rgba_onto_cell(dp, tile[si], tile[si + 1], tile[si + 2], sa, g_alpha);
            }
        }
    }
    wrote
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

    #[allow(clippy::too_many_arguments)]
    fn ref_set_pixel(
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
        let a_out = js_round(f64::from(rgba[3]) * alpha + f64::from(buf[idx + 3].get()) * inv)
            .min(255.0) as u8;
        buf[idx + 3].set(a_out);
    }

    #[allow(clippy::too_many_arguments)]
    fn ref_stamp_seg(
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
        let rad = rad.clamp(1, w.max(h).max(1));
        let min_x = p[0].min(q[0]) - rad as f64;
        let max_x = p[0].max(q[0]) + rad as f64;
        let min_y = p[1].min(q[1]) - rad as f64;
        let max_y = p[1].max(q[1]) + rad as f64;
        let dx = q[0] - p[0];
        let dy = q[1] - p[1];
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
                    ref_set_pixel(buf, clip, w, h, g_alpha, px, py, rgba);
                }
            }
        }
    }

    #[test]
    fn blend_style_matches_c2d_set_pixel_across_all_256_values() {
        let (w, h) = (256, 2);
        let mk_gradient = || {
            let mut v = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    let b = x as u8;
                    v.push(Cell::new(b));
                    v.push(Cell::new(b.wrapping_add(64)));
                    v.push(Cell::new(b.wrapping_add(128)));
                    v.push(Cell::new(if y == 0 { b } else { 255 - b }));
                }
            }
            v
        };
        let clip: Vec<Cell<u8>> = (0..(w * h))
            .map(|i| Cell::new(if (i % 3) != 0 { 1 } else { 0 }))
            .collect();

        for (rgba, ga) in [
            ([12, 34, 56, 255], 1.0),
            ([255, 255, 255, 255], 1.0),
            ([0, 0, 0, 255], 1.0),
            ([200, 100, 50, 0], 1.0),
            ([200, 100, 50, 255], 0.0),
            ([240, 80, 30, 255], 0.5),
            ([15, 220, 130, 180], 0.75),
            ([250, 10, 200, 128], 0.35),
            ([1, 254, 127, 1], 0.99),
            ([73, 149, 211, 254], 0.13),
        ] {
            let style = BlendStyle::new(rgba, ga);

            // 1. Unclipped fill_span_unclipped vs ref_set_pixel & c2d_set_pixel
            let fast_span = mk_gradient();
            let fast_px = mk_gradient();
            let ref_buf = mk_gradient();
            for py in 0..h {
                let wrote = style.fill_span_unclipped(&fast_span, w, h, py, 0, w);
                assert_eq!(wrote, !style.is_transparent());
                for px in 0..w {
                    c2d_set_pixel(&fast_px, None, w, h, ga, px, py, rgba);
                    ref_set_pixel(&ref_buf, None, w, h, ga, px, py, rgba);
                }
            }
            assert_eq!(
                snap(&fast_span),
                snap(&ref_buf),
                "span rgba={rgba:?} ga={ga}"
            );
            assert_eq!(
                snap(&fast_px),
                snap(&ref_buf),
                "set_pixel rgba={rgba:?} ga={ga}"
            );

            // 2. Clipped style.set_pixel vs ref_set_pixel
            let fast_clip = mk_gradient();
            let ref_clip = mk_gradient();
            for py in 0..h {
                for px in 0..w {
                    style.set_pixel(&fast_clip, Some(&clip), w, h, px, py);
                    ref_set_pixel(&ref_clip, Some(&clip), w, h, ga, px, py, rgba);
                }
            }
            assert_eq!(
                snap(&fast_clip),
                snap(&ref_clip),
                "clipped rgba={rgba:?} ga={ga}"
            );
        }
    }

    #[test]
    fn each_span_and_fill_span_match_reference() {
        let (w, h) = (48, 48);
        let init = [20u8, 40, 60, 220];

        // Circle with 64 segments (exercises active-edge list > 16 edges) + triangle + offscreen poly
        let mut circle = Vec::with_capacity(64);
        for i in 0..64 {
            let ang = (i as f64) * std::f64::consts::TAU / 64.0;
            circle.push([24.0 + 18.0 * ang.cos(), 24.0 + 18.0 * ang.sin()]);
        }
        let inner_hole: Vec<[f64; 2]> = (0..32)
            .map(|i| {
                let ang = (i as f64) * std::f64::consts::TAU / 32.0;
                [24.0 + 7.0 * ang.cos(), 24.0 + 7.0 * ang.sin()]
            })
            .collect();
        let offscreen = vec![[0.0, -20.0], [30.0, -20.0], [30.0, -5.0], [0.0, -5.0]];
        let triangle = vec![[4.0, 5.0], [42.0, 12.0], [15.0, 41.0]];

        for (polys, evenodd, rgba, ga) in [
            (vec![triangle.clone()], false, [255, 60, 10, 255], 1.0),
            (
                vec![circle.clone(), inner_hole.clone(), offscreen.clone()],
                true,
                [40, 200, 120, 180],
                0.6,
            ),
            (vec![circle, offscreen], false, [10, 90, 240, 255], 0.8),
        ] {
            let style = BlendStyle::new(rgba, ga);
            let fast = mk_buf(w, h, init);
            let ref_buf = mk_buf(w, h, init);

            each_span(&polys, evenodd, w, h, |py, px0, px1| {
                style.fill_span_unclipped(&fast, w, h, py, px0, px1);
            });

            // Naive reference scanline rasterizer
            let mut edges = Vec::new();
            for pts in &polys {
                for i in 0..pts.len() {
                    let a = pts[i];
                    let b = pts[(i + 1) % pts.len()];
                    if a[1] != b[1] {
                        edges.push([a[0], a[1], b[0], b[1]]);
                    }
                }
            }
            for py in 0..h {
                let yc = py as f64 + 0.5;
                let mut evs = Vec::new();
                for e in &edges {
                    if (e[1] <= yc && yc < e[3]) || (e[3] <= yc && yc < e[1]) {
                        let t = (yc - e[1]) / (e[3] - e[1]);
                        evs.push((e[0] + t * (e[2] - e[0]), if e[3] > e[1] { 1 } else { -1 }));
                    }
                }
                evs.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut wind = 0i32;
                let mut span = 0.0;
                let mut open = false;
                for (ex, dw) in evs {
                    wind += dw;
                    let inside = if evenodd { wind % 2 != 0 } else { wind != 0 };
                    if inside && !open {
                        span = ex;
                        open = true;
                    } else if !inside && open {
                        let px0 = ((span - 0.5).ceil() as i32).max(0);
                        let px1 = ((ex - 0.5).ceil() as i32).min(w);
                        for px in px0..px1 {
                            ref_set_pixel(&ref_buf, None, w, h, ga, px, py, rgba);
                        }
                        open = false;
                    }
                }
            }
            assert_eq!(snap(&fast), snap(&ref_buf));
        }
    }

    #[test]
    fn stamp_seg_matches_reference() {
        let (w, h) = (40, 32);
        let init = [15u8, 30, 45, 255];
        let clip: Vec<Cell<u8>> = (0..(w * h))
            .map(|i| Cell::new(if ((i / w) + (i % w)) % 2 == 0 { 1 } else { 0 }))
            .collect();

        let segs = [
            ([2.5, 4.0], [35.5, 4.0]),   // horizontal
            ([10.0, 2.0], [10.0, 28.0]), // vertical
            ([3.2, 5.7], [34.8, 26.3]),  // diagonal
            ([36.0, 27.0], [4.0, 3.0]),  // reverse diagonal
            ([-5.0, 12.0], [45.0, 18.0]),
        ];

        for rad in [1, 2, 5] {
            for (rgba, ga) in [([220, 40, 90, 255], 1.0), ([30, 180, 250, 160], 0.55)] {
                let style = BlendStyle::new(rgba, ga);
                for use_clip in [false, true] {
                    let cm = use_clip.then_some(clip.as_slice());
                    for &(p, q) in &segs {
                        let fast = mk_buf(w, h, init);
                        let ref_buf = mk_buf(w, h, init);
                        stamp_seg(&fast, cm, w, h, p, q, rad, &style);
                        ref_stamp_seg(&ref_buf, cm, w, h, ga, p, q, rad, rgba);
                        assert_eq!(
                            snap(&fast),
                            snap(&ref_buf),
                            "rad={rad} rgba={rgba:?} ga={ga} clip={use_clip} p={p:?} q={q:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn thin_translucent_stroke_blends_each_pixel_once() {
        let (w, h) = (32, 16);
        let init = [255u8, 255, 255, 255];
        let rgba = [0u8, 0, 0, 26]; // ~10% alpha (Chart.js gridline)
        let style = BlendStyle::new(rgba, 1.0);
        let expected_px = mk_buf(1, 1, init);
        ref_set_pixel(&expected_px, None, 1, 1, 1.0, 0, 0, rgba);
        let expected = snap(&expected_px);
        for (p, q) in [
            ([2.0, 8.0], [28.0, 8.0]),
            ([10.0, 2.0], [10.0, 14.0]),
            ([2.0, 2.0], [28.0, 14.0]),
        ] {
            let buf = mk_buf(w, h, init);
            stamp_seg(&buf, None, w, h, p, q, 1, &style);
            let mut blended = 0usize;
            for chunk in snap(&buf).as_chunks::<4>().0 {
                if *chunk != init {
                    assert_eq!(
                        chunk.as_slice(),
                        expected.as_slice(),
                        "pixel overdrawn on {p:?}->{q:?}"
                    );
                    blended += 1;
                }
            }
            assert!(blended > 20, "stroke must cover pixels on {p:?}->{q:?}");
        }
    }

    #[test]
    fn draw_image_and_glyph_tile_match_reference() {
        let (w, h) = (36, 28);
        let (sw, sh) = (12, 10);
        let mut src_mixed = Vec::with_capacity((sw * sh * 4) as usize);
        let mut src_opaque = Vec::with_capacity((sw * sh * 4) as usize);
        for y in 0..sh {
            for x in 0..sw {
                let a = match (x + y) % 4 {
                    0 => 0u8,
                    1 => 255,
                    2 => 128,
                    _ => 210,
                };
                for b in [
                    ((x * 21) % 256) as u8,
                    ((y * 25) % 256) as u8,
                    (((x + y) * 17) % 256) as u8,
                    a,
                ] {
                    src_mixed.push(Cell::new(b));
                }
                for b in [
                    ((x * 19 + 10) % 256) as u8,
                    ((y * 23 + 5) % 256) as u8,
                    ((x * 7 + y * 13) % 256) as u8,
                    255u8,
                ] {
                    src_opaque.push(Cell::new(b));
                }
            }
        }
        let clip: Vec<Cell<u8>> = (0..(w * h))
            .map(|i| Cell::new(if i % 5 != 0 { 1 } else { 0 }))
            .collect();

        // Test drawImage: 1:1 unscaled, 2.5x upscale (row reuse!), downscale, cropped, clipped & partial alpha
        for (src, name) in [(&src_mixed, "mixed"), (&src_opaque, "opaque")] {
            for (sx, sy, rw, rh, dx, dy, dw, dh, ga, use_clip) in [
                (0.0, 0.0, 12.0, 10.0, 4.0, 3.0, 12.0, 10.0, 1.0, false),
                (0.0, 0.0, 12.0, 10.0, 2.0, 1.0, 30.0, 25.0, 1.0, false),
                (2.0, 1.0, 8.0, 7.0, -3.0, -2.0, 20.0, 18.0, 0.65, false),
                (0.0, 0.0, 12.0, 10.0, 5.0, 4.0, 24.0, 20.0, 1.0, true),
                (0.0, 0.0, 12.0, 10.0, 1.0, 2.0, 6.0, 5.0, 0.8, true),
            ] {
                let fast = mk_buf(w, h, [33, 66, 99, 200]);
                let ref_buf = mk_buf(w, h, [33, 66, 99, 200]);
                let cm = use_clip.then_some(clip.as_slice());
                c2d_draw_image_blit(
                    &fast, cm, w, h, src, sw, sh, sx, sy, rw, rh, dx, dy, dw, dh, ga,
                );
                // Naive reference drawImage loop
                let fx = rw / dw;
                let fy = rh / dh;
                let x0 = js_round(dx) as i64;
                let y0 = js_round(dy) as i64;
                for py in 0..(dh.ceil() as i64) {
                    if (py as f64) >= dh {
                        break;
                    }
                    for px in 0..(dw.ceil() as i64) {
                        if (px as f64) >= dw {
                            break;
                        }
                        let src_x = (sx + (px as f64) * fx).floor() as i64;
                        let src_y = (sy + (py as f64) * fy).floor() as i64;
                        if src_x >= 0 && src_x < sw as i64 && src_y >= 0 && src_y < sh as i64 {
                            let si = ((src_y as usize) * (sw as usize) + (src_x as usize)) * 4;
                            ref_set_pixel(
                                &ref_buf,
                                cm,
                                w,
                                h,
                                ga,
                                (x0 + px) as i32,
                                (y0 + py) as i32,
                                [
                                    src[si].get(),
                                    src[si + 1].get(),
                                    src[si + 2].get(),
                                    src[si + 3].get(),
                                ],
                            );
                        }
                    }
                }
                assert_eq!(
                    snap(&fast),
                    snap(&ref_buf),
                    "drawImage {name} clip={use_clip} ga={ga}"
                );
            }
        }

        // Test glyph tile blit (unclipped & clipped, partially off-canvas, partial alpha)
        for (x0, y0, ga, use_clip) in [
            (4i64, 5i64, 1.0, false),
            (-3, -2, 0.7, false),
            (30, 22, 1.0, true),
            (6, 4, 0.45, true),
        ] {
            let fast = mk_buf(w, h, [50, 80, 110, 255]);
            let ref_buf = mk_buf(w, h, [50, 80, 110, 255]);
            let cm = use_clip.then_some(clip.as_slice());
            c2d_blit_rgba_tile(&fast, cm, w, h, &src_mixed, sw, sh, x0, y0, ga);
            for ty in 0..sh {
                for tx in 0..sw {
                    let si = ((ty * sw + tx) * 4) as usize;
                    if src_mixed[si + 3].get() != 0 {
                        ref_set_pixel(
                            &ref_buf,
                            cm,
                            w,
                            h,
                            ga,
                            (x0 + tx as i64) as i32,
                            (y0 + ty as i64) as i32,
                            [
                                src_mixed[si].get(),
                                src_mixed[si + 1].get(),
                                src_mixed[si + 2].get(),
                                src_mixed[si + 3].get(),
                            ],
                        );
                    }
                }
            }
            assert_eq!(
                snap(&fast),
                snap(&ref_buf),
                "tile x0={x0} y0={y0} ga={ga} clip={use_clip}"
            );
        }
    }
}
