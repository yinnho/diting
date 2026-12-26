//! Smart hybrid GPU-vs-CPU dispatch heuristic for Stage B1 (offscreen GPU
//! rasterizer with CPU readback to SHM).
//!
//! Because reading a band back from GPU VRAM to CPU RAM has a fixed per-call
//! synchronization cost (~0.5–1.5 ms), tiny simple dirty rects or a single
//! freshly-mutated CPU `<canvas>` blit finish faster on Stage A+'s multi-core
//! scanline CPU rasterizer. Meanwhile, heavy GPU workloads (`backdrop-filter:
//! blur()`, 2D affine transforms, dense multi-shadow / multi-gradient glass
//! surfaces) gain 3×–11× on GPU.
//!
//! Importantly, `band_dirty.rs` passes the full-page `items` display list along
//! with the dirty-rect origin `(dx, dy)` and band size `(width, height)`. Every
//! primitive is therefore tested against the band bounds `[dx..dx+w, dy..dy+h]`
//! so off-rect items never trigger unnecessary GPU dispatch.

use diting_layout::{PaintItem, Rect};

#[inline]
fn intersects_band(r: &Rect, x0: f32, y0: f32, x1: f32, y1: f32, pad: f32) -> bool {
    r.width > 0.0
        && r.height > 0.0
        && (r.x + r.width + pad) > x0
        && (r.x - pad) < x1
        && (r.y + r.height + pad) > y0
        && (r.y - pad) < y1
}

/// Decide whether `items` rasterized into the band `[dx..dx+width, dy..dy+height]`
/// should run on the GPU (given readback cost) or stay on the multi-core CPU path.
pub(crate) fn is_gpu_worthwhile(
    items: &[PaintItem],
    width: usize,
    height: usize,
    dx: f32,
    dy: f32,
) -> bool {
    let area = width.saturating_mul(height);
    if area < 16_384 || items.is_empty() {
        return false;
    }

    let x0 = dx;
    let y0 = dy;
    let x1 = dx + width as f32;
    let y1 = dy + height as f32;

    let mut has_backdrop_blur = false;
    let mut has_affine_xf = false;
    let mut xf_depth = 0usize;
    let mut shadow_count = 0usize;
    let mut inset_blur_shadows = 0usize;
    let mut gradient_count = 0usize;
    let mut shaded_score = 0usize;

    for item in items {
        match item {
            PaintItem::BlendBegin { .. } | PaintItem::BlendEnd => return false,
            PaintItem::SetXf { .. } => {
                xf_depth += 1;
                has_affine_xf = true;
            }
            PaintItem::SetXfCanvas => {
                xf_depth += 1;
            }
            PaintItem::ClearXf => {
                xf_depth = xf_depth.saturating_sub(1);
            }
            PaintItem::BackdropFilter { blur, rect, .. }
                if blur.is_finite()
                    && *blur > 0.0
                    && intersects_band(rect, x0, y0, x1, y1, 0.0) =>
            {
                has_backdrop_blur = true;
            }
            PaintItem::BoxShadow {
                blur,
                spread,
                dx: sdx,
                dy: sdy,
                rect,
                color,
                inset,
                ..
            } if color[3] > 0 => {
                let pad = if *inset {
                    0.0
                } else {
                    blur.max(0.0) + spread.max(0.0) + sdx.abs().max(sdy.abs()) + 2.0
                };
                if xf_depth > 0 || intersects_band(rect, x0, y0, x1, y1, pad) {
                    shadow_count += 1;
                    shaded_score += 3;
                    if *inset && *blur >= 8.0 {
                        inset_blur_shadows += 1;
                    }
                }
            }
            PaintItem::BgGradient { rect, .. }
                if xf_depth > 0 || intersects_band(rect, x0, y0, x1, y1, 0.0) =>
            {
                gradient_count += 1;
                shaded_score += 2;
            }
            PaintItem::Bg { rect, color, .. } | PaintItem::BgCorner { rect, color, .. }
                if color[3] > 0 && (xf_depth > 0 || intersects_band(rect, x0, y0, x1, y1, 0.0)) =>
            {
                shaded_score += 1;
            }
            PaintItem::Border { rect, color, .. }
                if color[3] > 0 && (xf_depth > 0 || intersects_band(rect, x0, y0, x1, y1, 0.0)) =>
            {
                shaded_score += 1;
            }
            PaintItem::Image { rect, image, .. }
                if image.gpu_canvas_id().is_some()
                    && (xf_depth > 0 || intersects_band(rect, x0, y0, x1, y1, 0.0)) =>
            {
                // GPU-resident `<canvas>` pixels already live in VRAM: composite
                // directly on GPU instead of forcing a full-canvas readback to CPU.
                return true;
            }
            _ => {}
        }
    }

    // 1. Backdrop-filter Gaussian blur always wins hugely on GPU (7×–11×).
    if has_backdrop_blur {
        return true;
    }
    // 2. Arbitrary affine transforms (rotate/skew/scale) run per-pixel inverse
    //    matrices in parallel GPU fragments instead of scalar CPU loops.
    if has_affine_xf && area >= 32_768 {
        return true;
    }
    // 3. Dense multi-shadow / multi-gradient full-screen bands (e.g. 6+ layered
    //    cards with inset/outer shadows and gradients). Single outer shadow +
    //    single CPU-mutated `<canvas>` stays on Stage A+ CPU where inner-core
    //    skip finishes in ~3 ms with zero VRAM readback.
    if area >= 300_000
        && (shadow_count >= 5
            || inset_blur_shadows >= 3
            || (gradient_count >= 5 && shaded_score >= 24))
    {
        return true;
    }
    false
}
