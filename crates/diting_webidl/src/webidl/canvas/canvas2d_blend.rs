//! Zero-TLS translucent Canvas2D pixel blending (ARM64 NEON + portable SWAR
//! fixed-point source-over + inline `BlendLut` fallback), `BlendStyle`, compact
//! inline color string storage, per-table CSS color parse cache, and flat-stack
//! `save()`/`restore()`.

use std::cell::Cell;
use v8::Local;

use super::super::canvas_api::PRIV_C2D_ATTR;
use super::super::canvas_font::PRIV_C2D_FONT;
use super::super::canvas2d_draw::clone_line_dash_arr;
use super::super::canvas2d_fast_api::{get_istr, set_istr};
use super::super::canvas2d_raster::{
    C2D_PACKED_FIELD_COUNT, c2d_invalidate_font, js_round, with_c2d_native_mut,
};
use super::{pop_restore_native_style_snap, push_native_style_snap};
use crate::webidl::core::v8_util::{as_arr, priv_get, priv_get_obj, priv_set};

pub(crate) struct BlendLut {
    pub(crate) r: [u8; 256],
    pub(crate) g: [u8; 256],
    pub(crate) b: [u8; 256],
    pub(crate) a: [u8; 256],
}

pub(crate) struct CachedBlendLut {
    rgba: [u8; 4],
    ga_bits: u64,
    pub(crate) fast255: Option<FastBlend255>,
    pub(crate) lut: BlendLut,
}

/// Borrowed view of a precomputed source-over blend style (16 bytes, `Copy`).
#[derive(Clone, Copy)]
pub(crate) enum BlendStyleRef<'a> {
    Transparent,
    Opaque([u8; 4]),
    Lut(&'a BlendLut),
}

#[allow(clippy::large_enum_variant)] // Stack-allocated once per draw call to avoid per-draw heap allocation.
enum BlendMode {
    Transparent,
    Opaque([u8; 4]),
    Lut(BlendLut),
}

/// Precomputed per-draw-call source-over blend style.
///
/// Built once per Canvas 2D draw call so spans and pixels skip per-pixel `f64`
/// divisions and `js_round` calls while staying byte-for-byte identical to
/// `c2d_set_pixel`.
pub(crate) struct BlendStyle(BlendMode);

fn compute_blend_lut(rgba: [u8; 4], global_alpha: f64) -> BlendLut {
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
    BlendLut { r, g, b, a }
}

#[inline]
pub(crate) fn resolve_cached_blend_entry(
    cache: &mut Option<Box<CachedBlendLut>>,
    rgba: [u8; 4],
    global_alpha: f64,
) -> &CachedBlendLut {
    let ga_bits = global_alpha.to_bits();
    let hit = cache
        .as_ref()
        .is_some_and(|c| c.rgba == rgba && c.ga_bits == ga_bits);
    if !hit {
        let lut = compute_blend_lut(rgba, global_alpha);
        let fast255 = FastBlend255::try_from_lut(rgba, global_alpha, &lut);
        if let Some(slot) = cache.as_mut() {
            slot.rgba = rgba;
            slot.ga_bits = ga_bits;
            slot.fast255 = fast255;
            slot.lut = lut;
        } else {
            *cache = Some(Box::new(CachedBlendLut {
                rgba,
                ga_bits,
                fast255,
                lut,
            }));
        }
    }
    cache.as_ref().unwrap()
}

/// Resolve a cached [`BlendStyleRef`] for `(rgba, global_alpha)`, rebuilding the
/// 1 KB alpha-blending LUT only when color or alpha actually changes.
#[inline]
pub(crate) fn resolve_cached_blend<'a>(
    cache: &'a mut Option<Box<CachedBlendLut>>,
    rgba: [u8; 4],
    global_alpha: f64,
) -> BlendStyleRef<'a> {
    if rgba[3] == 0 || global_alpha <= 0.0 {
        return BlendStyleRef::Transparent;
    }
    if rgba[3] == 255 && global_alpha >= 1.0 {
        return BlendStyleRef::Opaque(rgba);
    }
    BlendStyleRef::Lut(&resolve_cached_blend_entry(cache, rgba, global_alpha).lut)
}

