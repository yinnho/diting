//! Zero-TLS translucent Canvas2D pixel blending (ARM64 NEON + portable SWAR
//! fixed-point source-over + inline `BlendLut` fallback), `BlendStyle`, compact
//! inline color string storage, per-table CSS color parse cache, and flat-stack
//! `save()`/`restore()`.

use std::cell::Cell;

use super::super::canvas2d_raster::js_round;
pub(crate) use super::super::canvas2d_stroke::{
    c2d_restore_impl, c2d_save_impl, try_fast_restore_native, try_fast_save_native,
};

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
        let n_pixels = slice.len() / 4;
        if n_pixels == 0 {
            return;
        }
        // SAFETY: `slice` is 4-byte aligned with `n_pixels * 4 <= slice.len()`
        // on the single-threaded V8 isolate (`Cell<u8>` has identical layout to `u8`).
        unsafe {
            OpaqueSpanPainter::new(rgba).paint_span(slice.as_ptr() as *mut u8, n_pixels);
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
    let inv16 = unsafe { vdupq_n_u8(b.inv) };
    let inv8 = unsafe { vget_low_u8(inv16) };

    while rem >= 8 {
        unsafe {
            let d0 = vld1q_u8(ptr);
            let d1 = vld1q_u8(ptr.add(16));
            let t0l = vmlal_u8(sb1, vget_low_u8(d0), inv8);
            let t0h = vmlal_high_u8(sb1, d0, inv16);
            let t1l = vmlal_u8(sb1, vget_low_u8(d1), inv8);
            let t1h = vmlal_high_u8(sb1, d1, inv16);
            let o0l = vshrn_n_u16(vsraq_n_u16(t0l, t0l, 8), 8);
            let o0 = vshrn_high_n_u16(o0l, vsraq_n_u16(t0h, t0h, 8), 8);
            let o1l = vshrn_n_u16(vsraq_n_u16(t1l, t1l, 8), 8);
            let o1 = vshrn_high_n_u16(o1l, vsraq_n_u16(t1h, t1h, 8), 8);
            vst1q_u8(ptr, o0);
            vst1q_u8(ptr.add(16), o1);
            ptr = ptr.add(32);
        }
        rem -= 8;
    }
    if rem >= 4 {
        unsafe {
            let d = vld1q_u8(ptr);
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
    let painter = FastBlend255SpanPainter::from_rgba_opaque_ga(rgba);
    let stride = (w as usize).saturating_mul(4);
    // SAFETY: Caller verified 4-byte alignment and bounds `0 <= x0 < x1 <= w`, `0 <= y0 < y1 <= h`.
    unsafe {
        painter.paint_rect(store.as_ptr() as *mut u8, stride, y0, y1 - 1, x0, x1 - 1);
    }
    true
}

/// Zero-TLS aligned 32-bit span blend using the 1 KB `BlendLut` cached directly
/// on `NativeC2dState` (fallback for fractional `globalAlpha` values that do not
/// match an exact 8-bit `/255` step).
#[cfg(test)]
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
    buf: [u8; 56],
    rgba: [u8; 4],
}

impl ColorCacheSlot {
    const EMPTY: Self = Self {
        len: 0,
        buf: [0; 56],
        rgba: [0; 4],
    };
}

/// Zero-closure, fully-inlined horizontal RGBA span painter monomorphized into
/// analytic circle, polygon scanline, and stroke rasterizers so NEON constants
/// stay live in registers across the entire primitive without spill overhead.
pub(crate) trait CircleSpanPainter {
    /// Paint `n >= 1` contiguous RGBA pixels starting at 4-byte-aligned `ptr`.
    ///
    /// # Safety
    /// Caller guarantees `n >= 1`, `ptr` is 4-byte aligned, and `[ptr..ptr + n * 4)`
    /// lies inside a live single-threaded `Cell<u8>` canvas backing store.
    unsafe fn paint_span(&self, ptr: *mut u8, n: usize);

    /// Compact thin-span painter (`1..=4` px inlined, wide tail cold/outlined)
    /// for ring/line strokes to minimize code size and NEON register pressure.
    ///
    /// # Safety
    /// Same as [`Self::paint_span`].
    #[inline(always)]
    unsafe fn paint_ring_span(&self, ptr: *mut u8, n: usize) {
        unsafe { self.paint_span(ptr, n) };
    }

    /// Paint a solid inclusive axis-aligned pixel rectangle `[x0..=x1_incl, y0..=y1_incl]`
    /// with width hoisted outside the row loop.
    ///
    /// # Safety
    /// Caller guarantees `0 <= x0 <= x1_incl`, `0 <= y0 <= y1_incl`, `base_ptr` is
    /// 4-byte aligned, `stride` is a multiple of 4, and the rectangle lies in bounds.
    #[inline]
    unsafe fn paint_rect(
        &self,
        base_ptr: *mut u8,
        stride: usize,
        y0: i32,
        y1_incl: i32,
        x0: i32,
        x1_incl: i32,
    ) {
        let n = (x1_incl - x0 + 1) as usize;
        let mut ptr = unsafe { base_ptr.add((y0 as usize) * stride + (x0 as usize) * 4) };
        for _ in y0..=y1_incl {
            unsafe {
                self.paint_span(ptr, n);
                ptr = ptr.add(stride);
            }
        }
    }
}

pub(crate) struct OpaqueSpanPainter {
    px32: u32,
    px64: u64,
    #[cfg(target_arch = "aarch64")]
    v: std::arch::aarch64::uint8x16_t,
}

impl OpaqueSpanPainter {
    #[inline(always)]
    pub(crate) fn new(rgba: [u8; 4]) -> Self {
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

    #[inline(always)]
    unsafe fn paint_span_wide_inline(&self, mut ptr: *mut u8, n: usize) {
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

    #[inline(never)]
    #[cold]
    unsafe fn paint_span_wide(&self, ptr: *mut u8, n: usize) {
        unsafe { self.paint_span_wide_inline(ptr, n) };
    }
}

impl CircleSpanPainter for OpaqueSpanPainter {
    #[inline(always)]
    unsafe fn paint_span(&self, ptr: *mut u8, n: usize) {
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
        unsafe { self.paint_span_wide_inline(ptr, n) };
    }

    #[inline(always)]
    unsafe fn paint_ring_span(&self, ptr: *mut u8, n: usize) {
        match n {
            1 => unsafe { ptr.cast::<u32>().write_unaligned(self.px32) },
            2 => unsafe { ptr.cast::<u64>().write_unaligned(self.px64) },
            3 => unsafe {
                ptr.cast::<u64>().write_unaligned(self.px64);
                ptr.add(8).cast::<u32>().write_unaligned(self.px32);
            },
            4 => {
                #[cfg(target_arch = "aarch64")]
                unsafe {
                    std::arch::aarch64::vst1q_u8(ptr, self.v);
                }
                #[cfg(not(target_arch = "aarch64"))]
                unsafe {
                    ptr.cast::<u64>().write_unaligned(self.px64);
                    ptr.add(8).cast::<u64>().write_unaligned(self.px64);
                }
            }
            _ => unsafe { self.paint_span_wide(ptr, n) },
        }
    }

    #[inline]
    unsafe fn paint_rect(
        &self,
        base_ptr: *mut u8,
        stride: usize,
        y0: i32,
        y1_incl: i32,
        x0: i32,
        x1_incl: i32,
    ) {
        let n = (x1_incl - x0 + 1) as usize;
        let mut ptr = unsafe { base_ptr.add((y0 as usize) * stride + (x0 as usize) * 4) };
        let rows = (y1_incl - y0 + 1) as usize;
        match n {
            1 => {
                let px32 = self.px32;
                for _ in 0..rows {
                    unsafe {
                        ptr.cast::<u32>().write_unaligned(px32);
                        ptr = ptr.add(stride);
                    }
                }
            }
            2 => {
                let px64 = self.px64;
                for _ in 0..rows {
                    unsafe {
                        ptr.cast::<u64>().write_unaligned(px64);
                        ptr = ptr.add(stride);
                    }
                }
            }
            3 => {
                let (px64, px32) = (self.px64, self.px32);
                for _ in 0..rows {
                    unsafe {
                        ptr.cast::<u64>().write_unaligned(px64);
                        ptr.add(8).cast::<u32>().write_unaligned(px32);
                        ptr = ptr.add(stride);
                    }
                }
            }
            4 => {
                #[cfg(target_arch = "aarch64")]
                {
                    let v = self.v;
                    for _ in 0..rows {
                        unsafe {
                            std::arch::aarch64::vst1q_u8(ptr, v);
                            ptr = ptr.add(stride);
                        }
                    }
                }
                #[cfg(not(target_arch = "aarch64"))]
                {
                    let px64 = self.px64;
                    for _ in 0..rows {
                        unsafe {
                            ptr.cast::<u64>().write_unaligned(px64);
                            ptr.add(8).cast::<u64>().write_unaligned(px64);
                            ptr = ptr.add(stride);
                        }
                    }
                }
            }
            _ => {
                for _ in 0..rows {
                    unsafe {
                        self.paint_span(ptr, n);
                        ptr = ptr.add(stride);
                    }
                }
            }
        }
    }
}

/// By-value hoisted `FastBlend255` NEON/SWAR span painter: keeps both scalar
/// SWAR constants (for 1px caps/rings) and ARM64 NEON vectors (`sb1`, `inv16`)
/// directly in registers across every row of a circle/stroke/polygon with zero indirection.
pub(crate) struct FastBlend255SpanPainter {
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
    pub(crate) fn from_fb(fb: &FastBlend255) -> Self {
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
    pub(crate) fn from_rgba_opaque_ga(rgba: [u8; 4]) -> Self {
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

    #[inline(always)]
    unsafe fn paint_span_wide_inline(&self, ptr: *mut u8, rem: usize) {
        #[cfg(target_arch = "aarch64")]
        unsafe {
            let (mut ptr, mut rem) = (ptr, rem);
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
            let cells32 = std::slice::from_raw_parts(ptr.cast::<Cell<u32>>(), rem);
            for c in cells32 {
                c.set(self.blend1_swar(c.get()));
            }
        }
    }

    #[inline(never)]
    #[cold]
    unsafe fn paint_span_wide(&self, ptr: *mut u8, rem: usize) {
        unsafe { self.paint_span_wide_inline(ptr, rem) };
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
                2 => self.blend2(ptr),
                3 => {
                    self.blend2(ptr);
                    let cell = ptr.add(8).cast::<Cell<u32>>();
                    (*cell).set(self.blend1_swar((*cell).get()));
                }
                4 => self.blend4(ptr),
                _ => self.paint_span_wide_inline(ptr, n),
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        unsafe {
            self.paint_span_wide_inline(ptr, n);
        }
    }

    #[inline(always)]
    unsafe fn paint_ring_span(&self, ptr: *mut u8, n: usize) {
        if n == 1 {
            let cell = ptr.cast::<Cell<u32>>();
            unsafe { (*cell).set(self.blend1_swar((*cell).get())) };
            return;
        }
        #[cfg(target_arch = "aarch64")]
        unsafe {
            match n {
                2 => self.blend2(ptr),
                3 => {
                    self.blend2(ptr);
                    let cell = ptr.add(8).cast::<Cell<u32>>();
                    (*cell).set(self.blend1_swar((*cell).get()));
                }
                4 => self.blend4(ptr),
                _ => self.paint_span_wide(ptr, n),
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        unsafe {
            self.paint_span_wide(ptr, n);
        }
    }

    #[inline]
    unsafe fn paint_rect(
        &self,
        base_ptr: *mut u8,
        stride: usize,
        y0: i32,
        y1_incl: i32,
        x0: i32,
        x1_incl: i32,
    ) {
        let n = (x1_incl - x0 + 1) as usize;
        let mut ptr = unsafe { base_ptr.add((y0 as usize) * stride + (x0 as usize) * 4) };
        let rows = (y1_incl - y0 + 1) as usize;
        match n {
            1 => {
                for _ in 0..rows {
                    unsafe {
                        let cell = ptr.cast::<Cell<u32>>();
                        (*cell).set(self.blend1_swar((*cell).get()));
                        ptr = ptr.add(stride);
                    }
                }
            }
            #[cfg(target_arch = "aarch64")]
            2 => {
                for _ in 0..rows {
                    unsafe {
                        self.blend2(ptr);
                        ptr = ptr.add(stride);
                    }
                }
            }
            #[cfg(target_arch = "aarch64")]
            3 => {
                for _ in 0..rows {
                    unsafe {
                        self.blend2(ptr);
                        let cell = ptr.add(8).cast::<Cell<u32>>();
                        (*cell).set(self.blend1_swar((*cell).get()));
                        ptr = ptr.add(stride);
                    }
                }
            }
            #[cfg(target_arch = "aarch64")]
            4 => {
                for _ in 0..rows {
                    unsafe {
                        self.blend4(ptr);
                        ptr = ptr.add(stride);
                    }
                }
            }
            _ => {
                for _ in 0..rows {
                    unsafe {
                        self.paint_span(ptr, n);
                        ptr = ptr.add(stride);
                    }
                }
            }
        }
    }
}

pub(crate) struct BlendLutSpanPainter<'a>(pub(crate) &'a BlendLut);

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

#[inline(always)]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[inline(always)]
fn skip_ascii_ws(b: &[u8], i: &mut usize) {
    while *i < b.len() && b[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

#[inline(always)]
fn parse_u8_int_chan(b: &[u8], i: &mut usize) -> Option<u8> {
    let start = *i;
    let mut v = 0u32;
    while *i < b.len() && b[*i].is_ascii_digit() {
        v = v.saturating_mul(10).saturating_add(u32::from(b[*i] - b'0'));
        *i += 1;
    }
    if *i == start {
        return None;
    }
    // Reject floats / percentages / scientific notation (fall back to full CSS parser).
    if *i < b.len() && matches!(b[*i], b'.' | b'%' | b'e' | b'E') {
        return None;
    }
    Some(v.min(255) as u8)
}

#[inline(always)]
fn parse_alpha_01(b: &[u8], i: &mut usize) -> Option<u8> {
    const POW10: [f64; 16] = [
        1.0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
    ];
    let start = *i;
    let mut int_part = 0u32;
    let mut had_int = false;
    while *i < b.len() && b[*i].is_ascii_digit() {
        int_part = int_part
            .saturating_mul(10)
            .saturating_add(u32::from(b[*i] - b'0'));
        *i += 1;
        had_int = true;
    }
    let mut frac_part = 0u64;
    let mut frac_digits = 0usize;
    if *i < b.len() && b[*i] == b'.' {
        *i += 1;
        let fstart = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            if frac_digits < 15 {
                frac_part = frac_part * 10 + u64::from(b[*i] - b'0');
                frac_digits += 1;
            }
            *i += 1;
        }
        if *i == fstart && !had_int {
            return None;
        }
    } else if *i == start {
        return None;
    }
    if *i < b.len() && matches!(b[*i], b'%' | b'e' | b'E') {
        return None;
    }
    if int_part >= 1 {
        return Some(255);
    }
    let a_f32 = (frac_part as f64 / POW10[frac_digits]) as f32;
    Some((a_f32.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// Zero-allocation, zero-`fast_float` fast path for the CSS color forms that
/// dominate Canvas2D (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, integer
/// `rgb(r, g, b)` / `rgba(r, g, b, a)`, and `transparent`/`black`/`white`).
/// Returns `None` for any exotic syntax so callers fall back to `parse_css_color`.
#[inline]
pub(crate) fn try_parse_fast_canvas_color(raw: &str) -> Option<[u8; 4]> {
    let b = raw.trim_ascii().as_bytes();
    if b.is_empty() {
        return Some([0, 0, 0, 0]);
    }
    if b[0] == b'#' {
        let h = &b[1..];
        return match h.len() {
            3 => {
                let (r, g, bl) = (hex_nibble(h[0])?, hex_nibble(h[1])?, hex_nibble(h[2])?);
                Some([r * 17, g * 17, bl * 17, 255])
            }
            4 => {
                let (r, g, bl, a) = (
                    hex_nibble(h[0])?,
                    hex_nibble(h[1])?,
                    hex_nibble(h[2])?,
                    hex_nibble(h[3])?,
                );
                Some([r * 17, g * 17, bl * 17, a * 17])
            }
            6 => Some([
                (hex_nibble(h[0])? << 4) | hex_nibble(h[1])?,
                (hex_nibble(h[2])? << 4) | hex_nibble(h[3])?,
                (hex_nibble(h[4])? << 4) | hex_nibble(h[5])?,
                255,
            ]),
            8 => Some([
                (hex_nibble(h[0])? << 4) | hex_nibble(h[1])?,
                (hex_nibble(h[2])? << 4) | hex_nibble(h[3])?,
                (hex_nibble(h[4])? << 4) | hex_nibble(h[5])?,
                (hex_nibble(h[6])? << 4) | hex_nibble(h[7])?,
            ]),
            _ => None,
        };
    }
    let first = b[0] | 0x20;
    if first == b'r' && b.len() >= 10 && *b.last().unwrap() == b')' {
        let start = if (b[1] | 0x20) == b'g' && (b[2] | 0x20) == b'b' {
            if b[3] == b'(' {
                4
            } else if (b[3] | 0x20) == b'a' && b[4] == b'(' {
                5
            } else {
                return None;
            }
        } else {
            return None;
        };
        let inner = &b[start..b.len() - 1];
        let mut i = 0usize;
        skip_ascii_ws(inner, &mut i);
        let r = parse_u8_int_chan(inner, &mut i)?;
        skip_ascii_ws(inner, &mut i);
        if i >= inner.len() || inner[i] != b',' {
            return None;
        }
        i += 1;
        skip_ascii_ws(inner, &mut i);
        let g = parse_u8_int_chan(inner, &mut i)?;
        skip_ascii_ws(inner, &mut i);
        if i >= inner.len() || inner[i] != b',' {
            return None;
        }
        i += 1;
        skip_ascii_ws(inner, &mut i);
        let bl = parse_u8_int_chan(inner, &mut i)?;
        skip_ascii_ws(inner, &mut i);
        if i == inner.len() {
            return Some([r, g, bl, 255]);
        }
        if inner[i] != b',' {
            return None;
        }
        i += 1;
        skip_ascii_ws(inner, &mut i);
        let a = parse_alpha_01(inner, &mut i)?;
        skip_ascii_ws(inner, &mut i);
        if i == inner.len() {
            return Some([r, g, bl, a]);
        }
        return None;
    }
    match b.len() {
        4 if raw.trim_ascii().eq_ignore_ascii_case("none") => Some([0, 0, 0, 0]),
        5 if raw.trim_ascii().eq_ignore_ascii_case("black") => Some([0, 0, 0, 255]),
        5 if raw.trim_ascii().eq_ignore_ascii_case("white") => Some([255, 255, 255, 255]),
        11 if raw.trim_ascii().eq_ignore_ascii_case("transparent") => Some([0, 0, 0, 0]),
        _ => None,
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
        if len == 0 {
            return [0, 0, 0, 0];
        }
        if len > 56 {
            return try_parse_fast_canvas_color(raw)
                .unwrap_or_else(|| super::super::canvas2d_elem::parse_css_color(raw));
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
        let rgba = try_parse_fast_canvas_color(raw)
            .unwrap_or_else(|| super::super::canvas2d_elem::parse_css_color(raw));
        slot.len = len as u8;
        slot.buf[..len].copy_from_slice(bytes);
        slot.rgba = rgba;
        rgba
    }
}
