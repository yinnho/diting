//! Differential viewport-band rasterization: DisplayList dirty-rect sub-region
//! painting and root scroll-shift strip caching.
//!
//! Produces output 100% pixel-identical to full-frame [`super::band_frame`]
//! while skipping rasterization on unchanged frames, painting only the tight
//! changed sub-rect (plus any 3σ `backdrop-filter` sample halo) on partial
//! mutations, and painting only newly exposed edge strips on root scroll deltas.

use diting_css::WhiteSpace;
use diting_layout::text::Token;
use diting_layout::{FormWidget, PaintItem, Rect, TextGradient};

mod multi_rect;
mod scroll_shift;

use super::JsState;
use super::band::{
    clamp_scroll_offset, collect_missing_band_images, compute_canvas_bg, compute_scrollable_extent,
    prepare_band_items,
};
use super::layout_run::{ensure_paint_layout_run, is_viewport_fixed, sticky_shifts};

const MAX_BAND: f32 = 16000.0;
const MAX_SHADOW_BLUR: f32 = 256.0;
const AA_MARGIN: u32 = 2;

/// Persistent cross-frame state for [`band_frame_diff`].
#[derive(Debug, Clone, Default)]
pub struct BandDiffState {
    stamp: Option<FrameStamp>,
    has_blend: bool,
    has_affine: bool,
    /// Per-item `(fingerprint_hash, conservative_page_bounds)` from the previous frame.
    item_entries: Vec<(u64, Option<[f32; 4]>)>,
    /// Non-affine `BackdropFilter` `(page_rect, blur)` with `blur > 0.0`.
    backdrop_filters: Vec<([f32; 4], f32)>,
    /// Non-affine `Text` items where wrapped lines exceed `text_reaches_band`:
    /// `(tx0, tx1, est_bottom, real_bottom)` in page space.
    underest_texts: Vec<(f32, f32, f32, f32)>,
    /// Non-affine items with `.5`-fractional coordinates: `(page_bounds, hx, hy)`.
    half_px_items: Vec<([f32; 4], Option<f32>, Option<f32>)>,
    /// Single recycled RGBA8 scratch buffer (capped at 16 MiB) eliminating
    /// per-frame multi-megabyte `mmap`/`munmap` page-fault churn on Linux musl.
    rgba_pool: Option<Vec<u8>>,
    /// Optional persistent VRAM surface for zero-copy GPU DMA-BUF sessions
    /// (`readback = false`; falls back to CPU rasterization if unsupported).
    #[cfg(feature = "gpu")]
    gpu_surface: Option<diting_gpu::GpuSurfaceId>,
}

impl BandDiffState {
    /// Attach or detach a persistent VRAM [`diting_gpu::GpuSurfaceId`] for
    /// zero-copy rendering (`BandDirtyKind::GpuResident`, zero GPU→CPU readback).
    #[cfg(feature = "gpu")]
    pub fn set_zero_copy_gpu_surface(&mut self, surface_id: Option<diting_gpu::GpuSurfaceId>) {
        self.gpu_surface = surface_id;
    }

    /// Reset cached diff state to force a full repaint on the next call,
    /// preserving the recycled RGBA scratch allocation and attached GPU surface.
    pub fn reset(&mut self) {
        let pool = self.rgba_pool.take();
        #[cfg(feature = "gpu")]
        let gpu_surface = self.gpu_surface;
        *self = Self::default();
        self.rgba_pool = pool;
        #[cfg(feature = "gpu")]
        {
            self.gpu_surface = gpu_surface;
        }
    }

    /// Return a consumed frame's RGBA buffer(s) so the next frame reuses the
    /// backing allocation without kernel `mmap`/`munmap` churn.
    pub fn recycle_kind(&mut self, kind: BandDirtyKind) {
        multi_rect::recycle_kind_into(&mut self.rgba_pool, kind);
    }

    fn save(&mut self, stamp: FrameStamp, analysis: ItemAnalysis) {
        self.stamp = Some(stamp);
        self.has_blend = analysis.has_blend;
        self.has_affine = analysis.has_affine;
        self.item_entries = analysis.entries;
        self.backdrop_filters = analysis.backdrop_filters;
        self.underest_texts = analysis.underest_texts;
        self.half_px_items = analysis.half_px_items;
    }
}

/// One newly exposed RGBA strip rasterized during a [`BandDirtyKind::ScrollShift`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirtyStrip {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

/// Pixel-delta payload emitted by [`band_frame_diff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BandDirtyKind {
    /// 0 pixels changed since the previous frame (skip rasterization & upload).
    Unchanged,
    /// Full `full_width × full_height` RGBA8 buffer.
    Full { rgba: Vec<u8> },
    /// Tight dirty sub-rect `[x..x+w, y..y+h]` RGBA8 buffer (`w * h * 4` bytes).
    SubRect {
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        rgba: Vec<u8>,
    },
    /// Multiple pairwise-disjoint tight dirty sub-rects rasterized independently
    /// when distant regions change in the same frame (e.g. top HUD + bottom sprite).
    SubRects { rects: Vec<DirtyStrip> },
    /// Root scroll delta: shift surviving pixels by `(shift_x, shift_y)`
    /// (`shift_x = prev_dx - new_dx`, `shift_y = prev_dy - new_dy`), then blit `strips`.
    ScrollShift {
        shift_x: i32,
        shift_y: i32,
        strips: Vec<DirtyStrip>,
    },
    /// Pixels were rendered directly into the session's persistent VRAM
    /// `GpuSurfaceId` with zero GPU→CPU readback (`dirty_rects` lists updated
    /// viewport `[x0, y0, x1, y1]` damage boxes).
    GpuResident { dirty_rects: Vec<[u32; 4]> },
}

/// Differential viewport-band frame returned by [`band_frame_diff`].
#[derive(Debug, Clone, PartialEq)]
pub struct BandDirtyFrame {
    pub full_width: u32,
    pub full_height: u32,
    pub dx: f32,
    pub dy: f32,
    pub content_size: (f32, f32),
    pub kind: BandDirtyKind,
}

#[derive(Debug, Clone, Copy, Default)]
struct FrameStamp {
    viewport: (u32, u32),
    dx: f32,
    dy: f32,
    content_size: (f32, f32),
    canvas_bg: [u8; 4],
    dom_epoch: u64,
    layout_rev: u64,
    scroll_gen: u64,
    realm_gen: u64,
    has_fixed_or_sticky: bool,
    viewport_bar_r: u32,
    viewport_bar_b: u32,
}

impl FrameStamp {
    fn same_static_scene(&self, prev: &Self) -> bool {
        self.viewport == prev.viewport
            && self.canvas_bg == prev.canvas_bg
            && self.dom_epoch == prev.dom_epoch
            && self.layout_rev == prev.layout_rev
            && self.scroll_gen == prev.scroll_gen
            && self.realm_gen == prev.realm_gen
            && !self.has_fixed_or_sticky
            && !prev.has_fixed_or_sticky
            && self.viewport_bar_r == prev.viewport_bar_r
            && self.viewport_bar_b == prev.viewport_bar_b
    }

    fn frame(self, kind: BandDirtyKind) -> BandDirtyFrame {
        BandDirtyFrame {
            full_width: self.viewport.0,
            full_height: self.viewport.1,
            dx: self.dx,
            dy: self.dy,
            content_size: self.content_size,
            kind,
        }
    }
}

// --- Deterministic 64-bit hasher ---

const K0: u64 = 0x9e37_79b9_7f4a_7c15;
const K1: u64 = 0xbf58_476d_1ce4_e5b9;
const K2: u64 = 0x94d0_49bb_1331_11eb;

fn mix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(K1);
    x = (x ^ (x >> 27)).wrapping_mul(K2);
    x ^ (x >> 31)
}

fn canon_f32_bits(v: f32) -> u32 {
    if v == 0.0 {
        0
    } else if v.is_nan() {
        f32::NAN.to_bits()
    } else {
        v.to_bits()
    }
}

struct Hasher64(u64);

