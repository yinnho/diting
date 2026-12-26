//! Bounded thread-safe RGBA tile cache for static SVG and blurred `BoxShadow`
//! primitives.
//!
//! Rasterizing the same icon SVG or blurred card shadow across animation frames
//! (or across repeated DOM items) hits a cached `DecodedImage` tile and blits
//! 1:1 instead of re-running scanline polygon fills or per-pixel SDF loops.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock};

use super::canvas::Canvas;
use super::scanline::BoxShadowParams;
use crate::image::DecodedImage;
use crate::svg::{SvgOp, SvgRender, TextAnchor};
use crate::{FontBook, Rect};

const MAX_TILE_ENTRIES: usize = 96;
const MAX_TILE_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_SVG_TILE_SIDE: f32 = 512.0;
pub(super) const MAX_SHADOW_TILE_SIDE: usize = 640;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum TileKey {
    Svg {
        content_hash: u64,
        w_bits: u32,
        h_bits: u32,
        w_px: u32,
        h_px: u32,
        font_fingerprint: u64,
    },
    BoxShadow {
        w_bits: u32,
        h_bits: u32,
        color: [u8; 4],
        radii_bits: [(u32, u32); 4],
        dx_bits: u32,
        dy_bits: u32,
        blur_bits: u32,
        spread_bits: u32,
        inset: bool,
    },
}

#[derive(Clone)]
pub(crate) struct CachedTile {
    pub image: DecodedImage,
    pub off_x: i64,
    pub off_y: i64,
}

struct TileCache {
    entries: HashMap<TileKey, CachedTile>,
    order: VecDeque<TileKey>,
    total_bytes: usize,
}

impl TileCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
        }
    }

    fn get(&mut self, key: &TileKey) -> Option<CachedTile> {
        let tile = self.entries.get(key)?.clone();
        // Refresh LRU order (<= 96 entries, linear scan is a few ns).
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(*key);
        }
        Some(tile)
    }

    fn insert(&mut self, key: TileKey, tile: CachedTile) {
        let bytes = tile.image.rgba.len();
        if bytes > MAX_TILE_BYTES {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.image.rgba.len());
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        }
        while self.entries.len() >= MAX_TILE_ENTRIES
            || self.total_bytes.saturating_add(bytes) > MAX_TILE_BYTES
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.image.rgba.len());
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(key, tile);
        self.order.push_back(key);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }
}

fn global_cache() -> &'static Mutex<TileCache> {
    static CACHE: OnceLock<Mutex<TileCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(TileCache::new()))
}

