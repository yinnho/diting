//! Raster paint: [`execute`] replays the [`PaintItem`] list that
//! [`layout_dom_with_paint`](super::layout_dom_with_paint) and its siblings
//! produce (backgrounds incl. gradients, borders/radius, text tiles, images,
//! svg ops) onto an RGBA [`Canvas`], in the stacking order layout computed.
//! Blend modes live in `paint/blend.rs`.

#[cfg(test)]
use super::TextGradient;
#[cfg(test)]
use super::text::{TextRaster, Token, tokens_of};
use super::{FontBook, PaintItem, Rect};
#[cfg(test)]
use diting_css::{MixBlendMode, TextDecorations, TextShadow, WhiteSpace};

#[cfg(target_arch = "aarch64")]
#[inline]
fn count_chars_wide(bytes: &[u8]) -> (usize, usize) {
    let len = bytes.len();
    let mut chars = 0usize;
    let mut wide = 0usize;
    let mut i = 0usize;
    if len >= 16 {
        use std::arch::aarch64::{
            vaddvq_u8, vandq_u8, vceqq_u8, vcgeq_s8, vcgeq_u8, vdupq_n_s8, vdupq_n_u8, vld1q_u8,
            vmaxvq_u8, vreinterpretq_s8_u8,
        };
        // SAFETY: `i + 16 <= len` guarantees 16 readable bytes at `ptr.add(i)`.
        // NEON (`asimd`) is baseline on every AArch64 target.
        unsafe {
            let ptr = bytes.as_ptr();
            let v_neg64 = vdupq_n_s8(-64);
            let v_e3 = vdupq_n_u8(0xE3);
            let v_e2 = vdupq_n_u8(0xE2);
            let v_one = vdupq_n_u8(1);
            while i + 16 <= len {
                let v = vld1q_u8(ptr.add(i));
                if vmaxvq_u8(v) < 0x80 {
                    chars += 16;
                    i += 16;
                    continue;
                }
                let lead = vcgeq_s8(vreinterpretq_s8_u8(v), v_neg64);
                let gt_e2 = vcgeq_u8(v, v_e3);
                chars += vaddvq_u8(vandq_u8(lead, v_one)) as usize;
                wide += vaddvq_u8(vandq_u8(gt_e2, v_one)) as usize;
                if vmaxvq_u8(vceqq_u8(v, v_e2)) != 0 {
                    for pos in i..i + 16 {
                        if bytes[pos] == 0xE2
                            && pos + 2 < len
                            && (bytes[pos + 1] > 0xBA
                                || (bytes[pos + 1] == 0xBA && bytes[pos + 2] > 0x80))
                        {
                            wide += 1;
                        }
                    }
                }
                i += 16;
            }
        }
    }
    while i < len {
        let b = bytes[i];
        if b < 0x80 {
            chars += 1;
        } else {
            chars += ((b as i8) >= -64) as usize;
            if b >= 0xE3
                || (b == 0xE2
                    && i + 2 < len
                    && (bytes[i + 1] > 0xBA || (bytes[i + 1] == 0xBA && bytes[i + 2] > 0x80)))
            {
                wide += 1;
            }
        }
        i += 1;
    }
    (chars, wide)
}

#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn count_chars_wide(bytes: &[u8]) -> (usize, usize) {
    let len = bytes.len();
    let mut chars = 0usize;
    let mut wide = 0usize;
    let mut i = 0usize;
    while i + 8 <= len {
        let word = u64::from_ne_bytes([
            bytes[i],
            bytes[i + 1],
            bytes[i + 2],
            bytes[i + 3],
            bytes[i + 4],
            bytes[i + 5],
            bytes[i + 6],
            bytes[i + 7],
        ]);
        if (word & 0x8080_8080_8080_8080) == 0 {
            chars += 8;
            i += 8;
            continue;
        }
        for pos in i..i + 8 {
            let b = bytes[pos];
            chars += ((b as i8) >= -64) as usize;
            if b >= 0xE3
                || (b == 0xE2
                    && pos + 2 < len
                    && (bytes[pos + 1] > 0xBA || (bytes[pos + 1] == 0xBA && bytes[pos + 2] > 0x80)))
            {
                wide += 1;
            }
        }
        i += 8;
    }
    while i < len {
        let b = bytes[i];
        chars += ((b as i8) >= -64) as usize;
        if b >= 0xE3
            || (b == 0xE2
                && i + 2 < len
                && (bytes[i + 1] > 0xBA || (bytes[i + 1] == 0xBA && bytes[i + 2] > 0x80)))
        {
            wide += 1;
        }
        i += 1;
    }
    (chars, wide)
}

