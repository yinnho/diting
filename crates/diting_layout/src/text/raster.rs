//! Glyph outline/bitmap rasterization, RGBA coverage colorization, and the
//! process-wide `RasterCache` for [`super::FontBook`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use diting_swash::GlyphId;
use diting_swash::scale::image::{Content, Image};
use diting_swash::scale::{Render, ScaleContext, Scaler, Source, StrikeWith};

use super::{
    FaceSel, FontBook, HanSlot, SHAPE_CTX, ScaledMetrics, Token, baseline_offset, greedy_wrap, han,
    tokens_of, truncate_tokens, wrap,
};

thread_local! {
    /// Reused across calls as swash's docs recommend (glyph outline raster state, batch 3b).
    static SCALE_CTX: RefCell<ScaleContext> = RefCell::new(ScaleContext::new());
}

/// Reset the current thread's swash outline `ScaleContext` so exited/idle
/// session threads drop cached glyph-scaling buffers.
pub(super) fn clear_scale_ctx() {
    SCALE_CTX.with(|ctx| {
        *ctx.borrow_mut() = ScaleContext::new();
    });
}

/// Glyphs whose swash raster panicked and was absorbed by [`render_guarded`].
pub(super) static SWASH_PANIC_FALLBACKS: AtomicU64 = AtomicU64::new(0);

fn render_guarded(render: &Render, scaler: &mut Scaler, gid: GlyphId) -> Option<Image> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render.render(scaler, gid))) {
        Ok(img) => img,
        Err(_) => {
            SWASH_PANIC_FALLBACKS.fetch_add(1, Ordering::Relaxed);
            None
        }
    }
}

impl FontBook {
    fn color_layer_for(
        &self,
        text: &str,
        bold: bool,
        mono: bool,
        han: Option<han::HanSlot>,
        width: usize,
        height: usize,
    ) -> Option<Vec<u8>> {
        if !self.has_fallbacks() || width == 0 || height == 0 {
            return None;
        }
        let uses_fallback = self
            .segments(text, bold, mono, han)
            .iter()
            .any(|(sel, _)| matches!(sel, FaceSel::Fallback(_)));
        uses_fallback.then(|| vec![0u8; width * height * 4])
    }