/// Drop all cached SVG and box-shadow RGBA tiles (for memory reclamation or tests).
pub fn clear_tile_cache() {
    global_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Compute a deterministic non-zero structural content hash over an `SvgRender`'s
/// visual ops, `view_box`, and `user_scale` (computed once at SVG compile time).
pub(crate) fn compute_svg_content_hash(render: &SvgRender) -> u64 {
    let mut h = DefaultHasher::new();
    match render.view_box {
        Some((vx, vy, vw, vh)) => {
            1u8.hash(&mut h);
            vx.to_bits().hash(&mut h);
            vy.to_bits().hash(&mut h);
            vw.to_bits().hash(&mut h);
            vh.to_bits().hash(&mut h);
        }
        None => 0u8.hash(&mut h),
    }
    render.user_scale.to_bits().hash(&mut h);
    render.ops.len().hash(&mut h);
    for op in &render.ops {
        match op {
            SvgOp::Fill { polys, color } => {
                1u8.hash(&mut h);
                color.hash(&mut h);
                polys.len().hash(&mut h);
                for poly in polys {
                    poly.len().hash(&mut h);
                    for &(px, py) in poly {
                        px.to_bits().hash(&mut h);
                        py.to_bits().hash(&mut h);
                    }
                }
            }
            SvgOp::Stroke {
                poly,
                closed,
                width,
                dash,
                dash_offset,
                color,
            } => {
                2u8.hash(&mut h);
                closed.hash(&mut h);
                width.to_bits().hash(&mut h);
                color.hash(&mut h);
                poly.len().hash(&mut h);
                for &(px, py) in poly {
                    px.to_bits().hash(&mut h);
                    py.to_bits().hash(&mut h);
                }
                if let Some(d) = dash {
                    1u8.hash(&mut h);
                    d.len().hash(&mut h);
                    for &v in d {
                        v.to_bits().hash(&mut h);
                    }
                } else {
                    0u8.hash(&mut h);
                }
                dash_offset.map(f32::to_bits).hash(&mut h);
            }
            SvgOp::Text {
                content,
                x,
                y,
                anchor,
                font_size,
                bold,
                color,
            } => {
                3u8.hash(&mut h);
                content.hash(&mut h);
                x.to_bits().hash(&mut h);
                y.to_bits().hash(&mut h);
                let a = match anchor {
                    TextAnchor::Start => 0u8,
                    TextAnchor::Middle => 1,
                    TextAnchor::End => 2,
                };
                a.hash(&mut h);
                font_size.to_bits().hash(&mut h);
                bold.hash(&mut h);
                color.hash(&mut h);
            }
        }
    }
    h.finish().max(1)
}

/// Whether caching an `SvgRender` onto a transparent tile at `alpha = 1.0` and
/// blitting with `alpha` is guaranteed byte-for-byte identical to direct
/// painting.
///
/// Straight-alpha `over` onto a transparent `[0,0,0,0]` scratch pixel preserves
/// RGB exactly when `src_alpha == 255` (opaque vectors). Multi-op SVGs with
/// `alpha < 1.0` or overlapping semi-transparent shapes are painted directly so
/// internal overlap blending matches the canvas backdrop pixel-for-pixel.
pub(crate) fn is_svg_tile_cacheable(render: &SvgRender, alpha: f32) -> bool {
    if render.ops.is_empty() {
        return false;
    }
    if alpha >= 1.0 {
        render.ops.iter().all(|op| match op {
            SvgOp::Fill { color, .. } | SvgOp::Stroke { color, .. } => {
                color[3] == 255 || color[3] == 0
            }
            SvgOp::Text { .. } => false,
        })
    } else {
        // Single opaque even-odd fill visits each pixel at most once, so
        // scaling alpha at blit time is byte-for-byte identical.
        render.ops.len() == 1
            && matches!(
                render.ops.first(),
                Some(SvgOp::Fill { color, .. }) if color[3] == 255
            )
    }
}

/// Fetch or rasterize a cached RGBA tile for `render` at `(rect.width, rect.height)`.
pub(crate) fn get_or_render_svg(
    render: &SvgRender,
    rect_w: f32,
    rect_h: f32,
    w_px: u32,
    h_px: u32,
    fonts: &FontBook,
) -> DecodedImage {
    let content_hash = if render.content_hash != 0 {
        render.content_hash
    } else {
        compute_svg_content_hash(render)
    };
    let key = TileKey::Svg {
        content_hash,
        w_bits: rect_w.to_bits(),
        h_bits: rect_h.to_bits(),
        w_px,
        h_px,
        font_fingerprint: fonts.fingerprint(),
    };
    if let Some(hit) = global_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
    {
        return hit.image;
    }

    // Render outside the cache lock so concurrent stripe workers never contend.
    let mut scratch = Canvas::new_transparent(w_px as usize, h_px as usize);
    let local_rect = Rect {
        x: 0.0,
        y: 0.0,
        width: rect_w,
        height: rect_h,
    };
    crate::svg::paint_svg_direct(render, &local_rect, fonts, &mut scratch, 0.0, 0.0, 1.0);
    let image = DecodedImage::new(w_px, h_px, scratch.data);

    global_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            key,
            CachedTile {
                image: image.clone(),
                off_x: 0,
                off_y: 0,
            },
        );
    image
}