impl Hasher64 {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0xcbf2_9ce4_8422_2325)
    }
    fn u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(K0);
    }
    fn bools(&mut self, vs: &[bool]) {
        let mut bits = 0u64;
        for (i, &b) in vs.iter().enumerate() {
            bits |= u64::from(b) << i;
        }
        self.u64(bits);
    }
    fn f32(&mut self, v: f32) {
        self.u64(u64::from(canon_f32_bits(v)));
    }
    fn f32s(&mut self, vs: &[f32]) {
        for &v in vs {
            self.f32(v);
        }
    }
    fn rect(&mut self, r: &Rect) {
        self.f32s(&[r.x, r.y, r.width, r.height]);
    }
    fn color(&mut self, c: [u8; 4]) {
        self.u64(u64::from(u32::from_le_bytes(c)));
    }
    fn radii(&mut self, radii: [(f32, f32); 4]) {
        for (rx, ry) in radii {
            self.f32s(&[rx, ry]);
        }
    }
    fn stops(&mut self, stops: &[(f32, [u8; 4])]) {
        self.u64(stops.len() as u64);
        for &(pos, col) in stops {
            self.f32(pos);
            self.color(col);
        }
    }
    fn bytes(&mut self, bytes: &[u8]) {
        self.u64(bytes.len() as u64);
        let (c32, rem) = bytes.as_chunks::<32>();
        if !c32.is_empty() {
            let mut l = [
                self.0,
                self.0.wrapping_add(K0),
                self.0.wrapping_add(K1),
                self.0.wrapping_add(K2),
            ];
            for blk in c32 {
                let (w, _) = blk.as_chunks::<8>();
                for i in 0..4 {
                    l[i] = (l[i].rotate_left(5) ^ u64::from_le_bytes(w[i])).wrapping_mul(K0);
                }
            }
            self.u64(l[0] ^ l[1].rotate_left(17) ^ l[2].rotate_left(31) ^ l[3].rotate_left(47));
        }
        let (c8, tail) = rem.as_chunks::<8>();
        for chunk in c8 {
            self.u64(u64::from_le_bytes(*chunk));
        }
        if !tail.is_empty() {
            let mut buf = [0u8; 8];
            buf[..tail.len()].copy_from_slice(tail);
            self.u64(u64::from_le_bytes(buf));
        }
    }
    fn finish(self) -> u64 {
        mix64(self.0)
    }
}

fn rect_arr(r: &Rect) -> [f32; 4] {
    [r.x, r.y, r.x + r.width, r.y + r.height]
}

fn shift_rect(r: [f32; 4], dx: f32, dy: f32) -> [f32; 4] {
    [r[0] - dx, r[1] - dy, r[2] - dx, r[3] - dy]
}

fn page_to_vp_u32(pb: [f32; 4], dx: f32, dy: f32, vp: (u32, u32)) -> [u32; 4] {
    let (fw, fh) = (vp.0 as f32, vp.1 as f32);
    [
        (pb[0] - dx).floor().clamp(0.0, fw) as u32,
        (pb[1] - dy).floor().clamp(0.0, fh) as u32,
        (pb[2] - dx).ceil().clamp(0.0, fw) as u32,
        (pb[3] - dy).ceil().clamp(0.0, fh) as u32,
    ]
}