/// Rough advance width in `em` units: CJK/fullwidth (`> U+2E80`) ≈ 1em,
/// everything else ≈ 0.6em.
///
/// Single-pass NEON (AArch64) / 8-byte SWAR (other arches) UTF-8 byte scan:
/// skips ASCII chunks in ~3 cycles/16B without a separate `is_ascii()` pass
/// and inspects `0xE2` lead bytes inline in the rare chunks containing them.
#[inline]
pub(crate) fn est_em(text: &str) -> f32 {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return 0.0;
    }
    let (chars, wide) = count_chars_wide(bytes);
    if wide == 0 {
        chars as f32 * 0.6
    } else {
        let narrow = chars.saturating_sub(wide);
        narrow as f32 * 0.6 + wide as f32
    }
}

/// Rough advance width: CJK/fullwidth ≈ 1em, everything else ≈ 0.6em.
#[inline]
pub(crate) fn est_width(text: &str, font_size: f32) -> f32 {
    est_em(text) * font_size
}

/// The page-space extent of the `Text` items alone, from the same wrap model
/// the band pre-filter and `rasterize_wrapped` use (height = y + lines ×
/// line-height, width = one wrapped line). Bare text owns no element box —
/// html/body stretch to the viewport — so this is the only place its true
/// extent exists: the scroll-union in `band_frame` and the print pump's page
/// count both read it. Errs high, never low.
/// Fold the wrap-model ink extent of every Text item, in CANVAS space
/// (blitz#841 transform half). Under a non-diagonal transform the collect
/// walk brackets the subtree's items in LOCAL coordinates (`SetXf`); a
/// naive union of raw x/y then overestimates the scrollable region — a
/// rotated long line reports its unrotated width as horizontal ink.
/// Track the bracket exactly like the paint pass (SetXf composes on top of
/// the open map, SetXfCanvas cancels it, ClearXf pops) and map each item's
/// ink box through the active map before it joins the union. Prebaked
/// (diagonal) chains carry no bracket, so their items — already in canvas
/// space — pass through an identity map and the fold is bit-identical to
/// the pre-transform behavior.
pub fn text_ink_extent(items: &[PaintItem]) -> (f32, f32) {
    let mut w = 0.0f32;
    let mut h = 0.0f32;
    let mut cur = [1.0f32, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut open: Vec<[f32; 6]> = Vec::new();
    for item in items {
        match item {
            PaintItem::SetXf { xf } => {
                open.push(cur);
                cur = compose_arr(cur, *xf);
            }
            PaintItem::SetXfCanvas => {
                open.push(cur);
                cur = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            }
            PaintItem::ClearXf => {
                if let Some(prev) = open.pop() {
                    cur = prev;
                }
            }
            PaintItem::Text {
                text,
                font_size,
                line_height,
                x,
                y,
                wrap_at,
                ..
            } => {
                let wrap = wrap_at.max(1.0);
                let est = est_width(text, *font_size);
                let lines = (est / wrap).ceil().max(1.0);
                let local = Rect {
                    x: *x,
                    y: *y,
                    width: est.min(wrap),
                    height: lines * line_height,
                };
                let r = super::layout_solve::map_rect_arr(cur, local);
                w = w.max(r.x + r.width);
                h = h.max(r.y + r.height);
            }
            _ => {}
        }
    }
    (w, h)
}

/// Compose two CSS-order affine arrays, `m` outer and `n` inner (m·n) —
/// array twin of the collect walk's fn-local `Xf::compose`.
fn compose_arr(m: [f32; 6], n: [f32; 6]) -> [f32; 6] {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

/// Replay the paint items onto `out`. `Bg` rects come from taffy's rounded
/// layout so the fill lands on whole pixels; each `Text` re-rasterizes
/// wrapped at the width its containing block offered at measure time, so
/// the tile's line structure is the measure function's own.
pub fn execute(items: &[PaintItem], fonts: &FontBook, out: &mut Canvas) {
    execute_band(items, fonts, out, 0.0, 0.0);
}

/// Fold a device-pixel-ratio scale into the item stream (#185): the caller
/// allocates the canvas at `vw·s × vh·s` and passes `dx·s, dy·s` to
/// [`execute_band`]; this pass multiplies every page-space geometry field by
/// `s`, so the pixel loops resolve edges and gradients at device resolution
/// and text re-shapes at the scaled font params instead of nearest-neighboring
/// a 1× bitmap up (the DPR bug's blurry face). `Text` DROPS its wrap-token
/// memo — the memo only matches unscaled shaping, the same rule the
/// collect-time diagonal fold follows. Items inside a `SetXf` bracket are
/// LOCAL coordinates: the bracket matrix alone takes the scale (S·M — execute
/// then folds the band shift into e/f as usual), scaling the locals too would
/// double-apply. `SetXfCanvas` regions are canvas-space and scale normally.
pub fn scale_items(items: &[PaintItem], s: f32) -> Vec<PaintItem> {
    if (s - 1.0).abs() < f32::EPSILON {
        return items.to_vec();
    }
    // Suffixed `_s` because the pattern-bound field names (`rect`,
    // `radii`) shadow any plain-named helper inside the arms.
    fn rect_s(r: &mut Rect, s: f32) {
        r.x *= s;
        r.y *= s;
        r.width *= s;
        r.height *= s;
    }
    fn radii_s(rs: &mut [(f32, f32); 4], s: f32) {
        for (rx, ry) in rs.iter_mut() {
            *rx *= s;
            *ry *= s;
        }
    }
    let mut out = Vec::with_capacity(items.len());
    // One entry per open bracket: true = local-coordinate span (scale rides
    // the matrix, item fields stay raw). SetXfCanvas hijacks the top bracket
    // into a canvas-space span.
    let mut stack: Vec<bool> = Vec::new();
    for item in items {
        let mut it = item.clone();
        match &mut it {
            PaintItem::SetXf { xf } => {
                for v in xf.iter_mut() {
                    *v *= s;
                }
                stack.push(true);
            }
            PaintItem::SetXfCanvas => {
                if let Some(top) = stack.last_mut() {
                    *top = false;
                } else {
                    stack.push(false);
                }
            }
            PaintItem::ClearXf => {
                stack.pop();
            }
            // Blend brackets carry no geometry (#222) — the group is the
            // span itself, scaled through whatever its items carry.
            PaintItem::BlendBegin { .. } | PaintItem::BlendEnd => {}
            _ if stack.last().copied().unwrap_or(false) => {}
            PaintItem::Bg { rect, radius, .. } => {
                rect_s(rect, s);
                *radius *= s;
            }
            PaintItem::BgCorner { rect, radii, .. } => {
                rect_s(rect, s);
                radii_s(radii, s);
            }
            PaintItem::BoxShadow {
                rect,
                radii,
                dx,
                dy,
                blur,
                spread,
                ..
            } => {
                rect_s(rect, s);
                radii_s(radii, s);
                *dx *= s;
                *dy *= s;
                *blur *= s;
                *spread *= s;
            }
            PaintItem::BackdropFilter { rect, radii, blur } => {
                rect_s(rect, s);
                radii_s(radii, s);
                *blur *= s;
            }
            PaintItem::BgGradient { rect, radii, .. } => {
                rect_s(rect, s);
                radii_s(radii, s);
            }
            PaintItem::Image {
                rect, paint_rect, ..
            } => {
                rect_s(rect, s);
                rect_s(paint_rect, s);
            }
            PaintItem::Replaced { rect, alt, .. } => {
                rect_s(rect, s);
                if let Some((_, font_size, _, line_height, _)) = alt {
                    *font_size *= s;
                    *line_height *= s;
                }
            }
            PaintItem::Svg { rect, .. } => rect_s(rect, s),
            PaintItem::Clip { rect } => rect_s(rect, s),
            PaintItem::ClipRounded { rect, radii } => {
                rect_s(rect, s);
                radii_s(radii, s);
            }
            PaintItem::PopClip => {}
            PaintItem::Border {
                rect,
                widths,
                radii,
                ..
            } => {
                rect_s(rect, s);
                for w in widths.iter_mut() {
                    *w *= s;
                }
                radii_s(radii, s);
            }
            PaintItem::Text {
                font_size,
                line_height,
                x,
                y,
                wrap_at,
                gradient,
                word_spacing,
                truncate_at,
                tokens,
                text_shadow,
                ..
            } => {
                *font_size *= s;
                *line_height *= s;
                *x *= s;
                *y *= s;
                *wrap_at *= s;
                *word_spacing *= s;
                if let Some(limit) = truncate_at {
                    *limit *= s;
                }
                // Scaled font params no longer match the leaf's measure-time
                // shaping — the paint re-shapes (same posture as the
                // collect-time diagonal fold).
                *tokens = None;
                if let Some(g) = gradient.as_mut() {
                    rect_s(&mut g.area, s);
                }
                if let Some(shadows) = text_shadow.as_mut() {
                    for sh in shadows.iter_mut() {
                        sh.dx *= s;
                        sh.dy *= s;
                        sh.blur *= s;
                    }
                }
            }
        }
        out.push(it);
    }
    out
}

/// Scale a straight-alpha color's alpha channel (animation batch A): the
/// pipeline composites straight-alpha source-over, so a group opacity folds
/// into item colors directly.
pub(crate) fn alpha_color(c: [u8; 4], a: f32) -> [u8; 4] {
    if a >= 1.0 {
        c
    } else {
        [c[0], c[1], c[2], (c[3] as f32 * a).round() as u8]
    }
}

// The colocated contract suite (batch 219: moved out with the file riding
// the god-file ratchet cap — the layering audit exempts tests.rs).
mod band;
mod geom;
mod parallel;
mod pdf_text;
mod scanline;
mod text_deco;
pub(crate) mod tile_cache;
#[cfg(test)]
use band::box_blur_alpha;
pub use band::execute_band;
pub use parallel::{execute_band_parallel, parallel_map_ordered};
pub use pdf_text::{PdfLine, PdfOp, pdf_ops_translate, pdf_text_ops};
#[cfg(test)]
use text_deco::paint_text_decorations;
pub use tile_cache::clear_tile_cache;
mod canvas;
#[cfg(test)]
use band::MAX_SHADOW_BLUR;
pub use canvas::Canvas;
pub(crate) use canvas::canvas_fits_budget;
#[cfg(test)]
pub(crate) use geom::gradient_stop_color;
#[cfg(test)]
use geom::{lerp_premultiplied, sd_rounded_box};
mod blend;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod est_width_parity_tests {
    use super::{est_em, est_width};

    fn oracle_est_width(text: &str, font_size: f32) -> f32 {
        let mut narrow = 0usize;
        let mut wide = 0usize;
        for ch in text.chars() {
            if (ch as u32) > 0x2E80 {
                wide += 1;
            } else {
                narrow += 1;
            }
        }
        (narrow as f32 * 0.6 + wide as f32) * font_size
    }

    #[test]
    fn est_width_simd_matches_scalar_oracle_across_chunk_boundaries() {
        let base_samples = [
            "",
            "a",
            "hello world!",
            "0123456789abcdef",
            "0123456789abcdef0123456789abcdef",
            "Longtemps, je me suis couché de bonne heure — « Je m’endors. »",
            "日本語とEnglishと🚀🔥の混在テキスト",
            "\u{2E7F}\u{2E80}\u{2E81}\u{2FFF}\u{3000}",
        ];
        for sample in base_samples {
            for fs in [12.0f32, 16.0, 21.5] {
                assert_eq!(
                    est_width(sample, fs).to_bits(),
                    oracle_est_width(sample, fs).to_bits(),
                    "mismatch on {sample:?} @ {fs}"
                );
                assert_eq!(
                    (est_em(sample) * fs).to_bits(),
                    est_width(sample, fs).to_bits()
                );
            }
        }
        // Test every alignment offset 0..=32 with `0xE2` sequences straddling 8B/16B boundaries.
        for pad in 0..=32 {
            for marker in [
                "\u{2019}", "\u{2014}", "\u{2E7F}", "\u{2E80}", "\u{2E81}", "漢",
            ] {
                let s = format!("{}{marker}tail_ascii_0123456789", "x".repeat(pad));
                assert_eq!(
                    est_width(&s, 16.0).to_bits(),
                    oracle_est_width(&s, 16.0).to_bits(),
                    "boundary mismatch pad={pad} marker={marker:?}"
                );
            }
        }
    }
}