/// Fetch or rasterize a cached straight-alpha RGBA tile for a blurred `BoxShadow`.
#[allow(clippy::too_many_arguments)]
pub(super) fn get_or_render_box_shadow(
    rect_w: f32,
    rect_h: f32,
    color: [u8; 4],
    radii: [(f32, f32); 4],
    dx: f32,
    dy: f32,
    blur: f32,
    spread: f32,
    inset: bool,
) -> Option<CachedTile> {
    let local_rect = Rect {
        x: 0.0,
        y: 0.0,
        width: rect_w,
        height: rect_h,
    };
    let p = BoxShadowParams::new(&local_rect, color, radii, dx, dy, blur, spread, inset)?;
    let off_x = p.bx0.floor() as i64;
    let off_y = p.by0.floor() as i64;
    let end_x = p.bx1.ceil() as i64;
    let end_y = p.by1.ceil() as i64;
    if end_x <= off_x || end_y <= off_y {
        return None;
    }
    let tw = usize::try_from(end_x - off_x).ok()?;
    let th = usize::try_from(end_y - off_y).ok()?;
    if tw == 0 || th == 0 || tw > MAX_SHADOW_TILE_SIDE || th > MAX_SHADOW_TILE_SIDE {
        return None;
    }

    let key = TileKey::BoxShadow {
        w_bits: rect_w.to_bits(),
        h_bits: rect_h.to_bits(),
        color,
        radii_bits: radii.map(|(rx, ry)| (rx.to_bits(), ry.to_bits())),
        dx_bits: dx.to_bits(),
        dy_bits: dy.to_bits(),
        blur_bits: blur.to_bits(),
        spread_bits: spread.to_bits(),
        inset,
    };
    if let Some(hit) = global_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
    {
        return Some(hit);
    }

    // Rasterize straight-alpha shadow pixels directly (writing each pixel once
    // avoids double-premultiplication when blitting onto any destination).
    let mut data = vec![0u8; tw * th * 4];
    for ly in 0..th {
        let gy = off_y + ly as i64;
        let row_base = ly * tw * 4;
        if let Some((sx0, sy0, sx1, sy1)) = p.skip
            && gy >= sy0
            && gy < sy1
        {
            let left_end = sx0.min(end_x);
            for gx in off_x..left_end {
                if let Some(src) = p.eval_pixel(gx, gy) {
                    let i = row_base + (gx - off_x) as usize * 4;
                    data[i..i + 4].copy_from_slice(&src);
                }
            }
            let right_start = sx1.max(off_x);
            for gx in right_start..end_x {
                if let Some(src) = p.eval_pixel(gx, gy) {
                    let i = row_base + (gx - off_x) as usize * 4;
                    data[i..i + 4].copy_from_slice(&src);
                }
            }
        } else {
            for gx in off_x..end_x {
                if let Some(src) = p.eval_pixel(gx, gy) {
                    let i = row_base + (gx - off_x) as usize * 4;
                    data[i..i + 4].copy_from_slice(&src);
                }
            }
        }
    }

    let tile = CachedTile {
        image: DecodedImage::new(tw as u32, th as u32, data),
        off_x,
        off_y,
    };
    global_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, tile.clone());
    Some(tile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::svg::{compile_svg_with_fonts, paint_svg, paint_svg_direct};
    use diting_dom::tree_sink::parse_html;

    fn pattern_canvas(w: usize, h: usize) -> Canvas {
        let mut c = Canvas::new_transparent(w, h);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                c.data[i] = (x * 9 + y * 5) as u8;
                c.data[i + 1] = (x * 3 + y * 13) as u8;
                c.data[i + 2] = (x * 11 + y * 7) as u8;
                c.data[i + 3] = 255;
            }
        }
        c
    }

    #[test]
    fn cached_paint_svg_matches_direct_byte_for_byte_at_multiple_positions() {
        clear_tile_cache();
        let html = r##"<svg viewBox="0 0 24 24"><path d="M2 12 L10 20 L22 4 L19 2 L10 15 L5 10 Z" fill="#1e88e5"/><rect x="1" y="1" width="6" height="6" fill="#ff7043"/></svg>"##;
        let tree = parse_html(html);
        let svg_id = tree.query_selector("svg").unwrap().unwrap();
        let styles = crate::compute_styles(&tree, &[], (800.0, 600.0));
        let fonts = crate::diting_fonts::font_book();
        let render = compile_svg_with_fonts(
            &tree,
            &styles,
            &fonts,
            svg_id,
            1.0,
            (24.0, 24.0),
            (800.0, 600.0),
        );
        assert_ne!(
            render.content_hash, 0,
            "compiled SVG must carry non-zero content_hash"
        );

        let positions = [(0.0f32, 0.0f32), (17.0, 29.0), (140.0, 63.0), (-6.0, 12.0)];
        for &(px, py) in &positions {
            let rect = Rect {
                x: px,
                y: py,
                width: 36.0,
                height: 36.0,
            };
            let mut got = pattern_canvas(220, 140);
            let mut want = pattern_canvas(220, 140);
            paint_svg(&render, &rect, &fonts, &mut got, 0.0, 0.0, 1.0);
            paint_svg_direct(&render, &rect, &fonts, &mut want, 0.0, 0.0, 1.0);
            assert_eq!(
                got.data, want.data,
                "cached paint_svg must match direct at ({px}, {py})"
            );
        }

        // Single-path opaque fill with alpha < 1.0 also caches bit-exact.
        let single = SvgRender {
            view_box: Some((0.0, 0.0, 20.0, 20.0)),
            ops: vec![SvgOp::Fill {
                polys: vec![vec![(2.0, 2.0), (18.0, 2.0), (18.0, 18.0), (2.0, 18.0)]],
                color: [220, 40, 80, 255],
            }],
            ..Default::default()
        };
        for &(px, py) in &positions {
            let rect = Rect {
                x: px,
                y: py,
                width: 30.0,
                height: 30.0,
            };
            let mut got = pattern_canvas(200, 120);
            let mut want = pattern_canvas(200, 120);
            paint_svg(&single, &rect, &fonts, &mut got, 0.0, 0.0, 0.55);
            paint_svg_direct(&single, &rect, &fonts, &mut want, 0.0, 0.0, 0.55);
            assert_eq!(
                got.data, want.data,
                "single-fill cached paint_svg with alpha<1 must match direct at ({px}, {py})"
            );
        }
    }

    #[test]
    fn cached_box_shadow_matches_direct_byte_for_byte_at_multiple_positions() {
        clear_tile_cache();
        let radii = [(16.0, 16.0), (12.0, 12.0), (20.0, 20.0), (8.0, 8.0)];
        let color = [20, 30, 60, 140];
        let positions = [
            (24.0f32, 24.0f32),
            (110.0, 48.0),
            (-10.0, 15.0),
            (180.0, 90.0),
        ];

        for inset in [false, true] {
            for &(px, py) in &positions {
                let rect = Rect {
                    x: px,
                    y: py,
                    width: 84.0,
                    height: 52.0,
                };
                let mut got = pattern_canvas(300, 200);
                let mut want = pattern_canvas(300, 200);
                got.fill_box_shadow(&rect, color, radii, 6.0, 10.0, 14.0, 2.0, inset);

                // Direct uncached reference.
                let p =
                    BoxShadowParams::new(&rect, color, radii, 6.0, 10.0, 14.0, 2.0, inset).unwrap();
                let x0 = (p.bx0.floor() as i64).max(0);
                let y0 = (p.by0.floor() as i64).max(0);
                let x1 = (p.bx1.ceil() as i64).min(300);
                let y1 = (p.by1.ceil() as i64).min(200);
                want.fill_box_shadow_direct(&p, x0, y0, x1, y1);

                assert_eq!(
                    got.data, want.data,
                    "cached fill_box_shadow must match direct at ({px}, {py}) inset={inset}"
                );
            }
        }
    }

    #[test]
    fn tile_cache_respects_entry_and_byte_caps() {
        let mut cache = TileCache::new();
        for i in 0..(MAX_TILE_ENTRIES + 20) {
            let key = TileKey::Svg {
                content_hash: (i + 1) as u64,
                w_bits: 16.0f32.to_bits(),
                h_bits: 16.0f32.to_bits(),
                w_px: 16,
                h_px: 16,
                font_fingerprint: 1,
            };
            let tile = CachedTile {
                image: DecodedImage::new(16, 16, vec![255u8; 16 * 16 * 4]),
                off_x: 0,
                off_y: 0,
            };
            cache.insert(key, tile);
            assert!(cache.entries.len() <= MAX_TILE_ENTRIES);
            assert!(cache.total_bytes <= MAX_TILE_BYTES);
        }
        assert_eq!(cache.entries.len(), MAX_TILE_ENTRIES);
    }
}