#[inline]
pub(crate) fn fill_opaque_slice(slice: &[Cell<u8>], rgba: [u8; 4]) {
    let [r, g, b, a] = rgba;
    if r == g && g == b && b == a {
        // SAFETY: `slice` is a `&[Cell<u8>]` on the single-threaded V8 isolate;
        // `Cell<u8>` has identical layout to `u8`.
        unsafe {
            std::ptr::write_bytes(slice.as_ptr() as *mut u8, r, slice.len());
        }
    } else if (slice.as_ptr() as usize) & 3 == 0 {
        let px32 = u32::from_ne_bytes(rgba);
        let n_pixels = slice.len() / 4;
        // SAFETY: `slice` is 4-byte aligned with `n_pixels * 4 <= slice.len()`,
        // and writing via `Cell<u32>` preserves interior-mutability aliasing rules.
        let cells32 =
            unsafe { std::slice::from_raw_parts(slice.as_ptr().cast::<Cell<u32>>(), n_pixels) };
        for px in cells32 {
            px.set(px32);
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

impl<'a> BlendStyleRef<'a> {
    #[inline]
    pub(crate) fn is_transparent(self) -> bool {
        matches!(self, Self::Transparent)
    }

    #[inline]
    pub(crate) fn fill_slice_unchecked(self, slice: &[Cell<u8>]) {
        match self {
            Self::Transparent => {}
            Self::Opaque(rgba) => fill_opaque_slice(slice, rgba),
            Self::Lut(BlendLut { r, g, b, a }) => {
                for px in slice.as_chunks::<4>().0 {
                    px[0].set(r[px[0].get() as usize]);
                    px[1].set(g[px[1].get() as usize]);
                    px[2].set(b[px[2].get() as usize]);
                    px[3].set(a[px[3].get() as usize]);
                }
            }
        }
    }

    #[inline]
    pub(crate) fn fill_span_unclipped(
        self,
        buf: &[Cell<u8>],
        w: i32,
        h: i32,
        py: i32,
        px0: i32,
        px1: i32,
    ) -> bool {
        if w <= 0 || h <= 0 || py < 0 || py >= h || self.is_transparent() {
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
        self.fill_slice_unchecked(&buf[start..start + n_bytes]);
        true
    }

    #[inline]
    pub(crate) fn set_pixel_mask(
        self,
        buf: &[Cell<u8>],
        mask: &[u8],
        w: i32,
        h: i32,
        x: i32,
        y: i32,
    ) {
        if x < 0 || x >= w || y < 0 || y >= h {
            return;
        }
        let pix = (y as usize) * (w as usize) + (x as usize);
        if pix >= mask.len() || mask[pix] == 0 {
            return;
        }
        let idx = pix * 4;
        if idx + 3 >= buf.len() {
            return;
        }
        match self {
            Self::Transparent => {}
            Self::Opaque([r, g, b, a]) => {
                buf[idx].set(r);
                buf[idx + 1].set(g);
                buf[idx + 2].set(b);
                buf[idx + 3].set(a);
            }
            Self::Lut(BlendLut { r, g, b, a }) => {
                buf[idx].set(r[buf[idx].get() as usize]);
                buf[idx + 1].set(g[buf[idx + 1].get() as usize]);
                buf[idx + 2].set(b[buf[idx + 2].get() as usize]);
                buf[idx + 3].set(a[buf[idx + 3].get() as usize]);
            }
        }
    }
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
        Self(BlendMode::Lut(compute_blend_lut(rgba, global_alpha)))
    }

    #[inline]
    pub(crate) fn as_ref(&self) -> BlendStyleRef<'_> {
        match &self.0 {
            BlendMode::Transparent => BlendStyleRef::Transparent,
            BlendMode::Opaque(rgba) => BlendStyleRef::Opaque(*rgba),
            BlendMode::Lut(lut) => BlendStyleRef::Lut(lut),
        }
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
        self.as_ref().fill_span_unclipped(buf, w, h, py, px0, px1)
    }

    #[inline]
    pub(crate) fn set_pixel_mask(
        &self,
        buf: &[Cell<u8>],
        mask: &[u8],
        w: i32,
        h: i32,
        x: i32,
        y: i32,
    ) {
        self.as_ref().set_pixel_mask(buf, mask, w, h, x, y);
    }
}

/// Exact 8-bit fixed-point source-over blend parameters for effective alpha
/// `a in 1..=254` (`inv = 255 - a`).
///
/// For all `s, d in 0..=255` and `a in 1..=254`:
/// `t1 = s * a + d * (255 - a) + 128` (`<= 65153`),
/// `out = (t1 + (t1 >> 8)) >> 8` (`t1 + (t1 >> 8) <= 65407`, zero `u16` overflow),
/// which is bit-for-bit identical to `js_round((s * a + d * (255 - a)) / 255.0)`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FastBlend255 {
    pub(crate) sb1_x2: [u16; 8],
    pub(crate) inv: u8,
    sb1_02: u32,
    sb1_13: u32,
}

impl FastBlend255 {
    #[inline(always)]
    pub(crate) fn from_rgba_alpha(rgba: [u8; 4], a_eff: u8) -> Self {
        let a = u16::from(a_eff);
        let inv = 255u8 - a_eff;
        let s0 = u16::from(rgba[0]) * a + 128;
        let s1 = u16::from(rgba[1]) * a + 128;
        let s2 = u16::from(rgba[2]) * a + 128;
        let s3 = u16::from(rgba[3]) * a + 128;
        let sb1_x2 = [s0, s1, s2, s3, s0, s1, s2, s3];
        // Pack channels according to native endianness of `u32::from_ne_bytes(rgba)`
        // so `blend_u32_swar` is endian-independent.
        let px_ne = u32::from_ne_bytes(rgba);
        let a32 = u32::from(a_eff);
        let c0 = (px_ne & 0xFF) * a32 + 128;
        let c1 = ((px_ne >> 8) & 0xFF) * a32 + 128;
        let c2 = ((px_ne >> 16) & 0xFF) * a32 + 128;
        let c3 = ((px_ne >> 24) & 0xFF) * a32 + 128;
        Self {
            sb1_x2,
            inv,
            sb1_02: c0 | (c2 << 16),
            sb1_13: c1 | (c3 << 16),
        }
    }

    /// Exact constructor for `global_alpha >= 1.0` and `1 <= rgba[3] <= 254`.
    #[inline(always)]
    pub(crate) fn from_rgba_opaque_ga(rgba: [u8; 4]) -> Self {
        Self::from_rgba_alpha(rgba, rgba[3])
    }

    /// Check whether a precomputed `BlendLut` (for `global_alpha < 1.0`) is
    /// bit-for-bit identical to `FastBlend255` across all 256 values of every channel.
    pub(crate) fn try_from_lut(rgba: [u8; 4], global_alpha: f64, lut: &BlendLut) -> Option<Self> {
        let alpha = if rgba[3] == 255 {
            global_alpha
        } else {
            (f64::from(rgba[3]) / 255.0) * global_alpha
        };
        let a_eff = (alpha * 255.0).round() as i32;
        if !(1..=254).contains(&a_eff) {
            return None;
        }
        let fb = Self::from_rgba_alpha(rgba, a_eff as u8);
        let inv = u32::from(fb.inv);
        let chans: [&[u8; 256]; 4] = [&lut.r, &lut.g, &lut.b, &lut.a];
        for (c, table) in chans.into_iter().enumerate() {
            let sb = u32::from(fb.sb1_x2[c]);
            for (d, &want) in table.iter().enumerate() {
                let t1 = sb + (d as u32) * inv;
                let got = ((t1 + (t1 >> 8)) >> 8) as u8;
                if got != want {
                    return None;
                }
            }
        }
        Some(fb)
    }

    /// Branchless fixed-point SWAR blend of one packed RGBA `u32` pixel.
    #[inline(always)]
    pub(crate) fn blend_u32_swar(&self, p: u32) -> u32 {
        let c02 = p & 0x00FF_00FF;
        let c13 = (p >> 8) & 0x00FF_00FF;
        let inv = u32::from(self.inv);
        let t02 = self.sb1_02.wrapping_add(c02.wrapping_mul(inv));
        let t13 = self.sb1_13.wrapping_add(c13.wrapping_mul(inv));
        let o02 = (t02.wrapping_add((t02 >> 8) & 0x00FF_00FF) >> 8) & 0x00FF_00FF;
        let o13 = t13.wrapping_add((t13 >> 8) & 0x00FF_00FF) & 0xFF00_FF00;
        o02 | o13
    }
}

/// Blend an aligned horizontal RGBA span `[px0..px1)` in `store` at byte offset
/// `row` using ARM64 NEON (4 pixels/iter + 2-pixel tail + 1-pixel SWAR tail) or
/// portable SWAR fallback.
#[inline(always)]
pub(crate) fn blend_cells32_fast255(
    store: &[Cell<u8>],
    row: usize,
    px0: i32,
    px1: i32,
    b: &FastBlend255,
) {
    let n = (px1 - px0) as usize;
    if n == 0 {
        return;
    }
    let s = row + (px0 as usize) * 4;
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: Caller verified 4-byte alignment and `s + n * 4 <= store.len()`.
        // Single-threaded V8 isolate preserves `Cell<u8>` interior-mutability rules.
        unsafe {
            blend_span_fast255_neon((store.as_ptr() as *mut u8).add(s), n, b);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        // SAFETY: Caller verified 4-byte alignment and `s + n * 4 <= store.len()`.
        let cells32 =
            unsafe { std::slice::from_raw_parts(store.as_ptr().add(s).cast::<Cell<u32>>(), n) };
        for c in cells32 {
            c.set(b.blend_u32_swar(c.get()));
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn blend_span_fast255_neon(mut ptr: *mut u8, mut rem: usize, b: &FastBlend255) {
    use std::arch::aarch64::*;
    let sb1 = unsafe { vld1q_u16(b.sb1_x2.as_ptr()) };
    let inv8 = unsafe { vdup_n_u8(b.inv) };

    while rem >= 4 {
        unsafe {
            let d = vld1q_u8(ptr);
            let inv16 = vcombine_u8(inv8, inv8);
            let t_lo = vmlal_u8(sb1, vget_low_u8(d), inv8);
            let t_hi = vmlal_high_u8(sb1, d, inv16);
            let o_lo = vshrn_n_u16(vsraq_n_u16(t_lo, t_lo, 8), 8);
            let out = vshrn_high_n_u16(o_lo, vsraq_n_u16(t_hi, t_hi, 8), 8);
            vst1q_u8(ptr, out);
            ptr = ptr.add(16);
        }
        rem -= 4;
    }
    if rem >= 2 {
        unsafe {
            let d = vld1_u8(ptr);
            let t = vmlal_u8(sb1, d, inv8);
            let o = vshrn_n_u16(vsraq_n_u16(t, t, 8), 8);
            vst1_u8(ptr, o);
            ptr = ptr.add(8);
        }
        rem -= 2;
    }
    if rem != 0 {
        let cell = ptr.cast::<Cell<u32>>();
        unsafe {
            (*cell).set(b.blend_u32_swar((*cell).get()));
        }
    }
}

/// Zero-LUT aligned translucent `fillRect` using `FastBlend255` (NEON / SWAR).
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_rect_aligned_fast255(
    store: &[Cell<u8>],
    w: i32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    rgba: [u8; 4],
) -> bool {
    if x0 >= x1 || y0 >= y1 {
        return false;
    }
    let fb = FastBlend255::from_rgba_opaque_ga(rgba);
    let stride = (w as usize).saturating_mul(4);
    let mut row = (y0 as usize) * stride;
    for _ in y0..y1 {
        blend_cells32_fast255(store, row, x0, x1, &fb);
        row += stride;
    }
    true
}

/// Zero-TLS aligned 32-bit span blend using the 1 KB `BlendLut` cached directly
/// on `NativeC2dState` (fallback for fractional `globalAlpha` values that do not
/// match an exact 8-bit `/255` step).
#[inline(always)]
pub(crate) fn blend_cells32_blend_lut(
    store: &[Cell<u8>],
    row: usize,
    px0: i32,
    px1: i32,
    lut: &BlendLut,
) {
    let n = (px1 - px0) as usize;
    if n == 0 {
        return;
    }
    let s = row + (px0 as usize) * 4;
    // SAFETY: Caller verified 4-byte alignment and `s + n * 4 <= store.len()`.
    let cells32 =
        unsafe { std::slice::from_raw_parts(store.as_ptr().add(s).cast::<Cell<u32>>(), n) };
    #[inline(always)]
    fn blend_one(lut: &BlendLut, p: u32) -> u32 {
        let [pr, pg, pb, pa] = p.to_ne_bytes();
        u32::from_ne_bytes([
            lut.r[pr as usize],
            lut.g[pg as usize],
            lut.b[pb as usize],
            lut.a[pa as usize],
        ])
    }
    let mut prev_p = cells32[0].get();
    let mut prev_out = blend_one(lut, prev_p);
    cells32[0].set(prev_out);
    for c in &cells32[1..] {
        let p = c.get();
        if p != prev_p {
            prev_p = p;
            prev_out = blend_one(lut, p);
        }
        c.set(prev_out);
    }
}

/// Compact inline CSS color string avoiding heap allocations for standard
/// `#rrggbb` / `rgba(255, 99, 132, 0.5)` strings (`<= 40` bytes) across
/// `fillStyle`/`strokeStyle` updates and `save()`/`restore()` snapshots.
#[derive(Clone, Debug)]
pub(crate) enum ColorStr {
    Inline { len: u8, buf: [u8; 40] },
    Heap(String),
}

impl ColorStr {
    #[inline]
    pub(crate) fn from_str(s: &str) -> Self {
        let b = s.as_bytes();
        if b.len() <= 40 {
            let mut buf = [0u8; 40];
            buf[..b.len()].copy_from_slice(b);
            Self::Inline {
                len: b.len() as u8,
                buf,
            }
        } else {
            Self::Heap(s.to_string())
        }
    }

    #[inline(always)]
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Inline { len, buf } => {
                // SAFETY: `Inline` is only ever constructed from valid `&str` bytes.
                unsafe { std::str::from_utf8_unchecked(&buf[..usize::from(*len)]) }
            }
            Self::Heap(s) => s.as_str(),
        }
    }

    #[inline]
    pub(crate) fn set_str(&mut self, s: &str) {
        let b = s.as_bytes();
        if b.len() <= 40 {
            match self {
                Self::Inline { len, buf } => {
                    buf[..b.len()].copy_from_slice(b);
                    *len = b.len() as u8;
                }
                Self::Heap(_) => {
                    *self = Self::from_str(s);
                }
            }
        } else if let Self::Heap(h) = self {
            h.clear();
            h.push_str(s);
        } else {
            *self = Self::Heap(s.to_string());
        }
    }
}

#[derive(Clone, Copy)]
struct ColorCacheSlot {
    len: u8,
    buf: [u8; 40],
    rgba: [u8; 4],
}

impl ColorCacheSlot {
    const EMPTY: Self = Self {
        len: 0,
        buf: [0; 40],
        rgba: [0; 4],
    };
}

/// Zero-closure, fully-inlined horizontal RGBA span painter monomorphized into
/// analytic circle fill/stroke row loops so NEON constants stay live in
/// registers across the entire circle without per-span call or spill overhead.
pub(super) trait CircleSpanPainter {
    /// Paint `n >= 1` contiguous RGBA pixels starting at 4-byte-aligned `ptr`.
    ///
    /// # Safety
    /// Caller guarantees `n >= 1`, `ptr` is 4-byte aligned, and `[ptr..ptr + n * 4)`
    /// lies inside a live single-threaded `Cell<u8>` canvas backing store.
    unsafe fn paint_span(&self, ptr: *mut u8, n: usize);
}

pub(super) struct OpaqueSpanPainter {
    px32: u32,
    px64: u64,
    #[cfg(target_arch = "aarch64")]
    v: std::arch::aarch64::uint8x16_t,
}

impl OpaqueSpanPainter {
    #[inline(always)]
    pub(super) fn new(rgba: [u8; 4]) -> Self {
        let px32 = u32::from_ne_bytes(rgba);
        let px64 = u64::from(px32) | (u64::from(px32) << 32);
        Self {
            px32,
            px64,
            #[cfg(target_arch = "aarch64")]
            v: unsafe {
                std::arch::aarch64::vreinterpretq_u8_u32(std::arch::aarch64::vdupq_n_u32(px32))
            },
        }
    }
}

impl CircleSpanPainter for OpaqueSpanPainter {
    #[inline(always)]
    unsafe fn paint_span(&self, mut ptr: *mut u8, n: usize) {
        if n == 1 {
            unsafe { ptr.cast::<u32>().write_unaligned(self.px32) };
            return;
        }
        if n <= 3 {
            unsafe {
                ptr.cast::<u64>().write_unaligned(self.px64);
                if n == 3 {
                    ptr.add(8).cast::<u32>().write_unaligned(self.px32);
                }
            }
            return;
        }
        if n == 4 {
            #[cfg(target_arch = "aarch64")]
            unsafe {
                std::arch::aarch64::vst1q_u8(ptr, self.v);
            }
            #[cfg(not(target_arch = "aarch64"))]
            unsafe {
                ptr.cast::<u64>().write_unaligned(self.px64);
                ptr.add(8).cast::<u64>().write_unaligned(self.px64);
            }
            return;
        }
        #[cfg(target_arch = "aarch64")]
        unsafe {
            use std::arch::aarch64::vst1q_u8;
            let v = self.v;
            let end = ptr.add(n * 4);
            let mut rem = n;
            while rem >= 8 {
                vst1q_u8(ptr, v);
                vst1q_u8(ptr.add(16), v);
                ptr = ptr.add(32);
                rem -= 8;
            }
            if rem >= 4 {
                vst1q_u8(ptr, v);
                rem -= 4;
            }
            if rem != 0 {
                vst1q_u8(end.sub(16), v);
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        unsafe {
            let px64 = self.px64;
            let end = ptr.add(n * 4);
            let mut rem = n;
            while rem >= 4 {
                ptr.cast::<u64>().write_unaligned(px64);
                ptr.add(8).cast::<u64>().write_unaligned(px64);
                ptr = ptr.add(16);
                rem -= 4;
            }
            if rem >= 2 {
                ptr.cast::<u64>().write_unaligned(px64);
                rem -= 2;
            }
            if rem != 0 {
                end.sub(8).cast::<u64>().write_unaligned(px64);
            }
        }
    }
}

/// By-value hoisted `FastBlend255` NEON/SWAR span painter: keeps both scalar
/// SWAR constants (for 1px caps/rings) and ARM64 NEON vectors (`sb1`, `inv16`)
/// directly in registers across every row of a circle with zero indirection.
pub(super) struct FastBlend255SpanPainter {
    sb1_02: u32,
    sb1_13: u32,
    inv32: u32,
    #[cfg(target_arch = "aarch64")]
    sb1: std::arch::aarch64::uint16x8_t,
    #[cfg(target_arch = "aarch64")]
    inv16: std::arch::aarch64::uint8x16_t,
}

impl FastBlend255SpanPainter {
    #[inline(always)]
    pub(super) fn from_fb(fb: &FastBlend255) -> Self {
        Self {
            sb1_02: fb.sb1_02,
            sb1_13: fb.sb1_13,
            inv32: u32::from(fb.inv),
            #[cfg(target_arch = "aarch64")]
            sb1: unsafe { std::arch::aarch64::vld1q_u16(fb.sb1_x2.as_ptr()) },
            #[cfg(target_arch = "aarch64")]
            inv16: unsafe { std::arch::aarch64::vdupq_n_u8(fb.inv) },
        }
    }

    #[inline(always)]
    pub(super) fn from_rgba_opaque_ga(rgba: [u8; 4]) -> Self {
        Self::from_fb(&FastBlend255::from_rgba_opaque_ga(rgba))
    }

    #[inline(always)]
    fn blend1_swar(&self, p: u32) -> u32 {
        let c02 = p & 0x00FF_00FF;
        let c13 = (p >> 8) & 0x00FF_00FF;
        let t02 = self.sb1_02.wrapping_add(c02.wrapping_mul(self.inv32));
        let t13 = self.sb1_13.wrapping_add(c13.wrapping_mul(self.inv32));
        let o02 = (t02.wrapping_add((t02 >> 8) & 0x00FF_00FF) >> 8) & 0x00FF_00FF;
        let o13 = t13.wrapping_add((t13 >> 8) & 0x00FF_00FF) & 0xFF00_FF00;
        o02 | o13
    }

    #[cfg(target_arch = "aarch64")]
    #[inline(always)]
    unsafe fn blend2(&self, ptr: *mut u8) {
        use std::arch::aarch64::*;
        unsafe {
            let t = vmlal_u8(self.sb1, vld1_u8(ptr), vget_low_u8(self.inv16));
            vst1_u8(ptr, vshrn_n_u16(vsraq_n_u16(t, t, 8), 8));
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[inline(always)]
    unsafe fn blend4(&self, ptr: *mut u8) {
        use std::arch::aarch64::*;
        unsafe {
            let d = vld1q_u8(ptr);
            let tl = vmlal_u8(self.sb1, vget_low_u8(d), vget_low_u8(self.inv16));
            let th = vmlal_high_u8(self.sb1, d, self.inv16);
            let ol = vshrn_n_u16(vsraq_n_u16(tl, tl, 8), 8);
            let out = vshrn_high_n_u16(ol, vsraq_n_u16(th, th, 8), 8);
            vst1q_u8(ptr, out);
        }
    }
}

impl CircleSpanPainter for FastBlend255SpanPainter {
    #[inline(always)]
    unsafe fn paint_span(&self, ptr: *mut u8, n: usize) {
        if n == 1 {
            let cell = ptr.cast::<Cell<u32>>();
            unsafe { (*cell).set(self.blend1_swar((*cell).get())) };
            return;
        }
        #[cfg(target_arch = "aarch64")]
        unsafe {
            match n {
                2 => {
                    self.blend2(ptr);
                    return;
                }
                3 => {
                    self.blend2(ptr);
                    let cell = ptr.add(8).cast::<Cell<u32>>();
                    (*cell).set(self.blend1_swar((*cell).get()));
                    return;
                }
                4 => {
                    self.blend4(ptr);
                    return;
                }
                _ => {}
            }
            let mut ptr = ptr;
            let mut rem = n;
            while rem >= 8 {
                self.blend4(ptr);
                self.blend4(ptr.add(16));
                ptr = ptr.add(32);
                rem -= 8;
            }
            if rem >= 4 {
                self.blend4(ptr);
                ptr = ptr.add(16);
                rem -= 4;
            }
            if rem >= 2 {
                self.blend2(ptr);
                ptr = ptr.add(8);
                rem -= 2;
            }
            if rem != 0 {
                let cell = ptr.cast::<Cell<u32>>();
                (*cell).set(self.blend1_swar((*cell).get()));
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        unsafe {
            let cells32 = std::slice::from_raw_parts(ptr.cast::<Cell<u32>>(), n);
            for c in cells32 {
                c.set(self.blend1_swar(c.get()));
            }
        }
    }
}

pub(super) struct BlendLutSpanPainter<'a>(pub(super) &'a BlendLut);

impl CircleSpanPainter for BlendLutSpanPainter<'_> {
    #[inline(always)]
    unsafe fn paint_span(&self, ptr: *mut u8, n: usize) {
        let lut = self.0;
        let cells32 = unsafe { std::slice::from_raw_parts(ptr.cast::<Cell<u32>>(), n) };
        #[inline(always)]
        fn blend_one(lut: &BlendLut, p: u32) -> u32 {
            let [pr, pg, pb, pa] = p.to_ne_bytes();
            u32::from_ne_bytes([
                lut.r[pr as usize],
                lut.g[pg as usize],
                lut.b[pb as usize],
                lut.a[pa as usize],
            ])
        }
        let mut prev_p = cells32[0].get();
        let mut prev_out = blend_one(lut, prev_p);
        cells32[0].set(prev_out);
        for c in &cells32[1..] {
            let p = c.get();
            if p != prev_p {
                prev_p = p;
                prev_out = blend_one(lut, p);
            }
            c.set(prev_out);
        }
    }
}

/// 64-slot direct-mapped CSS color parse cache embedded directly inside
/// `C2dNativeTable` so hot style setters never touch a second `thread_local!`
/// and multi-series Chart.js palettes stay collision-free.
pub(crate) struct ColorParseCache {
    slots: [ColorCacheSlot; 64],
}

impl Default for ColorParseCache {
    fn default() -> Self {
        Self {
            slots: [ColorCacheSlot::EMPTY; 64],
        }
    }
}

impl ColorParseCache {
    #[inline]
    pub(crate) fn parse(&mut self, raw: &str) -> [u8; 4] {
        let bytes = raw.as_bytes();
        let len = bytes.len();
        if len == 0 || len > 40 {
            return super::super::canvas2d_elem::parse_css_color(raw);
        }
        let mut h = 0x811c_9dc5u32;
        for &b in bytes {
            h ^= u32::from(b);
            h = h.wrapping_mul(0x0100_0193);
        }
        let slot = &mut self.slots[(h as usize) & 63];
        if slot.len as usize == len && &slot.buf[..len] == bytes {
            return slot.rgba;
        }
        let rgba = super::super::canvas2d_elem::parse_css_color(raw);
        slot.len = len as u8;
        slot.buf[..len].copy_from_slice(bytes);
        slot.rgba = rgba;
        rgba
    }
}

const SAVE_PROP_BYTES: [&[u8]; 9] = [
    b"fillStyle",
    b"strokeStyle",
    b"globalAlpha",
    b"globalCompositeOperation",
    b"lineWidth",
    b"textAlign",
    b"textBaseline",
    b"lineCap",
    b"lineJoin",
];

/// Zero-`CallbackScope` pure-Rust `save()` fast path when `fillStyle`/`strokeStyle`
/// are plain strings (not CanvasGradient/CanvasPattern) and no slow `STATE_ATTRS`
/// (`attr_ver == 0`) have been mutated.
#[inline]
pub(crate) fn try_fast_save_native(c2d_id: u64) -> bool {
    with_c2d_native_mut(c2d_id, |ns| {
        if ns.fill_is_obj || ns.stroke_is_obj || ns.attr_ver != 0 {
            return false;
        }
        ns.mat_stack.push(ns.mat);
        ns.clip_stack.push(ns.clip.clone());
        ns.attr_ver_stack.push(0);
        ns.has_line_dash_stack.push(ns.has_line_dash);
        ns.font_stack.push(ns.font.clone());
        ns.cold_attrs_stack.push(ns.cold_attrs.clone());
        let depth = ns.mat_stack.len();
        push_native_style_snap(ns, depth);
        true
    })
    .unwrap_or(false)
}

/// Zero-`CallbackScope` pure-Rust `restore()` fast path when the saved state has
/// no object paint styles and no legacy V8 `STATE_ATTRS` changes (`attr_ver == saved_ver == 0`).
/// Returns `Some((fill_changed, stroke_changed))` if handled natively (including empty stack),
/// or `None` when the full V8 path (`c2d_restore_impl`) is required.
#[inline]
pub(crate) fn try_fast_restore_native(c2d_id: u64) -> Option<(bool, bool)> {
    with_c2d_native_mut(c2d_id, |ns| {
        let expected_depth = ns.mat_stack.len();
        if expected_depth == 0 {
            return Some((false, false));
        }
        let saved_ver = *ns.attr_ver_stack.last()?;
        if saved_ver != 0 || saved_ver != ns.attr_ver {
            return None;
        }
        let ss = ns
            .style_stack
            .last()
            .filter(|e| e.depth == expected_depth)?;
        if ss.fill_is_obj || ss.stroke_is_obj {
            return None;
        }
        if let Some(saved_m) = ns.mat_stack.pop() {
            ns.mat = saved_m;
        }
        if let Some(saved_clip) = ns.clip_stack.pop() {
            ns.clip = saved_clip;
        }
        if let Some(saved_dash) = ns.has_line_dash_stack.pop() {
            ns.has_line_dash = saved_dash;
        }
        let _ = ns.attr_ver_stack.pop();
        if let Some(saved_font) = ns.font_stack.pop() {
            ns.font = saved_font;
        }
        if let Some(saved_cold) = ns.cold_attrs_stack.pop() {
            ns.cold_attrs = saved_cold;
        }
        let (_, _, fill_ch, stroke_ch) =
            pop_restore_native_style_snap(ns, expected_depth).unwrap_or((false, false, true, true));
        Some((fill_ch, stroke_ch))
    })
    .flatten()
}

#[inline]
fn c2d_stack_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    if this.internal_field_count() == C2D_PACKED_FIELD_COUNT
        && let Some(raw) = this.get_internal_field(scope, 5)
        && let Ok(val) = Local::<v8::Value>::try_from(raw)
        && let Ok(arr) = Local::<v8::Array>::try_from(val)
    {
        return Some(arr);
    }
    get_istr(scope, st, b"stack").and_then(as_arr)
}

pub(crate) fn c2d_save_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    c2d_id: u64,
) {
    let Some(stack) = c2d_stack_arr(scope, this, st) else {
        return;
    };
    let native_info = with_c2d_native_mut(c2d_id, |ns| {
        ns.mat_stack.push(ns.mat);
        ns.clip_stack.push(ns.clip.clone());
        ns.attr_ver_stack.push(ns.attr_ver);
        ns.has_line_dash_stack.push(ns.has_line_dash);
        ns.font_stack.push(ns.font.clone());
        ns.cold_attrs_stack.push(ns.cold_attrs.clone());
        let depth = ns.mat_stack.len();
        push_native_style_snap(ns, depth);
        (
            depth,
            ns.attr_ver,
            ns.cached_attr_snap_ver,
            ns.fill_is_obj,
            ns.stroke_is_obj,
        )
    });
    if let Some((depth, attr_ver, cached_ver, fill_is_obj, stroke_is_obj)) = native_info {
        // Flat stride-4 stack slots (`[fill_obj, stroke_obj, _unused, attr_snap]`):
        // font is saved/restored natively via `ns.font_stack` (O(1) `Rc::clone`).
        let base = ((depth - 1) * 4) as u32;
        if fill_is_obj && let Some(v) = get_istr(scope, this, b"fillStyle") {
            stack.set_index(scope, base, v);
        }
        if stroke_is_obj && let Some(v) = get_istr(scope, this, b"strokeStyle") {
            stack.set_index(scope, base + 1, v);
        }
        if attr_ver != 0 {
            let attr_v: Local<v8::Value> = if attr_ver == cached_ver
                && let Some(cached) = get_istr(scope, st, b"attrSnap")
            {
                cached
            } else if let Some(attr_st) = {
                let holder = super::super::canvas_api::c2d_slot_holder(scope, this);
                priv_get_obj(scope, holder, PRIV_C2D_ATTR)
            } {
                let n_attrs = super::super::canvas_api::STATE_ATTRS.len();
                let attr_arr = v8::Array::new(scope, (n_attrs + 1) as i32);
                for (i, &attr) in super::super::canvas_api::STATE_ATTRS.iter().enumerate() {
                    if let Some(v) = get_istr(scope, attr_st, attr.as_bytes()) {
                        attr_arr.set_index(scope, i as u32, v);
                    }
                }
                if let Some(ld) = get_istr(scope, attr_st, b"lineDash").and_then(as_arr) {
                    let copy_ld = clone_line_dash_arr(scope, ld);
                    attr_arr.set_index(scope, n_attrs as u32, copy_ld.into());
                }
                let av: Local<v8::Value> = attr_arr.into();
                set_istr(scope, st, b"attrSnap", av);
                let _ = with_c2d_native_mut(c2d_id, |ns| ns.cached_attr_snap_ver = attr_ver);
                av
            } else {
                let null_v: Local<v8::Value> = v8::null(scope).into();
                set_istr(scope, st, b"attrSnap", null_v);
                let _ = with_c2d_native_mut(c2d_id, |ns| ns.cached_attr_snap_ver = attr_ver);
                null_v
            };
            stack.set_index(scope, base + 3, attr_v);
        }
        return;
    }
    let snap = v8::Array::new(scope, 11);
    for (i, prop) in SAVE_PROP_BYTES.iter().enumerate() {
        if let Some(v) = get_istr(scope, this, prop) {
            snap.set_index(scope, i as u32, v);
        }
    }
    let fs = priv_get(scope, this, PRIV_C2D_FONT).unwrap_or_else(|| v8::null(scope).into());
    snap.set_index(scope, 9, fs);
    let attr_v: Local<v8::Value> = if let Some(attr_st) = {
        let holder = super::super::canvas_api::c2d_slot_holder(scope, this);
        priv_get_obj(scope, holder, PRIV_C2D_ATTR)
    } {
        let n_attrs = super::super::canvas_api::STATE_ATTRS.len();
        let attr_arr = v8::Array::new(scope, (n_attrs + 1) as i32);
        for (i, &attr) in super::super::canvas_api::STATE_ATTRS.iter().enumerate() {
            if let Some(v) = get_istr(scope, attr_st, attr.as_bytes()) {
                attr_arr.set_index(scope, i as u32, v);
            }
        }
        if let Some(ld) = get_istr(scope, attr_st, b"lineDash").and_then(as_arr) {
            let copy_ld = clone_line_dash_arr(scope, ld);
            attr_arr.set_index(scope, n_attrs as u32, copy_ld.into());
        }
        attr_arr.into()
    } else {
        v8::null(scope).into()
    };
    snap.set_index(scope, 10, attr_v);
    let l = stack.length();
    stack.set_index(scope, l, snap.into());
}

pub(crate) fn c2d_restore_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    c2d_id: u64,
) {
    let native_pop = with_c2d_native_mut(c2d_id, |ns| {
        let expected_depth = ns.mat_stack.len();
        if expected_depth == 0 {
            return None;
        }
        if let Some(saved_m) = ns.mat_stack.pop() {
            ns.mat = saved_m;
        }
        if let Some(saved_clip) = ns.clip_stack.pop() {
            ns.clip = saved_clip;
        }
        if let Some(saved_dash) = ns.has_line_dash_stack.pop() {
            ns.has_line_dash = saved_dash;
        }
        if let Some(saved_font) = ns.font_stack.pop() {
            ns.font = saved_font;
        }
        if let Some(saved_cold) = ns.cold_attrs_stack.pop() {
            ns.cold_attrs = saved_cold;
        }
        let saved_ver = ns.attr_ver_stack.pop();
        let attrs_ok = saved_ver.is_some_and(|v| v == ns.attr_ver);
        let saved_ver_nz = saved_ver.is_some_and(|v| v != 0);
        let (fo, so, fc, sc) =
            pop_restore_native_style_snap(ns, expected_depth).unwrap_or((false, false, true, true));
        Some((ns.mat_stack.len(), attrs_ok, saved_ver_nz, fo, so, fc, sc))
    });
    if let Some(pop_opt) = native_pop {
        let Some((
            new_depth,
            attrs_unchanged,
            saved_ver_nz,
            fill_was_obj,
            stroke_was_obj,
            fill_ch,
            stroke_ch,
        )) = pop_opt
        else {
            return;
        };
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        if this.internal_field_count() == C2D_PACKED_FIELD_COUNT {
            if fill_ch || fill_was_obj {
                this.set_internal_field(3, undef.into());
            }
            if stroke_ch || stroke_was_obj {
                this.set_internal_field(4, undef.into());
            }
        }
        let Some(stack) = c2d_stack_arr(scope, this, st) else {
            return;
        };
        let base = (new_depth * 4) as u32;
        if fill_was_obj {
            if let Some(v) = stack.get_index(scope, base)
                && !v.is_undefined()
                && !get_istr(scope, this, b"fillStyle").is_some_and(|cur| cur.strict_equals(v))
            {
                set_istr(scope, this, b"fillStyle", v);
            }
            stack.set_index(scope, base, undef);
        }
        if stroke_was_obj {
            if let Some(v) = stack.get_index(scope, base + 1)
                && !v.is_undefined()
                && !get_istr(scope, this, b"strokeStyle").is_some_and(|cur| cur.strict_equals(v))
            {
                set_istr(scope, this, b"strokeStyle", v);
            }
            stack.set_index(scope, base + 1, undef);
        }
        if !attrs_unchanged {
            if saved_ver_nz {
                if let Some(saved_attrs) = stack.get_index(scope, base + 3) {
                    restore_attr_snap(scope, this, st, c2d_id, saved_attrs);
                }
                stack.set_index(scope, base + 3, undef);
            } else {
                restore_attr_snap(scope, this, st, c2d_id, undef);
            }
        } else if saved_ver_nz {
            stack.set_index(scope, base + 3, undef);
        }
        return;
    }
    let Some(stack) = c2d_stack_arr(scope, this, st) else {
        return;
    };
    let len = stack.length();
    if len == 0 {
        return;
    }
    let Some(snap) = stack
        .get_index(scope, len - 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let new_len = v8::Integer::new_from_unsigned(scope, len - 1);
    set_istr(scope, stack.into(), b"length", new_len.into());
    for (i, prop) in SAVE_PROP_BYTES.iter().enumerate() {
        if let Some(v) = snap.get_index(scope, i as u32)
            && !v.is_undefined()
            && !get_istr(scope, this, prop).is_some_and(|cur| cur.strict_equals(v))
        {
            set_istr(scope, this, prop, v);
        }
    }
    if let Some(fs) = snap.get_index(scope, 9) {
        let cur_fs = priv_get(scope, this, PRIV_C2D_FONT);
        let unchanged = if fs.is_null_or_undefined() {
            cur_fs.is_none_or(|c| c.is_null_or_undefined())
        } else {
            cur_fs.is_some_and(|c| c.strict_equals(fs))
        };
        if !unchanged {
            let undef = v8::undefined(scope);
            priv_set(
                scope,
                this,
                PRIV_C2D_FONT,
                if fs.is_null_or_undefined() {
                    undef.into()
                } else {
                    fs
                },
            );
            c2d_invalidate_font(scope, this);
        }
    }
    if let Some(saved_attrs) = snap.get_index(scope, 10) {
        restore_attr_snap(scope, this, st, c2d_id, saved_attrs);
    }
}

fn restore_attr_snap(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    c2d_id: u64,
    saved_attrs: Local<'_, v8::Value>,
) {
    if saved_attrs.is_null_or_undefined() {
        let holder = super::super::canvas_api::c2d_slot_holder(scope, this);
        if let Some(cur_st) = priv_get_obj(scope, holder, PRIV_C2D_ATTR) {
            super::super::canvas_api::fill_state_defaults(scope, cur_st);
        }
        let _ = with_c2d_native_mut(c2d_id, |ns| {
            ns.attr_ver = ns.attr_ver.wrapping_add(1);
            ns.cached_attr_snap_ver = u64::MAX;
        });
    } else if let Ok(attr_arr) = Local::<v8::Array>::try_from(saved_attrs) {
        let holder = super::super::canvas_api::c2d_slot_holder(scope, this);
        let target_st = match priv_get_obj(scope, holder, PRIV_C2D_ATTR) {
            Some(o) => o,
            None => {
                let o = v8::Object::new(scope);
                priv_set(scope, holder, PRIV_C2D_ATTR, o.into());
                o
            }
        };
        let n_attrs = super::super::canvas_api::STATE_ATTRS.len();
        for (i, &attr) in super::super::canvas_api::STATE_ATTRS.iter().enumerate() {
            if let Some(v) = attr_arr.get_index(scope, i as u32)
                && !v.is_undefined()
            {
                set_istr(scope, target_st, attr.as_bytes(), v);
            }
        }
        if let Some(ld) = attr_arr
            .get_index(scope, n_attrs as u32)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let copy_ld = clone_line_dash_arr(scope, ld);
            set_istr(scope, target_st, b"lineDash", copy_ld.into());
        }
        set_istr(scope, st, b"attrSnap", saved_attrs);
        let _ = with_c2d_native_mut(c2d_id, |ns| {
            ns.attr_ver = ns.attr_ver.wrapping_add(1);
            ns.cached_attr_snap_ver = ns.attr_ver;
        });
    }
}
