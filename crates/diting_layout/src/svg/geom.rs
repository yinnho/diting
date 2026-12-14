//! SVG geometry, length/unit parsing, and element bounding-box helpers.

use super::TextAnchor;
use crate::FontBook;

/// SVG `<svg width/height>` attribute length classification for intrinsic sizing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum SvgAttrLen {
    Missing,
    Negative,
    Valid(f32),
}

/// Parse an SVG presentation length attribute (`width`/`height` on `<svg>`).
/// Negative percentages are invalid (`Missing`); negative absolute/relative
/// lengths classify as `Negative` (clamped to 0 when no viewBox ratio fills
/// the axis); non-negative lengths (including `-0`) resolve to `Valid(px)`.
pub(crate) fn parse_svg_attr_len(raw: &str, font_size: f32) -> SvgAttrLen {
    let s = raw.trim();
    if s.is_empty() {
        return SvgAttrLen::Missing;
    }
    let low = s.to_ascii_lowercase();
    if low.ends_with('%') {
        return SvgAttrLen::Missing;
    }
    let (num_str, mult) = if let Some(n) = low.strip_suffix("px") {
        (n.trim(), 1.0f32)
    } else if let Some(n) = low.strip_suffix("rem") {
        (n.trim(), 16.0f32)
    } else if let Some(n) = low.strip_suffix("em") {
        (n.trim(), font_size)
    } else if let Some(n) = low.strip_suffix("pt") {
        (n.trim(), 96.0 / 72.0)
    } else if let Some(n) = low.strip_suffix("pc") {
        (n.trim(), 16.0)
    } else if let Some(n) = low.strip_suffix("in") {
        (n.trim(), 96.0)
    } else if let Some(n) = low.strip_suffix("cm") {
        (n.trim(), 96.0 / 2.54)
    } else if let Some(n) = low.strip_suffix("mm") {
        (n.trim(), 96.0 / 25.4)
    } else {
        (low.as_str(), 1.0f32)
    };
    let Ok(v) = num_str.parse::<f32>() else {
        return SvgAttrLen::Missing;
    };
    if !v.is_finite() {
        return SvgAttrLen::Missing;
    }
    let px = v * mult;
    if !px.is_finite() {
        return SvgAttrLen::Missing;
    }
    if px < 0.0 {
        SvgAttrLen::Negative
    } else {
        SvgAttrLen::Valid(if px == 0.0 { 0.0 } else { px })
    }
}

/// Strip at most one trailing ASCII-case-insensitive `"px"` suffix.
pub(super) fn strip_single_px_suffix(s: &str) -> &str {
    if s.len() >= 2 && s.as_bytes()[s.len() - 2..].eq_ignore_ascii_case(b"px") {
        &s[..s.len() - 2]
    } else {
        s
    }
}

/// Parse an SVG length that may be a bare number, `px`, or `%` (resolved
/// against `pct_base`).
pub(super) fn parse_svg_len_pct(raw: &str, pct_base: f32) -> Option<f32> {
    let s = raw.trim();
    if let Some(p) = s.strip_suffix('%') {
        let v = p.trim().parse::<f32>().ok()?;
        let out = v * pct_base / 100.0;
        return (v.is_finite() && out.is_finite()).then_some(out);
    }
    let v = strip_single_px_suffix(s).trim().parse::<f32>().ok()?;
    v.is_finite().then_some(v)
}

/// Parse an SVG `font-size` attribute (bare number, `px`, `em`, `rem`, `%`).
pub(super) fn parse_svg_font_size(raw: &str, parent_fs: f32, root_fs: f32) -> Option<f32> {
    let s = raw.trim();
    let low = s.to_ascii_lowercase();
    let val = if let Some(n) = low.strip_suffix("rem") {
        n.trim().parse::<f32>().ok().map(|v| v * root_fs)
    } else if let Some(n) = low.strip_suffix("em") {
        n.trim().parse::<f32>().ok().map(|v| v * parent_fs)
    } else if let Some(n) = low.strip_suffix('%') {
        n.trim().parse::<f32>().ok().map(|v| v * parent_fs / 100.0)
    } else if let Some(n) = low.strip_suffix("px") {
        n.trim().parse::<f32>().ok()
    } else {
        low.parse::<f32>().ok()
    }?;
    (val.is_finite() && val >= 0.0).then_some(val)
}