    /// Rasterize one line of `text` into an RGBA tile (batch 3b).
    #[allow(clippy::too_many_arguments)]
    pub fn rasterize(
        &self,
        text: &str,
        font_size: f32,
        bold: bool,
        color: [u8; 4],
        line_height: f32,
        mono: bool,
        han: Option<han::HanSlot>,
    ) -> Arc<TextRaster> {
        let key = RasterKey {
            fingerprint: self.fingerprint,
            kind: RasterKind::Line,
            text: text.into(),
            font_size_bits: font_size.to_bits(),
            bold,
            mono,
            color,
            line_height_bits: line_height.to_bits(),
            word_spacing_bits: 0.0f32.to_bits(),
            small_caps: false,
            han,
        };
        RasterCache::get_or_insert(key, || {
            self.rasterize_line_uncached(text, font_size, bold, color, line_height, mono, han)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn rasterize_line_uncached(
        &self,
        text: &str,
        font_size: f32,
        bold: bool,
        color: [u8; 4],
        line_height: f32,
        mono: bool,
        han: Option<han::HanSlot>,
    ) -> TextRaster {
        if !font_size.is_finite()
            || font_size <= 0.0
            || font_size > MAX_RASTER_FONT_SIZE
            || !line_height.is_finite()
        {
            return TextRaster {
                width: 0,
                height: 0,
                baseline: 0.0,
                top: 0.0,
                data: Vec::new(),
            };
        }
        let m = self.metrics(font_size, bold).unwrap_or(ScaledMetrics {
            ascent: font_size,
            descent: font_size * 0.2,
            line_gap: 0.0,
        });
        let baseline = baseline_offset(m.ascent, m.descent, line_height);
        let top = (baseline - m.ascent).floor() - 1.0;
        let bottom = (baseline + m.descent).ceil() + 1.0;
        let Some((width, height)) = glyph_tile_dims(
            self.advance_width(text, font_size, bold, mono, han),
            bottom - top,
        ) else {
            return TextRaster {
                width: 0,
                height: 0,
                baseline: 0.0,
                top: 0.0,
                data: Vec::new(),
            };
        };

        let mut alpha = vec![0u8; width * height];
        let mut layer = self.color_layer_for(text, bold, mono, han, width, height);
        self.blit_line(
            &mut alpha,
            layer.as_deref_mut(),
            width,
            height,
            text,
            font_size,
            bold,
            color,
            mono,
            han,
            0.0,
            baseline - top,
        );
        let data = colorize_layered(&alpha, layer.as_deref(), color);
        TextRaster {
            width,
            height,
            baseline: baseline - top,
            top,
            data,
        }
    }

    /// A wrapped, multi-line raster of a run (batch 4a).
    #[allow(clippy::too_many_arguments)]
    pub fn rasterize_wrapped(
        &self,
        text: &str,
        font_size: f32,
        bold: bool,
        color: [u8; 4],
        wrap_at: f32,
        line_height: f32,
        mono: bool,
        word_spacing: f32,
        truncate_at: Option<f32>,
        ws: diting_css::WhiteSpace,
        small_caps: bool,
        han: Option<han::HanSlot>,
        last_line_align: Option<diting_css::TextAlign>,
    ) -> Arc<TextRaster> {
        self.rasterize_wrapped_with(
            text,
            font_size,
            bold,
            color,
            wrap_at,
            line_height,
            mono,
            word_spacing,
            truncate_at,
            ws,
            None,
            small_caps,
            han,
            last_line_align,
        )
    }

    /// Same raster with the run's wrap tokens handed in pre-shaped.
    #[allow(clippy::too_many_arguments)]
    pub fn rasterize_wrapped_with(
        &self,
        text: &str,
        font_size: f32,
        bold: bool,
        color: [u8; 4],
        wrap_at: f32,
        line_height: f32,
        mono: bool,
        word_spacing: f32,
        truncate_at: Option<f32>,
        ws: diting_css::WhiteSpace,
        tokens: Option<std::sync::Arc<[Token]>>,
        small_caps: bool,
        han: Option<han::HanSlot>,
        last_line_align: Option<diting_css::TextAlign>,
    ) -> Arc<TextRaster> {
        let key = RasterKey {
            fingerprint: self.fingerprint,
            kind: RasterKind::Wrapped {
                wrap_at_bits: wrap_at.to_bits(),
                truncate_at_bits: truncate_at.unwrap_or(0.0).to_bits(),
                ws_bits: ws as u32,
                last_align: match last_line_align {
                    Some(diting_css::TextAlign::Center) => 1,
                    Some(diting_css::TextAlign::Right) => 2,
                    _ => 0,
                },
            },
            text: text.into(),
            font_size_bits: font_size.to_bits(),
            bold,
            mono,
            color,
            line_height_bits: line_height.to_bits(),
            word_spacing_bits: word_spacing.to_bits(),
            small_caps,
            han,
        };
        RasterCache::get_or_insert(key, || {
            self.rasterize_wrapped_uncached(
                text,
                font_size,
                bold,
                color,
                wrap_at,
                line_height,
                mono,
                word_spacing,
                truncate_at,
                ws,
                tokens.as_deref(),
                small_caps,
                han,
                last_line_align,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn rasterize_wrapped_uncached(
        &self,
        text: &str,
        font_size: f32,
        bold: bool,
        color: [u8; 4],
        wrap_at: f32,
        line_height: f32,
        mono: bool,
        word_spacing: f32,
        truncate_at: Option<f32>,
        ws: diting_css::WhiteSpace,
        pre_shaped: Option<&[Token]>,
        small_caps: bool,
        han: Option<han::HanSlot>,
        last_line_align: Option<diting_css::TextAlign>,
    ) -> TextRaster {
        let empty = || TextRaster {
            width: 0,
            height: 0,
            baseline: 0.0,
            top: 0.0,
            data: Vec::new(),
        };
        if text.trim().is_empty()
            || !font_size.is_finite()
            || font_size <= 0.0
            || font_size > MAX_RASTER_FONT_SIZE
            || !line_height.is_finite()
        {
            return empty();
        }
        let owned;
        let tokens = match pre_shaped {
            Some(t) => t,
            None => {
                owned = tokens_of(
                    text,
                    font_size,
                    bold,
                    self,
                    mono,
                    word_spacing,
                    ws,
                    small_caps,
                    han,
                );
                &owned
            }
        };
        let truncated;
        let tokens: &[Token] = match truncate_at.and_then(|limit| {
            truncate_tokens(
                tokens,
                limit,
                font_size,
                bold,
                self,
                mono,
                word_spacing,
                ws,
                han,
            )
        }) {
            Some((mut kept, marker)) => {
                kept.extend(marker);
                truncated = kept;
                &truncated
            }
            None => tokens,
        };
        let lines = greedy_wrap(tokens, Some(wrap_at.max(0.0)), ws);
        if lines.iter().all(|l| l.width <= 0.0) {
            return empty();
        }

        let m = self.metrics(font_size, bold).unwrap_or(ScaledMetrics {
            ascent: font_size,
            descent: font_size * 0.2,
            line_gap: 0.0,
        });
        let b0 = baseline_offset(m.ascent, m.descent, line_height);
        let baselines: Vec<f32> = (0..lines.len() as u32)
            .map(|i| (i as f32 * line_height).round() + b0)
            .collect();
        let top = (baselines[0] - m.ascent).floor() - 1.0;
        let bottom = (baselines[baselines.len() - 1] + m.descent).ceil() + 1.0;
        let Some((width, height)) = glyph_tile_dims(
            lines.iter().map(|l| l.width).fold(0.0, f32::max),
            bottom - top,
        ) else {
            return empty();
        };

        let mut alpha = vec![0u8; width * height];
        let mut layer = self.color_layer_for(
            &tokens.iter().map(|t| t.text.as_str()).collect::<String>(),
            bold,
            mono,
            han,
            width,
            height,
        );
        if word_spacing == 0.0 && tokens.iter().all(|t| t.scale == 1.0) {
            for (li, (line, baseline)) in lines.iter().zip(&baselines).enumerate() {
                if line.token_idx.is_empty() {
                    continue;
                }
                let last_pos = line.token_idx.len() - 1;
                let s: String = line
                    .token_idx
                    .iter()
                    .enumerate()
                    .filter_map(|(pos, &i)| {
                        let t = &tokens[i];
                        if t.is_shy {
                            (line.trailing_hyphen && pos == last_pos).then_some("-")
                        } else {
                            Some(t.text.as_str())
                        }
                    })
                    .collect();
                let off = wrap::last_line_offset(&lines, li, last_line_align);
                self.blit_line(
                    &mut alpha,
                    layer.as_deref_mut(),
                    width,
                    height,
                    &s,
                    font_size,
                    bold,
                    color,
                    mono,
                    han,
                    off,
                    baseline - top,
                );
            }
        } else {
            for (li, (line, baseline)) in lines.iter().zip(&baselines).enumerate() {
                let mut pen = wrap::last_line_offset(&lines, li, last_line_align);
                let last_pos = line.token_idx.len().saturating_sub(1);
                for (pos, &i) in line.token_idx.iter().enumerate() {
                    let t = &tokens[i];
                    if t.is_shy {
                        if line.trailing_hyphen && pos == last_pos {
                            self.blit_line(
                                &mut alpha,
                                layer.as_deref_mut(),
                                width,
                                height,
                                "-",
                                font_size * t.scale,
                                bold,
                                color,
                                mono,
                                han,
                                pen,
                                baseline - top,
                            );
                            pen += t.hyphen_width;
                        }
                        continue;
                    }
                    if !t.is_space {
                        self.blit_line(
                            &mut alpha,
                            layer.as_deref_mut(),
                            width,
                            height,
                            &t.text,
                            font_size * t.scale,
                            bold,
                            color,
                            mono,
                            han,
                            pen,
                            baseline - top,
                        );
                    }
                    pen += t.width;
                }
            }
        }
        let data = colorize_layered(&alpha, layer.as_deref(), color);
        TextRaster {
            width,
            height,
            baseline: baselines[0] - top,
            top,
            data,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_line(
        &self,
        alpha: &mut [u8],
        mut color_layer: Option<&mut [u8]>,
        width: usize,
        height: usize,
        text: &str,
        font_size: f32,
        bold: bool,
        color: [u8; 4],
        mono: bool,
        han: Option<han::HanSlot>,
        x0: f32,
        baseline: f32,
    ) {
        if !font_size.is_finite() || font_size <= 0.0 || font_size > MAX_RASTER_FONT_SIZE {
            return;
        }
        let mono_sources = [Source::Outline];
        let fallback_sources = [
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Bitmap(StrikeWith::BestFit),
            Source::Outline,
        ];
        let mut pen = x0;
        for (sel, seg) in self.segments(text, bold, mono, han) {
            let bytes = self.face_bytes(sel, bold);
            let Some(font) = self.font_ref(bytes) else {
                continue;
            };

            let mut glyphs: Vec<(f32, f32, GlyphId)> = Vec::new();
            SHAPE_CTX.with_borrow_mut(|ctx| {
                let mut shaper = ctx.builder(font).size(font_size).build();
                shaper.add_str(seg);
                shaper.shape_with(|cluster| {
                    for g in cluster.glyphs {
                        glyphs.push((pen + g.x, g.y, g.id));
                        pen += g.advance;
                    }
                });
            });

            SCALE_CTX.with_borrow_mut(|sctx| {
                let mut scaler = sctx.builder(font).size(font_size).build();
                let sources = match sel {
                    FaceSel::Primary | FaceSel::Mono => &mono_sources[..],
                    FaceSel::Fallback(_) => &fallback_sources[..],
                };
                let mut render = Render::new(sources);
                render.default_color([color[0], color[1], color[2], 255]);
                let outline_render = Render::new(&mono_sources[..]);
                for (pen_x, dy, gid) in glyphs {
                    let Some(img) = render_guarded(&render, &mut scaler, gid)
                        .or_else(|| render_guarded(&outline_render, &mut scaler, gid))
                    else {
                        continue;
                    };
                    if !pen_x.is_finite() || !baseline.is_finite() || !dy.is_finite() {
                        continue;
                    }
                    let Some(ox) = (pen_x.round() as i64).checked_add(img.placement.left as i64)
                    else {
                        continue;
                    };
                    let Some(oy) =
                        ((baseline + dy).round() as i64).checked_sub(img.placement.top as i64)
                    else {
                        continue;
                    };
                    let is_color = matches!(img.content, Content::Color);
                    let gw = img.placement.width as usize;
                    let gh = img.placement.height as usize;
                    let px_stride = if is_color { 4usize } else { 1usize };
                    let expected_len = gw.checked_mul(gh).and_then(|n| n.checked_mul(px_stride));
                    if expected_len.is_none_or(|need| img.data.len() < need) {
                        continue;
                    }
                    let color_px = is_color
                        && color_layer
                            .as_ref()
                            .is_some_and(|l| l.len() >= width * height * 4);
                    for gy in 0..gh as i64 {
                        let Some(ty) = oy.checked_add(gy).and_then(|v| usize::try_from(v).ok())
                        else {
                            continue;
                        };
                        if ty >= height {
                            continue;
                        }
                        let row_base = (gy as usize) * gw;
                        for gx in 0..gw as i64 {
                            let Some(tx) = ox.checked_add(gx).and_then(|v| usize::try_from(v).ok())
                            else {
                                continue;
                            };
                            if tx >= width {
                                continue;
                            }
                            let src_px = row_base + gx as usize;
                            if color_px {
                                let si = src_px * 4;
                                let a = img.data[si + 3];
                                if a == 0 {
                                    continue;
                                }
                                let di = (ty * width + tx) * 4;
                                if let Some(layer) = color_layer.as_deref_mut()
                                    && a >= layer[di + 3]
                                {
                                    layer[di..di + 4].copy_from_slice(&[
                                        img.data[si],
                                        img.data[si + 1],
                                        img.data[si + 2],
                                        a,
                                    ]);
                                }
                            } else {
                                let cov = if is_color {
                                    img.data[src_px * 4 + 3]
                                } else {
                                    img.data[src_px]
                                };
                                let slot = &mut alpha[ty * width + tx];
                                *slot = (*slot).max(cov);
                            }
                        }
                    }
                }
            });
        }
    }
}

/// Colorize an A8 coverage buffer into straight-alpha RGBA8.
pub(super) fn colorize(alpha: &[u8], color: [u8; 4]) -> Vec<u8> {
    let mut data = vec![0u8; alpha.len() * 4];
    let ca = color[3] as u16;
    for (i, a) in alpha.iter().enumerate() {
        if *a == 0 {
            continue;
        }
        let a = (*a as u16 * ca / 255) as u8;
        if a == 0 {
            continue;
        }
        data[i * 4..i * 4 + 4].copy_from_slice(&[color[0], color[1], color[2], a]);
    }
    data
}

fn colorize_layered(alpha: &[u8], layer: Option<&[u8]>, color: [u8; 4]) -> Vec<u8> {
    let mut data = colorize(alpha, color);
    let Some(layer) = layer else { return data };
    let ca = color[3] as u16;
    for (i, px) in layer.as_chunks::<4>().0.iter().enumerate() {
        let a = px[3];
        if a == 0 || i * 4 + 4 > data.len() {
            continue;
        }
        let a = (a as u16 * ca / 255) as u8;
        if a == 0 || a < data[i * 4 + 3] {
            continue;
        }
        data[i * 4..i * 4 + 4].copy_from_slice(&[px[0], px[1], px[2], a]);
    }
    data
}

pub(super) struct RasterCache;
static RASTER_CACHE: std::sync::LazyLock<Mutex<HashMap<RasterKey, Arc<TextRaster>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
static RASTER_CACHE_BYTES: AtomicUsize = AtomicUsize::new(0);
pub(super) static RASTER_CACHE_MAX: AtomicUsize = AtomicUsize::new(16 * 1024 * 1024);
static RASTER_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static RASTER_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

#[derive(PartialEq, Eq, Hash)]
enum RasterKind {
    Line,
    Wrapped {
        wrap_at_bits: u32,
        truncate_at_bits: u32,
        ws_bits: u32,
        last_align: u8,
    },
}

#[derive(PartialEq, Eq, Hash)]
struct RasterKey {
    fingerprint: u64,
    kind: RasterKind,
    text: Box<str>,
    font_size_bits: u32,
    bold: bool,
    mono: bool,
    color: [u8; 4],
    line_height_bits: u32,
    word_spacing_bits: u32,
    small_caps: bool,
    han: Option<HanSlot>,
}

impl RasterCache {
    fn get_or_insert(key: RasterKey, make: impl FnOnce() -> TextRaster) -> Arc<TextRaster> {
        if let Some(hit) = RASTER_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            RASTER_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            return Arc::clone(hit);
        }
        RASTER_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
        let raster = Arc::new(make());
        let bytes = raster.data.len() + key.text.len() + 64;
        let max = RASTER_CACHE_MAX.load(Ordering::Relaxed);
        let mut map = RASTER_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if bytes >= max
            || RASTER_CACHE_BYTES
                .load(Ordering::Relaxed)
                .saturating_add(bytes)
                > max
        {
            map.clear();
            RASTER_CACHE_BYTES.store(0, Ordering::Relaxed);
        }
        if bytes < max && !map.contains_key(&key) {
            RASTER_CACHE_BYTES.fetch_add(bytes, Ordering::Relaxed);
            map.insert(key, Arc::clone(&raster));
        }
        raster
    }

    #[cfg(test)]
    pub(super) fn reset() {
        RASTER_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        RASTER_CACHE_BYTES.store(0, Ordering::Relaxed);
        RASTER_CACHE_HITS.store(0, Ordering::Relaxed);
        RASTER_CACHE_MISSES.store(0, Ordering::Relaxed);
    }
}

/// Drop all cached rasterized text tiles and reclaim their heap memory.
///
/// Intended for idle/memory-pressure reclamation: future raster calls
/// repopulate the cache transparently with identical output.
pub fn clear_raster_cache() {
    let mut map = RASTER_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    map.clear();
    map.shrink_to_fit();
    RASTER_CACHE_BYTES.store(0, Ordering::Relaxed);
}

/// Lock-free thresholded trim for `RASTER_CACHE` on cross-suite iframe teardown.
pub fn trim_raster_cache_if_above(max_bytes: usize) {
    if RASTER_CACHE_BYTES.load(Ordering::Relaxed) > max_bytes {
        clear_raster_cache();
    }
}

const MAX_GLYPH_TILE_PX: usize = 1 << 26;
/// Upper bound on font size (px) rasterized via `diting_swash` outline scaler.
/// Without this cap, a zero-advance combining glyph at `font-size: 500000px`
/// fits `MAX_GLYPH_TILE_PX` (narrow width × tall height) yet asks swash to
/// rasterize a 500k×500k pixel outline buffer, aborting on OOM.
const MAX_RASTER_FONT_SIZE: f32 = 4096.0;

fn glyph_tile_dims(advance: f32, span: f32) -> Option<(usize, usize)> {
    if !advance.is_finite() || !span.is_finite() {
        return None;
    }
    let width = (advance.ceil().max(0.0) as usize).saturating_add(2);
    let height = span.max(1.0) as usize;
    width
        .checked_mul(height)
        .is_some_and(|px| px <= MAX_GLYPH_TILE_PX)
        .then_some((width, height))
}

/// One rasterized text tile: RGBA8, row-major, straight alpha.
#[derive(Debug, Clone)]
pub struct TextRaster {
    pub width: usize,
    pub height: usize,
    pub baseline: f32,
    pub top: f32,
    pub data: Vec<u8>,
}

impl TextRaster {
    pub fn ink_bbox(&self) -> Option<(usize, usize, usize, usize)> {
        let mut bbox: Option<(usize, usize, usize, usize)> = None;
        for y in 0..self.height {
            for x in 0..self.width {
                let a = self.data[(y * self.width + x) * 4 + 3];
                if a < 128 {
                    continue;
                }
                bbox = Some(match bbox {
                    Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
                    None => (x, y, x, y),
                });
            }
        }
        bbox
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raster_cache_default_cap_is_16_mib_and_clear_reclaims() {
        let _held = super::super::tests::isolated();
        assert_eq!(RASTER_CACHE_MAX.load(Ordering::Relaxed), 16 * 1024 * 1024);
        let book = crate::diting_fonts::font_book();
        let first = book.rasterize("clear-test", 16.0, false, [0, 0, 0, 255], 20.0, false, None);
        let hit = book.rasterize("clear-test", 16.0, false, [0, 0, 0, 255], 20.0, false, None);
        assert!(Arc::ptr_eq(&first, &hit));
        assert!(RASTER_CACHE_BYTES.load(Ordering::Relaxed) > 0);

        clear_raster_cache();
        assert_eq!(RASTER_CACHE_BYTES.load(Ordering::Relaxed), 0);

        let after = book.rasterize("clear-test", 16.0, false, [0, 0, 0, 255], 20.0, false, None);
        assert!(!Arc::ptr_eq(&first, &after));
    }
}