fn mat_mul(m: [f64; 6], n: [f64; 6]) -> [f64; 6] {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

fn mat_apply(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn near_half_px(v: f32) -> bool {
    v.is_finite() && (v.fract().abs() - 0.5).abs() < 1e-3
}

fn map_and_clip(
    local: [f32; 4],
    cur_xf: Option<[f64; 6]>,
    cur_clip: Option<[f32; 4]>,
) -> Option<[f32; 4]> {
    if !local.iter().all(|v| v.is_finite()) {
        return Some([-1e9, -1e9, 1e9, 1e9]);
    }
    if local[2] <= local[0] || local[3] <= local[1] {
        return None;
    }
    let m = match cur_xf {
        None => local,
        Some(xf) => {
            let [x0, y0, x1, y1] = local.map(f64::from);
            let cs = [
                mat_apply(xf, x0, y0),
                mat_apply(xf, x1, y0),
                mat_apply(xf, x0, y1),
                mat_apply(xf, x1, y1),
            ];
            if !cs.iter().all(|&(x, y)| x.is_finite() && y.is_finite()) {
                return Some([-1e9, -1e9, 1e9, 1e9]);
            }
            let (mut lx, mut ly, mut hx, mut hy) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
            for (x, y) in cs {
                (lx, ly, hx, hy) = (lx.min(x), ly.min(y), hx.max(x), hy.max(y));
            }
            [
                lx.floor() as f32,
                ly.floor() as f32,
                hx.ceil() as f32,
                hy.ceil() as f32,
            ]
        }
    };
    let Some(c) = cur_clip else {
        return Some(m);
    };
    let b = [
        m[0].max(c[0]),
        m[1].max(c[1]),
        m[2].min(c[2]),
        m[3].min(c[3]),
    ];
    (b[2] > b[0] && b[3] > b[1]).then_some(b)
}

fn est_width_paint(text: &str, font_size: f32) -> f32 {
    text.chars()
        .map(|c| if c > '\u{2E80}' { 1.0 } else { 0.6 })
        .sum::<f32>()
        * font_size
}

fn text_line_extent(
    text: &str,
    font_size: f32,
    wrap_at: f32,
    word_spacing: f32,
    tokens: Option<&[Token]>,
    ws: WhiteSpace,
) -> (f32, f32) {
    let soft_wrap = !ws.no_soft_wrap() && wrap_at.is_finite();
    let (mut lines, mut cur_w, mut max_w) = (1usize, 0.0f32, 0.0f32);
    if let Some(toks) = tokens {
        let limit = wrap_at.max(0.0);
        for tok in toks {
            if tok.is_break {
                max_w = max_w.max(cur_w);
                cur_w = 0.0;
                lines += 1;
            } else if soft_wrap && cur_w > 0.0 && !tok.is_space && cur_w + tok.width > limit {
                max_w = max_w.max(cur_w);
                cur_w = tok.width;
                lines += 1;
            } else {
                cur_w += tok.width;
            }
        }
        return (max_w.max(cur_w).max(0.0), lines as f32);
    }
    let (ws_extra, limit) = (word_spacing.max(0.0), wrap_at.max(1.0));
    let char_w = |c: char| -> f32 {
        if c == ' ' || c == '\t' {
            font_size * 0.6 + ws_extra
        } else if c > '\u{1100}' {
            font_size * 1.2
        } else {
            font_size * 0.95
        }
    };
    let segs: Vec<&str> = if ws.preserves_newlines() {
        text.split('\n').collect()
    } else {
        vec![text]
    };
    lines = segs.len().max(1);
    for seg in segs {
        let seg_w: f32 = seg.chars().map(char_w).sum();
        if !soft_wrap || seg_w <= limit {
            max_w = max_w.max(seg_w);
            continue;
        }
        let max_word = seg
            .split_whitespace()
            .map(|w| w.chars().map(char_w).sum::<f32>())
            .fold(0.0f32, f32::max);
        max_w = max_w.max(limit.max(max_word));
        // Conservative upper bound on wrapped lines for greedy word-wrap.
        let extra = ((seg_w / (limit * 0.5).max(1.0)).ceil() as usize)
            .min(seg.chars().count())
            .saturating_sub(1);
        lines += extra;
    }
    (max_w.max(0.0), lines as f32)
}

fn hash_text_gradient(h: &mut Hasher64, g: &TextGradient) {
    h.rect(&g.area);
    h.stops(&g.stops);
    h.f32(g.css_deg);
    h.u64(u64::from(g.clone_per_line));
    h.u64(g.clone_lines.len() as u64);
    for &(ox, lw) in &g.clone_lines {
        h.f32s(&[ox, lw]);
    }
}

#[derive(Default)]
struct ItemAnalysis {
    entries: Vec<(u64, Option<[f32; 4]>)>,
    has_blend: bool,
    has_affine: bool,
    backdrop_filters: Vec<([f32; 4], f32)>,
    underest_texts: Vec<(f32, f32, f32, f32)>,
    half_px_items: Vec<([f32; 4], Option<f32>, Option<f32>)>,
    affine_bounds: Vec<[f32; 4]>,
}

#[derive(Default)]
struct AnalyzeCtx {
    out: ItemAnalysis,
    xf_stack: Vec<([f64; 6], u64)>,
    clip_stack: Vec<(Option<[f32; 4]>, u64)>,
}

impl AnalyzeCtx {
    fn record_half(&mut self, cur_xf: Option<[f64; 6]>, b: Option<[f32; 4]>, x: f32, y: f32) {
        if cur_xf.is_none()
            && let Some(bounds) = b
        {
            let (hx, hy) = (near_half_px(x).then_some(x), near_half_px(y).then_some(y));
            if hx.is_some() || hy.is_some() {
                self.out.half_px_items.push((bounds, hx, hy));
            }
        }
    }

    fn box_bounds(
        &mut self,
        rect: &Rect,
        active: bool,
        cur_xf: Option<[f64; 6]>,
        cur_clip: Option<[f32; 4]>,
    ) -> Option<[f32; 4]> {
        let b = active
            .then(|| map_and_clip(rect_arr(rect), cur_xf, cur_clip))
            .flatten();
        self.record_half(cur_xf, b, rect.x, rect.y);
        b
    }

    fn push_clip(&mut self, rect: &Rect, cur_xf: Option<[f64; 6]>, h_state: u64) {
        let (cur_clip, cur_clip_hash) = self.clip_stack.last().copied().unwrap_or((None, 0));
        let pad = [
            rect.x - 1.0,
            rect.y - 1.0,
            rect.x + rect.width + 1.0,
            rect.y + rect.height + 1.0,
        ];
        let mapped = map_and_clip(pad, cur_xf, cur_clip).or(Some([0.0; 4]));
        self.clip_stack
            .push((mapped, mix64(cur_clip_hash ^ h_state)));
        self.record_half(cur_xf, mapped, rect.x, rect.y);
        self.record_half(cur_xf, mapped, rect.x + rect.width, rect.y + rect.height);
    }

    fn visit(&mut self, item: &PaintItem) -> (u64, Option<[f32; 4]>) {
        let (cur_xf, cur_xf_hash) = self
            .xf_stack
            .last()
            .copied()
            .map_or((None, 0), |(m, h)| (Some(m), h));
        let (cur_clip, cur_clip_hash) = self.clip_stack.last().copied().unwrap_or((None, 0));
        let mut h = Hasher64::new(cur_xf_hash ^ cur_clip_hash.rotate_left(29));

        let bounds = match item {
            PaintItem::Bg {
                rect,
                color,
                radius,
            } => {
                h.u64(1);
                h.rect(rect);
                h.color(*color);
                h.f32(*radius);
                self.box_bounds(rect, color[3] > 0, cur_xf, cur_clip)
            }
            PaintItem::BgCorner { rect, color, radii } => {
                h.u64(2);
                h.rect(rect);
                h.color(*color);
                h.radii(*radii);
                self.box_bounds(rect, color[3] > 0, cur_xf, cur_clip)
            }
            PaintItem::BoxShadow {
                rect,
                color,
                radii,
                dx,
                dy,
                blur,
                spread,
                inset,
            } => {
                h.u64(3);
                h.rect(rect);
                h.color(*color);
                h.radii(*radii);
                h.f32s(&[*dx, *dy, *blur, *spread]);
                h.u64(u64::from(*inset));
                let finite = rect_arr(rect)
                    .into_iter()
                    .chain([*dx, *dy, *blur, *spread])
                    .all(f32::is_finite);
                if color[3] == 0 || rect.width <= 0.0 || rect.height <= 0.0 || !finite {
                    None
                } else if *inset {
                    map_and_clip(rect_arr(rect), cur_xf, cur_clip)
                } else {
                    let (ehw, ehh) = (rect.width * 0.5, rect.height * 0.5);
                    let (shw, shh) = (ehw + *spread, ehh + *spread);
                    let (scx, scy) = (rect.x + ehw + *dx, rect.y + ehh + *dy);
                    let pad = (blur.clamp(0.0, 4096.0) * 3.0).ceil() + 1.0;
                    (shw > 0.0 && shh > 0.0)
                        .then(|| {
                            map_and_clip(
                                [
                                    scx - shw - pad,
                                    scy - shh - pad,
                                    scx + shw + pad,
                                    scy + shh + pad,
                                ],
                                cur_xf,
                                cur_clip,
                            )
                        })
                        .flatten()
                }
            }
            PaintItem::BackdropFilter { rect, radii, blur } => {
                h.u64(4);
                h.rect(rect);
                h.radii(*radii);
                h.f32(*blur);
                let pr = rect_arr(rect);
                if cur_xf.is_none()
                    && blur.is_finite()
                    && *blur > 0.0
                    && rect.width > 0.0
                    && rect.height > 0.0
                    && pr.into_iter().all(f32::is_finite)
                {
                    self.out.backdrop_filters.push((pr, *blur));
                    map_and_clip(pr, None, cur_clip)
                } else {
                    None
                }
            }
            PaintItem::BgGradient {
                rect,
                stops,
                css_deg,
                radii,
            } => {
                h.u64(5);
                h.rect(rect);
                h.stops(stops);
                h.f32(*css_deg);
                h.radii(*radii);
                self.box_bounds(rect, stops.len() >= 2, cur_xf, cur_clip)
            }
            PaintItem::Image {
                rect,
                paint_rect,
                image,
                alpha,
            } => {
                h.u64(6);
                h.rect(rect);
                h.rect(paint_rect);
                h.f32(*alpha);
                h.u64((u64::from(image.width) << 32) | u64::from(image.height));
                h.u64(image.content_id());
                let b = self.box_bounds(rect, true, cur_xf, cur_clip);
                self.record_half(cur_xf, b, paint_rect.x, paint_rect.y);
                b
            }
            PaintItem::Replaced {
                rect,
                alt,
                fill_placeholder,
                alpha,
                widget,
                form,
                caret,
                form_rtl,
            } => {
                h.u64(7);
                h.rect(rect);
                h.bools(&[*fill_placeholder, *form_rtl, alt.is_some(), caret.is_some()]);
                h.f32(*alpha);
                if let Some((t, fs, bold, lh, col)) = alt {
                    h.bytes(t.as_bytes());
                    h.f32s(&[*fs, *lh]);
                    h.u64(u64::from(*bold));
                    h.color(*col);
                }
                match widget {
                    None => h.u64(0),
                    Some(FormWidget::Checkbox { checked }) => h.u64(1 + u64::from(*checked)),
                    Some(FormWidget::Radio { checked }) => h.u64(3 + u64::from(*checked)),
                    Some(FormWidget::Range { fraction }) => {
                        h.u64(5);
                        h.f32(*fraction);
                    }
                }
                h.u64(form.map_or(0, |f| f as u64 + 1));
                if let Some((off, col)) = caret {
                    h.u64(*off as u64 + 1);
                    h.color(*col);
                }
                let mut local = rect_arr(rect);
                if matches!(widget, Some(FormWidget::Range { .. })) {
                    let cy = rect.y + rect.height * 0.5;
                    local = [
                        local[0] - 2.0,
                        local[1].min(cy - 8.0),
                        local[2] + 2.0,
                        local[3].max(cy + 8.0),
                    ];
                }
                let b = map_and_clip(local, cur_xf, cur_clip);
                self.record_half(cur_xf, b, rect.x, rect.y);
                b
            }
            PaintItem::Svg {
                rect,
                render,
                alpha,
            } => {
                h.u64(8);
                h.rect(rect);
                h.f32s(&[*alpha, render.user_scale]);
                h.u64(u64::from(render.view_box.is_some()));
                if let Some((vx, vy, vw, vh)) = render.view_box {
                    h.f32s(&[vx, vy, vw, vh]);
                }
                if render.content_hash != 0 {
                    h.u64(render.content_hash);
                } else {
                    multi_rect::hash_svg_ops(&mut h, &render.ops);
                }
                self.box_bounds(rect, true, cur_xf, cur_clip)
            }
            PaintItem::Clip { rect } => {
                h.u64(9);
                h.rect(rect);
                self.push_clip(rect, cur_xf, h.0);
                None
            }
            PaintItem::ClipRounded { rect, radii } => {
                h.u64(10);
                h.rect(rect);
                h.radii(*radii);
                self.push_clip(rect, cur_xf, h.0);
                None
            }
            PaintItem::PopClip => {
                h.u64(11);
                self.clip_stack.pop();
                None
            }
            PaintItem::SetXf { xf } => {
                self.out.has_affine = true;
                h.u64(12);
                h.f32s(xf);
                let m = xf.map(f64::from);
                let top = cur_xf.map_or(m, |prev| mat_mul(prev, m));
                let mut xh = Hasher64::new(0x5846_5f53_4554_0001);
                for v in top {
                    xh.u64(if v == 0.0 { 0 } else { v.to_bits() });
                }
                self.xf_stack.push((top, xh.finish()));
                None
            }
            PaintItem::ClearXf => {
                h.u64(13);
                self.xf_stack.pop();
                None
            }
            PaintItem::SetXfCanvas => {
                self.out.has_affine = true;
                h.u64(14);
                self.xf_stack
                    .push(([1.0, 0.0, 0.0, 1.0, 0.0, 0.0], mix64(0x5846_5f43_414e_5641)));
                None
            }
            PaintItem::BlendBegin { mode } => {
                self.out.has_blend = true;
                h.u64(15);
                h.u64(*mode as u64);
                None
            }
            PaintItem::BlendEnd => {
                self.out.has_blend = true;
                h.u64(16);
                None
            }
            PaintItem::Border {
                rect,
                widths,
                color,
                radii,
            } => {
                h.u64(17);
                h.rect(rect);
                h.f32s(widths);
                h.color(*color);
                h.radii(*radii);
                self.box_bounds(rect, color[3] > 0, cur_xf, cur_clip)
            }
            PaintItem::Text {
                text,
                font_size,
                bold,
                color,
                line_height,
                x,
                y,
                wrap_at,
                gradient,
                decorations,
                mono,
                word_spacing,
                truncate_at,
                tokens,
                ws,
                text_shadow,
                small_caps,
                han,
                last_line_align,
                src: _,
            } => {
                h.u64(18);
                h.bytes(text.as_bytes());
                h.f32s(&[*font_size, *line_height, *x, *y, *wrap_at, *word_spacing]);
                h.color(*color);
                h.bools(&[
                    *bold,
                    decorations.underline,
                    decorations.overline,
                    decorations.line_through,
                    decorations.pierce,
                    *mono,
                    *small_caps,
                    gradient.is_some(),
                    truncate_at.is_some(),
                ]);
                h.u64(u64::from(gradient.is_some()));
                if let Some(g) = gradient {
                    hash_text_gradient(&mut h, g);
                }
                if let Some(t) = truncate_at {
                    h.f32(*t);
                }
                h.u64(tokens.as_ref().map_or(0, |t| t.len() as u64 + 1));
                for tok in tokens.iter().flat_map(|ts| ts.iter()) {
                    h.bytes(tok.text.as_bytes());
                    h.f32s(&[tok.width, tok.scale, tok.hyphen_width]);
                    h.bools(&[tok.is_space, tok.is_break, tok.is_ellipsis, tok.is_shy]);
                }
                h.u64(*ws as u64);
                h.u64(text_shadow.as_ref().map_or(0, |s| s.len() as u64 + 1));
                for sh in text_shadow.iter().flat_map(|s| s.iter()) {
                    h.f32s(&[sh.dx, sh.dy, sh.blur]);
                    h.color([sh.color.0, sh.color.1, sh.color.2, sh.color.3]);
                }
                h.u64(han.map_or(0, |v| v as u64 + 1));
                h.u64(last_line_align.map_or(0, |v| v as u64 + 1));

                if text.is_empty() || !font_size.is_finite() || *font_size <= 0.0 {
                    None
                } else {
                    let (max_w, lines) = text_line_extent(
                        text,
                        *font_size,
                        *wrap_at,
                        *word_spacing,
                        tokens.as_deref(),
                        *ws,
                    );
                    let fs = font_size.max(1.0);
                    let lh = if line_height.is_finite() && *line_height > 0.0 {
                        *line_height
                    } else {
                        fs * 1.2
                    };
                    let lead = ((fs * 1.6 - lh).max(0.0) * 0.5) + fs * 0.35 + 4.0;
                    let mut tb = [
                        *x - (fs * 0.15).max(2.0),
                        *y - lead,
                        *x + max_w + (fs * 0.25).max(4.0),
                        *y + lines * lh + lead,
                    ];
                    let mut shadow_pad = 0.0f32;
                    if let Some(shadows) = text_shadow {
                        let base = tb;
                        for sh in shadows
                            .iter()
                            .filter(|s| s.dx.is_finite() && s.dy.is_finite() && s.blur.is_finite())
                        {
                            let sb = sh.blur.clamp(0.0, MAX_SHADOW_BLUR).ceil() + 2.0;
                            tb = [
                                tb[0].min(base[0] + sh.dx - sb),
                                tb[1].min(base[1] + sh.dy - sb),
                                tb[2].max(base[2] + sh.dx + sb),
                                tb[3].max(base[3] + sh.dy + sb),
                            ];
                            shadow_pad = shadow_pad
                                .max(sh.blur.ceil().max(sh.dx.abs()).max(sh.dy.abs()) + 1.0);
                        }
                    }
                    if cur_xf.is_none() {
                        let est_lines = (est_width_paint(text, *font_size) / wrap_at.max(1.0))
                            .ceil()
                            .max(1.0);
                        if lines > est_lines {
                            self.out.underest_texts.push((
                                tb[0],
                                tb[2],
                                *y + est_lines * lh + shadow_pad,
                                *y + lines * lh + shadow_pad,
                            ));
                        }
                    }
                    let b = map_and_clip(tb, cur_xf, cur_clip);
                    self.record_half(cur_xf, b, *x, *y);
                    b
                }
            }
        };

        if cur_xf.is_some()
            && let Some(b) = bounds
        {
            self.out.affine_bounds.push(b);
        }
        (h.finish(), bounds)
    }
}

fn analyze_items(items: &[PaintItem]) -> ItemAnalysis {
    let mut ctx = AnalyzeCtx::default();
    ctx.out.entries = Vec::with_capacity(items.len());
    for it in items {
        let e = ctx.visit(it);
        ctx.out.entries.push(e);
    }
    ctx.out
}

fn entry_eq(a: &(u64, Option<[f32; 4]>), b: &(u64, Option<[f32; 4]>)) -> bool {
    a.0 == b.0
        && match (a.1, b.1) {
            (None, None) => true,
            (Some(ra), Some(rb)) => (0..4).all(|i| canon_f32_bits(ra[i]) == canon_f32_bits(rb[i])),
            _ => false,
        }
}

fn rects_intersect_u32(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

fn rasterize_region(
    items: &[PaintItem],
    rect: [u32; 4],
    stamp: &FrameStamp,
    reuse: Option<Vec<u8>>,
) -> Vec<u8> {
    let (w, h) = ((rect[2] - rect[0]) as usize, (rect[3] - rect[1]) as usize);
    let mut canvas = diting_layout::paint::Canvas::new_filled_reusing(
        reuse.unwrap_or_default(),
        w,
        h,
        stamp.canvas_bg,
    );
    let fonts = diting_layout::diting_fonts::font_book();
    let ox = stamp.dx + rect[0] as f32;
    let oy = stamp.dy + rect[1] as f32;
    #[cfg(feature = "gpu")]
    let painted = diting_gpu::execute_band_gpu(items, &fonts, &mut canvas, ox, oy);
    #[cfg(not(feature = "gpu"))]
    let painted = false;
    if !painted {
        #[cfg(feature = "gpu")]
        let mat = crate::ops::canvas::materialize_gpu_canvas_items(items);
        #[cfg(feature = "gpu")]
        let cpu_items = mat.as_deref().unwrap_or(items);
        #[cfg(not(feature = "gpu"))]
        let cpu_items = items;
        diting_layout::paint::execute_band_parallel(cpu_items, &fonts, &mut canvas, ox, oy);
    }
    canvas.data
}

fn crop_rgba(
    src: &[u8],
    src_w: usize,
    off_x: usize,
    off_y: usize,
    dst_w: usize,
    dst_h: usize,
) -> Vec<u8> {
    let mut out = vec![0u8; dst_w * dst_h * 4];
    let (src_stride, dst_stride) = (src_w * 4, dst_w * 4);
    for row in 0..dst_h {
        let s = (off_y + row) * src_stride + off_x * 4;
        let d = row * dst_stride;
        out[d..d + dst_stride].copy_from_slice(&src[s..s + dst_stride]);
    }
    out
}

fn propagate_backdrop_rect(
    target: &mut [u32; 4],
    bf_rects: &[([u32; 4], [u32; 4])],
    expand_to_sample: bool,
) {
    let mut visited = vec![false; bf_rects.len()];
    let mut grew = true;
    while grew {
        grew = false;
        for (i, &(vbox, sample)) in bf_rects.iter().enumerate() {
            let (trigger, add) = if expand_to_sample {
                (vbox, sample)
            } else {
                (sample, vbox)
            };
            if !visited[i] && rects_intersect_u32(*target, trigger) {
                visited[i] = true;
                *target = [
                    target[0].min(add[0]),
                    target[1].min(add[1]),
                    target[2].max(add[2]),
                    target[3].max(add[3]),
                ];
                grew = true;
            }
        }
    }
}

fn collect_backdrop_rects(
    backdrop_filters: &[([f32; 4], f32)],
    dx: f32,
    dy: f32,
    vp: (u32, u32),
) -> Vec<([u32; 4], [u32; 4])> {
    let (fw, fh) = (i64::from(vp.0), i64::from(vp.1));
    backdrop_filters
        .iter()
        .filter_map(|&(bf, blur)| {
            let pad = (blur.min(MAX_SHADOW_BLUR) * 3.0).ceil() as i64;
            let b = [
                (bf[0] - dx).floor() as i64,
                (bf[1] - dy).floor() as i64,
                (bf[2] - dx).ceil() as i64,
                (bf[3] - dy).ceil() as i64,
            ];
            let clamp = |v: [i64; 4]| {
                [
                    v[0].clamp(0, fw) as u32,
                    v[1].clamp(0, fh) as u32,
                    v[2].clamp(0, fw) as u32,
                    v[3].clamp(0, fh) as u32,
                ]
            };
            let vbox = clamp(b);
            (vbox[2] > vbox[0] && vbox[3] > vbox[1]).then(|| {
                let sample = clamp([
                    b[0].saturating_sub(pad),
                    b[1].saturating_sub(pad),
                    b[2].saturating_add(pad),
                    b[3].saturating_add(pad),
                ]);
                (vbox, sample)
            })
        })
        .collect()
}

fn compute_raster_rect(
    dirty: [u32; 4],
    bf_rects: &[([u32; 4], [u32; 4])],
    analysis: &ItemAnalysis,
    stamp: &FrameStamp,
) -> [u32; 4] {
    let mut r = dirty;
    let (dx, dy) = (stamp.dx, stamp.dy);
    propagate_backdrop_rect(&mut r, bf_rects, true);

    if dx.fract() != 0.0 || dy.fract() != 0.0 {
        r[0] = 0;
        r[1] = 0;
    } else {
        for &(pb, hx, hy) in &analysis.half_px_items {
            if !rects_intersect_u32(r, page_to_vp_u32(pb, dx, dy, stamp.viewport)) {
                continue;
            }
            if let Some(x) = hx
                && x - dx >= 0.0
                && x - dx < r[0] as f32
            {
                r[0] = r[0].min((x - dx).floor().max(0.0) as u32);
            }
            if let Some(y) = hy
                && y - dy >= 0.0
                && y - dy < r[1] as f32
            {
                r[1] = r[1].min((y - dy).floor().max(0.0) as u32);
            }
        }
        if (r[0] > 0 || r[1] > 0)
            && analysis
                .affine_bounds
                .iter()
                .any(|&pb| rects_intersect_u32(r, page_to_vp_u32(pb, dx, dy, stamp.viewport)))
        {
            r[0] = 0;
            r[1] = 0;
        }
    }

    while !analysis.underest_texts.is_empty() && r[1] > 0 {
        let prev_y0 = r[1];
        let (x0, x1, y0) = (dx + r[0] as f32, dx + r[2] as f32, dy + r[1] as f32);
        for &(tx0, tx1, eb, rb) in &analysis.underest_texts {
            if tx1 > x0 && tx0 < x1 && y0 >= eb && y0 < rb {
                r[1] = r[1].min(((eb - dy).floor() - 1.0).max(0.0) as u32);
            }
        }
        if r[1] == prev_y0 {
            break;
        }
    }
    r
}

fn rasterize_dirty_rect(
    items: &[PaintItem],
    dirty: [u32; 4],
    bf_rects: &[([u32; 4], [u32; 4])],
    analysis: &ItemAnalysis,
    stamp: &FrameStamp,
    reuse: Option<Vec<u8>>,
) -> Vec<u8> {
    let dirty_w = (dirty[2] - dirty[0]) as usize;
    let dirty_h = (dirty[3] - dirty[1]) as usize;
    let raster = compute_raster_rect(dirty, bf_rects, analysis, stamp);
    #[cfg(feature = "gpu")]
    if raster != dirty {
        let fonts = diting_layout::diting_fonts::font_book();
        if let Some(mut batched) = diting_gpu::execute_band_gpu_batch(
            items,
            &fonts,
            stamp.canvas_bg,
            stamp.dx,
            stamp.dy,
            &[diting_gpu::DirtyRegionJob { dirty, raster }],
        ) && let Some(rgba) = batched.pop()
        {
            return rgba;
        }
    }
    let raw = rasterize_region(items, raster, stamp, reuse);
    if raster == dirty {
        raw
    } else {
        let (rw, ox, oy) = (
            (raster[2] - raster[0]) as usize,
            (dirty[0] - raster[0]) as usize,
            (dirty[1] - raster[1]) as usize,
        );
        crop_rgba(&raw, rw, ox, oy, dirty_w, dirty_h)
    }
}

fn render_full_or_gpu_resident(
    items: &[PaintItem],
    full_rect: [u32; 4],
    stamp: &FrameStamp,
    state: &mut BandDiffState,
) -> BandDirtyKind {
    #[cfg(feature = "gpu")]
    if let Some(sid) = state.gpu_surface {
        let fonts = diting_layout::diting_fonts::font_book();
        if diting_gpu::surface_render_full(
            sid,
            full_rect[2],
            full_rect[3],
            items,
            &fonts,
            stamp.canvas_bg,
            stamp.dx,
            stamp.dy,
            false,
        )
        .is_some()
        {
            return BandDirtyKind::GpuResident {
                dirty_rects: vec![full_rect],
            };
        }
    }
    let reuse = state.rgba_pool.take();
    BandDirtyKind::Full {
        rgba: rasterize_region(items, full_rect, stamp, reuse),
    }
}

fn diff_and_rasterize(
    items: &[PaintItem],
    analysis: &ItemAnalysis,
    stamp: &FrameStamp,
    state: &mut BandDiffState,
) -> BandDirtyKind {
    let (full_w, full_h) = stamp.viewport;
    let full_rect = [0, 0, full_w, full_h];
    let Some(prev_stamp) = state.stamp else {
        return render_full_or_gpu_resident(items, full_rect, stamp, state);
    };
    if prev_stamp.viewport != stamp.viewport
        || prev_stamp.canvas_bg != stamp.canvas_bg
        || prev_stamp.realm_gen != stamp.realm_gen
        || state.has_blend
        || analysis.has_blend
        || stamp.dx != prev_stamp.dx
        || stamp.dy != prev_stamp.dy
    {
        return render_full_or_gpu_resident(items, full_rect, stamp, state);
    }

    let (prev, new) = (&state.item_entries, &analysis.entries);
    let min_len = prev.len().min(new.len());
    let mut prefix = 0usize;
    while prefix < min_len && entry_eq(&prev[prefix], &new[prefix]) {
        prefix += 1;
    }
    if prefix == prev.len() && prefix == new.len() {
        return BandDirtyKind::Unchanged;
    }
    let mut suffix = 0usize;
    while prefix + suffix < min_len
        && entry_eq(&prev[prev.len() - 1 - suffix], &new[new.len() - 1 - suffix])
    {
        suffix += 1;
    }

    let mut raw_rects = multi_rect::collect_changed_viewport_rects(
        prev,
        new,
        prefix,
        suffix,
        stamp.dx,
        stamp.dy,
        stamp.viewport,
        AA_MARGIN,
    );
    if raw_rects.is_empty() {
        return BandDirtyKind::Unchanged;
    }

    let bf_rects = collect_backdrop_rects(
        &analysis.backdrop_filters,
        stamp.dx,
        stamp.dy,
        stamp.viewport,
    );
    if !bf_rects.is_empty() {
        for r in &mut raw_rects {
            propagate_backdrop_rect(r, &bf_rects, false);
        }
    }
    let mut dirty_rects = multi_rect::coalesce_dirty_rects(raw_rects, multi_rect::MAX_DIRTY_RECTS);
    if !bf_rects.is_empty() && dirty_rects.len() > 1 {
        let mut expanded = false;
        for r in &mut dirty_rects {
            let before = *r;
            propagate_backdrop_rect(r, &bf_rects, false);
            if *r != before {
                expanded = true;
            }
        }
        if expanded {
            dirty_rects =
                multi_rect::coalesce_dirty_rects(dirty_rects, multi_rect::MAX_DIRTY_RECTS);
        }
    }
    if dirty_rects.is_empty() {
        return BandDirtyKind::Unchanged;
    }

    let total_dirty_area: u64 = dirty_rects.iter().copied().map(multi_rect::rect_area).sum();
    if total_dirty_area * 10 >= u64::from(full_w) * u64::from(full_h) * 7 {
        return render_full_or_gpu_resident(items, full_rect, stamp, state);
    }

    #[cfg(feature = "gpu")]
    if let Some(sid) = state.gpu_surface {
        let jobs: Vec<diting_gpu::DirtyRegionJob> = dirty_rects
            .iter()
            .map(|&dirty| diting_gpu::DirtyRegionJob {
                dirty,
                raster: compute_raster_rect(dirty, &bf_rects, analysis, stamp),
            })
            .collect();
        let fonts = diting_layout::diting_fonts::font_book();
        if diting_gpu::surface_apply_dirty_rects(
            sid,
            full_w,
            full_h,
            items,
            &fonts,
            stamp.canvas_bg,
            stamp.dx,
            stamp.dy,
            &jobs,
            false,
        )
        .is_some()
        {
            return BandDirtyKind::GpuResident { dirty_rects };
        }
    }

    if dirty_rects.len() == 1 {
        let dirty = dirty_rects[0];
        let reuse = state.rgba_pool.take();
        let rgba = rasterize_dirty_rect(items, dirty, &bf_rects, analysis, stamp, reuse);
        return BandDirtyKind::SubRect {
            x: dirty[0],
            y: dirty[1],
            w: dirty[2] - dirty[0],
            h: dirty[3] - dirty[1],
            rgba,
        };
    }

    #[cfg(feature = "gpu")]
    {
        let jobs: Vec<diting_gpu::DirtyRegionJob> = dirty_rects
            .iter()
            .map(|&dirty| diting_gpu::DirtyRegionJob {
                dirty,
                raster: compute_raster_rect(dirty, &bf_rects, analysis, stamp),
            })
            .collect();
        let fonts = diting_layout::diting_fonts::font_book();
        if let Some(rgba_list) = diting_gpu::execute_band_gpu_batch(
            items,
            &fonts,
            stamp.canvas_bg,
            stamp.dx,
            stamp.dy,
            &jobs,
        ) && rgba_list.len() == dirty_rects.len()
        {
            let rects = dirty_rects
                .into_iter()
                .zip(rgba_list)
                .map(|(dirty, rgba)| DirtyStrip {
                    x: dirty[0],
                    y: dirty[1],
                    w: dirty[2] - dirty[0],
                    h: dirty[3] - dirty[1],
                    rgba,
                })
                .collect();
            return BandDirtyKind::SubRects { rects };
        }
    }

    let raster_one = |dirty: [u32; 4]| DirtyStrip {
        x: dirty[0],
        y: dirty[1],
        w: dirty[2] - dirty[0],
        h: dirty[3] - dirty[1],
        rgba: rasterize_dirty_rect(items, dirty, &bf_rects, analysis, stamp, None),
    };
    let rects = if total_dirty_area >= 48_000 {
        diting_layout::paint::parallel_map_ordered(dirty_rects, raster_one)
    } else {
        dirty_rects.into_iter().map(raster_one).collect()
    };
    BandDirtyKind::SubRects { rects }
}

/// Compute a differential viewport-band frame against `state`, guaranteeing
/// 100% byte-for-byte identical composite pixels to [`super::band_frame`].
pub fn band_frame_diff(
    gs: &JsState,
    scroll_x: f32,
    scroll_y: f32,
    viewport: (f32, f32),
    state: &mut BandDiffState,
) -> Option<(BandDirtyFrame, Vec<String>)> {
    let dom = gs.dom.as_ref()?;
    let clamp_dim = |d: f32| if d.is_finite() { d.max(1.0) } else { 1.0 }.min(MAX_BAND);
    let (vw, vh) = (clamp_dim(viewport.0), clamp_dim(viewport.1));
    let (full_w, full_h) = (vw as u32, vh as u32);

    let dom_epoch = ensure_paint_layout_run(gs, dom, dom.layout_epoch());
    let layout_rev = gs.observe_layout_rev();
    let scroll_gen = dom.scroll_gen();
    let realm_gen = gs.realm_gen.get();
    let sticky_map = sticky_shifts(gs, dom);

    let guard = gs.layout_cache.borrow();
    let (_, (rects, _, styles, base_items, _, sticky_spans, scroller_spans)) =
        guard.as_ref().filter(|(e, _)| *e == dom_epoch)?;

    let root = dom
        .query_selector_all("html")
        .ok()
        .and_then(|v| v.into_iter().next())
        .or_else(|| {
            dom.query_selector_all("body")
                .ok()
                .and_then(|v| v.into_iter().next())
        });
    let content_size =
        compute_scrollable_extent(dom, rects, styles, base_items, root, (vw, vh), true);
    let (dx, dy) = clamp_scroll_offset(
        styles,
        root,
        (vw, vh),
        content_size,
        (scroll_x, scroll_y),
        true,
    );
    let missing = collect_missing_band_images(gs, dom, vw);
    let canvas_bg = compute_canvas_bg(dom, root, styles);

    let has_fixed_or_sticky = !sticky_spans.is_empty()
        || styles.iter().any(|(&nid, st)| {
            st.position == Some(diting_css::PositionMode::Sticky)
                || (st.position == Some(diting_css::PositionMode::Fixed)
                    && root.is_none_or(|r| is_viewport_fixed(dom, styles, nid, r)))
        });

    let prepared = prepare_band_items(
        dom,
        rects,
        styles,
        base_items,
        sticky_spans,
        scroller_spans,
        &sticky_map,
        root,
        (vw, vh),
        content_size,
        (dx, dy),
        true,
    );
    let items = prepared.items();
    let viewport_span = prepared.viewport_span();

    let bar_inset = |on: bool, side: f32, dim: f32, full: u32| {
        if on && side > 0.0 {
            full.saturating_sub((dim - side).floor().max(0.0) as u32)
        } else {
            0
        }
    };
    let (viewport_bar_r, viewport_bar_b) = viewport_span
        .and_then(|_| {
            root.and_then(|r| styles.get(&r))
                .and_then(|st| st.used_scrollbar)
        })
        .map_or((0, 0), |u| {
            (
                bar_inset(u.vertical, u.right, vw, full_w),
                bar_inset(u.horizontal, u.bottom, vh, full_h),
            )
        });

    let stamp = FrameStamp {
        viewport: (full_w, full_h),
        dx,
        dy,
        content_size,
        canvas_bg,
        dom_epoch,
        layout_rev,
        scroll_gen,
        realm_gen,
        has_fixed_or_sticky,
        viewport_bar_r,
        viewport_bar_b,
    };

    if let Some(prev) = state.stamp
        && stamp.same_static_scene(&prev)
    {
        if dx == prev.dx && dy == prev.dy {
            drop(guard);
            return Some((stamp.frame(BandDirtyKind::Unchanged), missing));
        }
        if let Some(kind) =
            scroll_shift::try_scroll_shift(items, viewport_span, &stamp, &prev, state)
        {
            gs.band_paints.set(gs.band_paints.get() + 1);
            drop(guard);
            return Some((stamp.frame(kind), missing));
        }
    }

    let analysis = analyze_items(items);
    let kind = diff_and_rasterize(items, &analysis, &stamp, state);
    if !matches!(kind, BandDirtyKind::Unchanged) {
        gs.band_paints.set(gs.band_paints.get() + 1);
    }
    state.save(stamp, analysis);
    drop(guard);
    Some((stamp.frame(kind), missing))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::band::band_frame;

    fn make_state(html: &str, viewport: (f32, f32)) -> JsState {
        let mut gs = JsState {
            layout_policy: crate::LayoutPolicy::OnDemand,
            viewport,
            ..Default::default()
        };
        gs.dom = Some(diting_dom::parse_html(html));
        gs
    }

    fn blit_subrect(
        dst: &mut [u8],
        dst_w: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        src: &[u8],
    ) {
        for row in 0..h {
            let si = row * w * 4;
            let di = ((y + row) * dst_w + x) * 4;
            dst[di..di + w * 4].copy_from_slice(&src[si..si + w * 4]);
        }
    }

    fn apply_dirty_frame(buf: &mut Vec<u8>, frame: &BandDirtyFrame) {
        let (fw, fh) = (frame.full_width as usize, frame.full_height as usize);
        match &frame.kind {
            BandDirtyKind::Unchanged => {}
            BandDirtyKind::Full { rgba } => *buf = rgba.clone(),
            BandDirtyKind::SubRect { x, y, w, h, rgba } => {
                assert_eq!(rgba.len(), (*w as usize) * (*h as usize) * 4);
                blit_subrect(
                    buf,
                    fw,
                    *x as usize,
                    *y as usize,
                    *w as usize,
                    *h as usize,
                    rgba,
                );
            }
            BandDirtyKind::SubRects { rects } => {
                for r in rects {
                    assert_eq!(r.rgba.len(), (r.w as usize) * (r.h as usize) * 4);
                    blit_subrect(
                        buf,
                        fw,
                        r.x as usize,
                        r.y as usize,
                        r.w as usize,
                        r.h as usize,
                        &r.rgba,
                    );
                }
            }
            BandDirtyKind::ScrollShift {
                shift_x,
                shift_y,
                strips,
            } => {
                let mut shifted = vec![0u8; fw * fh * 4];
                for dst_y in 0..fh {
                    let src_y = dst_y as i64 - i64::from(*shift_y);
                    if src_y < 0 || src_y >= fh as i64 {
                        continue;
                    }
                    for dst_x in 0..fw {
                        let src_x = dst_x as i64 - i64::from(*shift_x);
                        if src_x < 0 || src_x >= fw as i64 {
                            continue;
                        }
                        let si = (src_y as usize * fw + src_x as usize) * 4;
                        let di = (dst_y * fw + dst_x) * 4;
                        shifted[di..di + 4].copy_from_slice(&buf[si..si + 4]);
                    }
                }
                for strip in strips {
                    assert_eq!(
                        strip.rgba.len(),
                        (strip.w as usize) * (strip.h as usize) * 4
                    );
                    blit_subrect(
                        &mut shifted,
                        fw,
                        strip.x as usize,
                        strip.y as usize,
                        strip.w as usize,
                        strip.h as usize,
                        &strip.rgba,
                    );
                }
                *buf = shifted;
            }
            BandDirtyKind::GpuResident { .. } => {
                unreachable!("CPU apply_dirty_frame does not attach a GpuSurfaceId")
            }
        }
    }

    #[test]
    fn band_frame_diff_returns_unchanged_on_identical_second_frame() {
        let vp = (320.0, 240.0);
        let gs = make_state(
            "<html><body style='margin:0;background:#f0f4f8'>\
             <div style='width:200px;height:80px;background:#2563eb;color:#fff;padding:12px'>Hello World</div>\
             </body></html>",
            vp,
        );
        let mut diff_state = BandDiffState::default();

        let (f1, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("frame 1");
        let (full1, _) = band_frame(&gs, 0.0, 0.0, vp).expect("full frame 1");
        match &f1.kind {
            BandDirtyKind::Full { rgba } => assert_eq!(rgba, &full1.rgba),
            other => panic!("expected Full on first frame, got {other:?}"),
        }

        let paints_before = gs.band_paints.get();
        let (f2, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("frame 2");
        assert_eq!(f2.kind, BandDirtyKind::Unchanged);
        assert_eq!(
            gs.band_paints.get(),
            paints_before,
            "Unchanged frame must skip rasterization completely"
        );

        diff_state.reset();
        let (f3, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("frame 3");
        match &f3.kind {
            BandDirtyKind::Full { rgba } => assert_eq!(rgba, &full1.rgba),
            other => panic!("expected Full after reset(), got {other:?}"),
        }
    }

    #[test]
    fn band_frame_diff_partial_dom_mutation_produces_tight_subrect_byte_identical_to_full_paint() {
        let vp = (460.0, 460.0);
        let mut html = String::from(
            "<html><head><style>\
             body { margin: 0; background: #ffffff; }\
             .grid { display: grid; grid-template-columns: repeat(9, 48px); grid-template-rows: repeat(9, 48px); padding: 14px; }\
             .cell { width: 48px; height: 48px; box-sizing: border-box; border: 1px solid #cbd5e1;\
                     display: flex; align-items: center; justify-content: center;\
                     font-size: 20px; color: #0f172a; background: #f8fafc; }\
             </style></head><body><div class='grid'>",
        );
        for r in 0..9 {
            for c in 0..9 {
                let n = (r * 3 + c) % 9 + 1;
                html.push_str(&format!("<div id='c-{r}-{c}' class='cell'>{n}</div>"));
            }
        }
        html.push_str("</div></body></html>");

        let gs = make_state(&html, vp);
        let mut diff_state = BandDiffState::default();
        let mut composite = Vec::new();

        let (f1, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("frame 1");
        assert!(matches!(f1.kind, BandDirtyKind::Full { .. }));
        apply_dirty_frame(&mut composite, &f1);

        {
            let dom = gs.dom.as_ref().unwrap();
            let cell = dom.get_element_by_id("c-4-4").expect("cell c-4-4");
            dom.set_attribute_noted(cell, "style", "background:#fde047;color:#b91c1c");
            let mut detached = Vec::new();
            assert!(
                dom.set_element_text_single_borrow(cell, "9", &|_| false, true, &mut detached)
                    .is_some()
            );
            gs.drop_layout();
        }

        let (f2, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("frame 2");
        let (w, h) = match &f2.kind {
            BandDirtyKind::SubRect { w, h, .. } => (*w, *h),
            other => panic!("expected SubRect for single-cell mutation, got {other:?}"),
        };
        let sub_area = u64::from(w) * u64::from(h);
        let full_area = u64::from(f2.full_width) * u64::from(f2.full_height);
        assert!(
            sub_area * 100 < full_area * 15,
            "SubRect area ({w}x{h} = {sub_area}) must be < 15% of viewport ({full_area})"
        );

        apply_dirty_frame(&mut composite, &f2);
        let (full2, _) = band_frame(&gs, 0.0, 0.0, vp).expect("fresh full frame 2");
        assert_eq!(
            composite, full2.rgba,
            "patched SubRect composite must be byte-for-byte identical to fresh full band_frame"
        );
    }

    #[test]
    fn band_frame_diff_backdrop_filter_blur_subrect_matches_full_paint_byte_for_byte() {
        let vp = (520.0, 420.0);
        let html = "<html><head><style>\
            body { margin: 0; background: #1e293b; }\
            .bg-left { position: absolute; left: 20px; top: 20px; width: 120px; height: 140px; background: #ef4444; }\
            .bg-mid { position: absolute; left: 140px; top: 20px; width: 120px; height: 140px; background: #3b82f6; }\
            .bg-far { position: absolute; left: 320px; top: 240px; width: 160px; height: 140px; background: #10b981; }\
            .probe { position: absolute; left: 90px; top: 60px; width: 40px; height: 40px; background: #facc15; }\
            .halo-probe { position: absolute; left: 225px; top: 70px; width: 30px; height: 30px; background: #a855f7; }\
            .glass { position: absolute; left: 60px; top: 50px; width: 150px; height: 110px;\
                     border-radius: 16px; backdrop-filter: blur(10px); background: rgba(255,255,255,0.22); }\
            </style></head><body>\
            <div class='bg-left'></div>\
            <div class='bg-mid'></div>\
            <div class='bg-far'></div>\
            <div id='probe' class='probe'></div>\
            <div id='halo' class='halo-probe'></div>\
            <div class='glass'></div>\
            </body></html>";

        let gs = make_state(html, vp);
        let mut diff_state = BandDiffState::default();
        let mut composite = Vec::new();

        let (f1, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("frame 1");
        assert!(matches!(f1.kind, BandDirtyKind::Full { .. }));
        apply_dirty_frame(&mut composite, &f1);

        {
            let dom = gs.dom.as_ref().unwrap();
            let probe = dom.get_element_by_id("probe").expect("probe");
            dom.set_attribute_noted(probe, "style", "background:#22c55e");
            gs.drop_layout();
        }
        let (f2, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("frame 2");
        assert!(matches!(f2.kind, BandDirtyKind::SubRect { .. }));
        apply_dirty_frame(&mut composite, &f2);
        let (full2, _) = band_frame(&gs, 0.0, 0.0, vp).expect("full 2");
        assert_eq!(composite, full2.rgba);

        {
            let dom = gs.dom.as_ref().unwrap();
            let halo = dom.get_element_by_id("halo").expect("halo");
            dom.set_attribute_noted(halo, "style", "background:#fb923c");
            gs.drop_layout();
        }
        let (f3, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("frame 3");
        assert!(matches!(f3.kind, BandDirtyKind::SubRect { .. }));
        apply_dirty_frame(&mut composite, &f3);
        let (full3, _) = band_frame(&gs, 0.0, 0.0, vp).expect("full 3");
        assert_eq!(composite, full3.rgba);
    }

    #[test]
    fn band_frame_diff_root_scroll_returns_scroll_shift_and_matches_full_paint_byte_for_byte() {
        let vp = (360.0, 280.0);
        let mut html = String::from(
            "<html><head><style>\
             body { margin: 0; background: #ffffff; }\
             .row { height: 60px; box-sizing: border-box; border-bottom: 2px solid #94a3b8;\
                    padding: 12px 16px; font-size: 18px; color: #0f172a; }\
             </style></head><body>",
        );
        let colors = [
            "#fee2e2", "#ffedd5", "#fef9c3", "#dcfce7", "#dbeafe", "#ede9fe",
        ];
        for i in 0..24 {
            let bg = colors[i % colors.len()];
            html.push_str(&format!(
                "<div id='row-{i}' class='row' style='background:{bg}'>Row item #{i}</div>"
            ));
        }
        html.push_str("</body></html>");

        {
            let gs = make_state(&html, vp);
            gs.scrollbars_hidden.set(true);
            let mut diff_state = BandDiffState::default();
            let mut composite = Vec::new();

            let (f1, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("frame 1");
            assert!(matches!(f1.kind, BandDirtyKind::Full { .. }));
            apply_dirty_frame(&mut composite, &f1);

            let (f2, _) = band_frame_diff(&gs, 0.0, 40.0, vp, &mut diff_state).expect("frame 2");
            match &f2.kind {
                BandDirtyKind::ScrollShift {
                    shift_x,
                    shift_y,
                    strips,
                } => {
                    assert_eq!((*shift_x, *shift_y), (0, -40));
                    assert_eq!(strips.len(), 1);
                    assert_eq!(
                        (strips[0].x, strips[0].y, strips[0].w, strips[0].h),
                        (0, 240, 360, 40)
                    );
                }
                other => panic!("expected ScrollShift on root scroll down, got {other:?}"),
            }
            apply_dirty_frame(&mut composite, &f2);
            let (full2, _) = band_frame(&gs, 0.0, 40.0, vp).expect("full 2");
            assert_eq!(composite, full2.rgba);

            let (f3, _) = band_frame_diff(&gs, 0.0, 15.0, vp, &mut diff_state).expect("frame 3");
            match &f3.kind {
                BandDirtyKind::ScrollShift {
                    shift_x,
                    shift_y,
                    strips,
                } => {
                    assert_eq!((*shift_x, *shift_y), (0, 25));
                    assert_eq!(strips.len(), 1);
                    assert_eq!(
                        (strips[0].x, strips[0].y, strips[0].w, strips[0].h),
                        (0, 0, 360, 25)
                    );
                }
                other => panic!("expected ScrollShift on root scroll up, got {other:?}"),
            }
            apply_dirty_frame(&mut composite, &f3);
            let (full3, _) = band_frame(&gs, 0.0, 15.0, vp).expect("full 3");
            assert_eq!(composite, full3.rgba);
        }

        {
            let gs = make_state(&html, vp);
            let mut diff_state = BandDiffState::default();
            let mut composite = Vec::new();

            let (f1, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("frame 1");
            apply_dirty_frame(&mut composite, &f1);

            let (f2, _) = band_frame_diff(&gs, 0.0, 50.0, vp, &mut diff_state).expect("frame 2");
            assert!(matches!(
                f2.kind,
                BandDirtyKind::ScrollShift {
                    shift_x: 0,
                    shift_y: -50,
                    ..
                }
            ));
            apply_dirty_frame(&mut composite, &f2);
            let (full2, _) = band_frame(&gs, 0.0, 50.0, vp).expect("full 2");
            assert_eq!(composite, full2.rgba);

            {
                let dom = gs.dom.as_ref().unwrap();
                let row2 = dom.get_element_by_id("row-2").expect("row-2");
                dom.set_attribute_noted(row2, "style", "background:#38bdf8");
                gs.drop_layout();
            }
            let (f3, _) = band_frame_diff(&gs, 0.0, 50.0, vp, &mut diff_state).expect("frame 3");
            assert!(matches!(f3.kind, BandDirtyKind::SubRect { .. }));
            apply_dirty_frame(&mut composite, &f3);
            let (full3, _) = band_frame(&gs, 0.0, 50.0, vp).expect("full 3");
            assert_eq!(composite, full3.rgba);
        }
    }

    #[test]
    fn band_frame_diff_box_shadow_offscreen_and_transform_match_full_paint() {
        let vp = (400.0, 320.0);
        let html = "<html><head><style>\
            body { margin: 0; background: #fff; }\
            .card { position: absolute; left: 40px; top: 40px; width: 90px; height: 60px;\
                    background: #3b82f6; box-shadow: 6px 8px 12px 4px rgba(0,0,0,0.45); }\
            .rot { position: absolute; left: 220px; top: 60px; width: 60px; height: 60px;\
                   background: #f97316; transform: rotate(20deg); }\
            .offscreen { position: absolute; left: 20px; top: 600px; width: 100px; height: 50px; background: #ef4444; }\
            </style></head><body>\
            <div id='card' class='card'></div>\
            <div id='rot' class='rot'></div>\
            <div id='off' class='offscreen'></div>\
            </body></html>";
        let gs = make_state(html, vp);
        gs.scrollbars_hidden.set(true);
        let mut diff_state = BandDiffState::default();
        let mut composite = Vec::new();

        let (f1, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("f1");
        apply_dirty_frame(&mut composite, &f1);

        {
            let dom = gs.dom.as_ref().unwrap();
            let off = dom.get_element_by_id("off").expect("off");
            dom.set_attribute_noted(off, "style", "background:#10b981");
            gs.drop_layout();
        }
        let (f_off, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("f_off");
        assert_eq!(f_off.kind, BandDirtyKind::Unchanged);

        {
            let dom = gs.dom.as_ref().unwrap();
            let card = dom.get_element_by_id("card").expect("card");
            dom.set_attribute_noted(
                card,
                "style",
                "box-shadow: 10px 12px 16px 6px rgba(220,38,38,0.6)",
            );
            gs.drop_layout();
        }
        let (f_sh, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("f_sh");
        assert!(matches!(f_sh.kind, BandDirtyKind::SubRect { .. }));
        apply_dirty_frame(&mut composite, &f_sh);
        let (full_sh, _) = band_frame(&gs, 0.0, 0.0, vp).expect("full_sh");
        assert_eq!(composite, full_sh.rgba);

        {
            let dom = gs.dom.as_ref().unwrap();
            let rot = dom.get_element_by_id("rot").expect("rot");
            dom.set_attribute_noted(rot, "style", "transform: rotate(45deg); background:#8b5cf6");
            gs.drop_layout();
        }
        let (f_rot, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("f_rot");
        assert!(matches!(f_rot.kind, BandDirtyKind::SubRect { .. }));
        apply_dirty_frame(&mut composite, &f_rot);
        let (full_rot, _) = band_frame(&gs, 0.0, 0.0, vp).expect("full_rot");
        assert_eq!(composite, full_rot.rgba);
    }

    #[test]
    fn band_frame_diff_distant_hud_and_sprite_emit_disjoint_subrects_not_giant_union() {
        let html = "<!doctype html><html><head><style>\
            *{margin:0;padding:0;box-sizing:border-box}\
            body{width:400px;height:1000px;background:#0b1020;position:relative}\
            #score{position:absolute;left:220px;top:24px;width:90px;height:36px;color:#fff;font-size:24px}\
            #road{position:absolute;left:40px;top:100px;width:320px;height:820px;background:#1e293b}\
            #car{position:absolute;left:200px;top:760px;width:64px;height:110px;background:#38bdf8}\
            </style></head><body>\
            <div id='score'>0010</div>\
            <div id='road'></div>\
            <div id='car'></div>\
            </body></html>";
        let vp = (400.0, 1000.0);
        let gs = make_state(html, vp);
        let mut diff_state = BandDiffState::default();
        let mut composite = Vec::new();

        let (f1, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("f1");
        assert!(matches!(f1.kind, BandDirtyKind::Full { .. }));
        apply_dirty_frame(&mut composite, &f1);

        {
            let dom = gs.dom.as_ref().unwrap();
            let score = dom.get_element_by_id("score").unwrap();
            let car = dom.get_element_by_id("car").unwrap();
            let mut detached = Vec::new();
            dom.set_element_text_single_borrow(score, "0020", &|_| false, true, &mut detached);
            dom.set_attribute_noted(car, "style", "left:212px;top:740px");
            gs.drop_layout();
        }
        let (f2, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("f2");
        let (count, total_area) = match &f2.kind {
            BandDirtyKind::SubRects { rects } => {
                let area: u64 = rects.iter().map(|r| u64::from(r.w) * u64::from(r.h)).sum();
                (rects.len(), area)
            }
            other => panic!("expected SubRects for distant top HUD + bottom car, got {other:?}"),
        };
        assert_eq!(count, 2, "expected 2 tight disjoint dirty rects");
        assert!(
            total_area < 40_000,
            "multi-dirty-rects area should stay tiny (<40k px), got {total_area}"
        );
        apply_dirty_frame(&mut composite, &f2);
        let (full2, _) = band_frame(&gs, 0.0, 0.0, vp).expect("full2");
        assert_eq!(composite, full2.rgba);
    }

    #[cfg(feature = "gpu")]
    #[test]
    fn band_frame_diff_zero_copy_gpu_surface_full_patch_and_scroll_match_cpu() {
        if !diting_gpu::gpu_info().available {
            return;
        }
        let html = "<html><head><style>\
            body { margin:0; background:#101828; height:900px; position:relative; }\
            #hdr { position:absolute; left:16px; top:16px; width:160px; height:40px; background:#2563eb; border-radius:6px; }\
            #card { position:absolute; left:24px; top:120px; width:240px; height:240px; background:#22c55e; border-radius:12px; }\
            #foot { position:absolute; left:24px; top:420px; width:240px; height:180px; background:#f59e0b; }\
            </style></head><body>\
            <div id='hdr'></div><div id='card'></div><div id='foot'></div>\
            </body></html>";
        let vp = (320.0, 320.0);
        let gs = make_state(html, vp);
        let sid = diting_gpu::GpuSurfaceId::alloc();
        let mut diff_state = BandDiffState::default();
        diff_state.set_zero_copy_gpu_surface(Some(sid));

        // 1. Initial full frame renders straight to VRAM (zero readback).
        let (f1, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("f1");
        assert!(matches!(f1.kind, BandDirtyKind::GpuResident { .. }));
        let (w1, h1, gpu1) = diting_gpu::surface_readback_full(sid).expect("readback 1");
        let (cpu1, _) = band_frame(&gs, 0.0, 0.0, vp).expect("cpu1");
        assert_eq!((w1, h1), (320, 320));
        assert_eq!(
            gpu1, cpu1.rgba,
            "initial zero-copy GPU surface must match CPU"
        );

        // 2. Partial DOM mutation updates only the dirty rect in VRAM.
        {
            let dom = gs.dom.as_ref().unwrap();
            let hdr = dom.get_element_by_id("hdr").unwrap();
            dom.set_attribute_noted(hdr, "style", "background:#ef4444");
            gs.drop_layout();
        }
        let (f2, _) = band_frame_diff(&gs, 0.0, 0.0, vp, &mut diff_state).expect("f2");
        match &f2.kind {
            BandDirtyKind::GpuResident { dirty_rects } => {
                assert_eq!(dirty_rects.len(), 1);
                assert!(
                    dirty_rects[0][3] < 100,
                    "dirty rect should stay tight around #hdr"
                );
            }
            other => panic!("expected GpuResident patch, got {other:?}"),
        }
        let (_, _, gpu2) = diting_gpu::surface_readback_full(sid).expect("readback 2");
        let (cpu2, _) = band_frame(&gs, 0.0, 0.0, vp).expect("cpu2");
        assert_eq!(
            gpu2, cpu2.rgba,
            "patched zero-copy GPU surface must match CPU"
        );

        // 3. Root scroll shift shifts surviving VRAM pixels on GPU and paints only the bottom strip.
        let (f3, _) = band_frame_diff(&gs, 0.0, 80.0, vp, &mut diff_state).expect("f3");
        assert!(matches!(f3.kind, BandDirtyKind::GpuResident { .. }));
        let (_, _, gpu3) = diting_gpu::surface_readback_full(sid).expect("readback 3");
        let (cpu3, _) = band_frame(&gs, 0.0, 80.0, vp).expect("cpu3");
        assert_eq!(
            gpu3, cpu3.rgba,
            "scrolled zero-copy GPU surface must match CPU"
        );

        diting_gpu::destroy_gpu_surface(sid);
    }
}