/// Parse `stroke-dasharray` allowing `%` tokens (resolved against normalized
/// SVG viewport diagonal `pct_base`).
pub(super) fn parse_svg_dasharray_pct(raw: &str, pct_base: f32) -> Option<Vec<f32>> {
    let v = raw.trim();
    if v.eq_ignore_ascii_case("none") {
        return None;
    }
    let out: Vec<f32> = v
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .filter_map(|t| parse_svg_len_pct(t, pct_base))
        .filter(|n| *n >= 0.0)
        .collect();
    (!out.is_empty() && out.iter().any(|n| *n > 0.0)).then_some(out)
}

/// Axis-aligned bounding box `[x, y, width, height]` of a point set.
pub(super) fn pts_bbox(pts: &[(f32, f32)]) -> Option<[f32; 4]> {
    let first = *pts.first()?;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (first.0, first.1, first.0, first.1);
    for &(x, y) in &pts[1..] {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    Some([min_x, min_y, max_x - min_x, max_y - min_y])
}

/// Bounding box over multiple subpaths.
pub(super) fn subpaths_bbox(polys: &[Vec<(f32, f32)>]) -> Option<[f32; 4]> {
    let mut acc: Option<[f32; 4]> = None;
    for poly in polys {
        if let Some(b) = pts_bbox(poly) {
            acc = Some(union_bbox(acc, b));
        }
    }
    acc
}

/// Union of an optional existing bounding box with a new `[x, y, w, h]`.
pub(super) fn union_bbox(acc: Option<[f32; 4]>, b: [f32; 4]) -> [f32; 4] {
    match acc {
        None => b,
        Some(a) => {
            let x0 = a[0].min(b[0]);
            let y0 = a[1].min(b[1]);
            let x1 = (a[0] + a[2]).max(b[0] + b[2]);
            let y1 = (a[1] + a[3]).max(b[1] + b[3]);
            [x0, y0, x1 - x0, y1 - y0]
        }
    }
}

/// Bounding box of an SVG `<text>` run in SVG user units.
pub(super) fn text_bbox(
    fonts: &FontBook,
    content: &str,
    tx: f32,
    ty: f32,
    anchor: TextAnchor,
    font_size: f32,
    bold: bool,
) -> [f32; 4] {
    if !font_size.is_finite() || font_size <= 0.0 || content.is_empty() {
        return [tx, ty, 0.0, 0.0];
    }
    let w = fonts.advance_width(content, font_size, bold, false, None);
    let (ascent, height) = match fonts.metrics(font_size, bold) {
        Some(m) => {
            let h = fonts
                .normal_line_height(font_size, bold)
                .max(m.ascent + m.descent);
            (m.ascent, h)
        }
        None => (font_size * 0.8, font_size * 1.2),
    };
    let x_off = match anchor {
        TextAnchor::Start => 0.0,
        TextAnchor::Middle => -w / 2.0,
        TextAnchor::End => -w,
    };
    [tx + x_off, ty - ascent, w, height]
}

/// Normalized SVG viewport diagonal for `%` stroke/dash lengths:
/// `sqrt((w^2 + h^2) / 2)`. Uses `hypot` to avoid `w*w` f32 overflow.
pub(super) fn normalized_diag(w: f32, h: f32) -> f32 {
    if !w.is_finite() || !h.is_finite() {
        return 0.0;
    }
    let d = w.hypot(h) / std::f32::consts::SQRT_2;
    if d.is_finite() {
        d
    } else {
        0.0
    }
}

#[cfg(test)]
mod round47_tests {
    use super::*;

    #[test]
    fn svg_geom_rejects_overflow_and_double_px_and_large_diag() {
        assert_eq!(parse_svg_attr_len("1e38in", 16.0), SvgAttrLen::Missing);
        assert_eq!(parse_svg_len_pct("1e38%", 1000.0), None);
        assert_eq!(parse_svg_len_pct("10PX", 100.0), Some(10.0));
        assert_eq!(parse_svg_len_pct("10pxpx", 100.0), None);
        let d = normalized_diag(1e20, 1e20);
        assert!(d.is_finite() && d > 0.0);
    }
}
