//! The `font` shorthand and the weight parser it shares.
//!
//! Callers still see the names on the crate root. This module names the
//! length and line-height parsers the shorthand resolves through.

use crate::geom::{parse_line_height, CssLength, FontCtx, LineHeightRaw, LineHeightSpec};
use crate::len_parse::{font_size_px, parse_font_size_len};
use crate::style_kw::FontStyle;

/// Quote- and paren-aware token split for the `font` shorthand: quoted
/// family names ("Helvetica Neue", Arial) and calc() bodies stay one token.
fn split_font_tokens(value: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut start: Option<usize> = None;
    for (idx, ch) in value.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                if start.is_none() {
                    start = Some(idx);
                }
            }
            '(' => {
                depth += 1;
                if start.is_none() {
                    start = Some(idx);
                }
            }
            ')' => depth = depth.saturating_sub(1),
            c if depth == 0 && c.is_whitespace() => {
                if let Some(s) = start.take() {
                    out.push(&value[s..idx]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(idx);
                }
            }
        }
    }
    if let Some(s) = start {
        out.push(&value[s..]);
    }
    out
}

pub(super) struct FontShorthand {
    pub(super) weight: u16,
    pub(super) style: FontStyle,
    pub(super) stretch: f32,
    pub(super) size_px: Option<f32>,
    pub(super) line_height: Option<LineHeightSpec>,
    pub(super) family: String,
    pub(super) small_caps: bool,
}

pub(crate) fn parse_stretch_keyword(s: &str) -> Option<f32> {
    match s.trim().to_ascii_lowercase().as_str() {
        "ultra-condensed" => Some(50.0),
        "extra-condensed" => Some(62.5),
        "condensed" => Some(75.0),
        "semi-condensed" => Some(87.5),
        "normal" => Some(100.0),
        "semi-expanded" => Some(112.5),
        "expanded" => Some(125.0),
        "extra-expanded" => Some(150.0),
        "ultra-expanded" => Some(200.0),
        _ => None,
    }
}

pub(crate) fn parse_angle_deg(s: &str) -> Option<f32> {
    let t = s.trim().to_ascii_lowercase();
    let (v, scale) = if let Some(n) = t.strip_suffix("deg") {
        (n.trim().parse::<f32>().ok()?, 1.0)
    } else if let Some(n) = t.strip_suffix("rad") {
        (n.trim().parse::<f32>().ok()?, 180.0 / std::f32::consts::PI)
    } else if let Some(n) = t.strip_suffix("grad") {
        (n.trim().parse::<f32>().ok()?, 0.9)
    } else {
        let n = t.strip_suffix("turn")?;
        (n.trim().parse::<f32>().ok()?, 360.0)
    };
    let deg = v * scale;
    (deg.is_finite() && (-90.0..=90.0).contains(&deg)).then_some(deg)
}

pub(crate) fn parse_font_style_val(v: &str) -> Option<FontStyle> {
    let toks = split_font_tokens(v.trim());
    match toks.as_slice() {
        [one] if one.eq_ignore_ascii_case("normal") => Some(FontStyle::Normal),
        [one] if one.eq_ignore_ascii_case("italic") => Some(FontStyle::Italic),
        [one] if one.eq_ignore_ascii_case("oblique") => Some(FontStyle::Oblique(14.0)),
        [first, angle] if first.eq_ignore_ascii_case("oblique") => {
            parse_angle_deg(angle).map(FontStyle::Oblique)
        }
        _ => None,
    }
}

pub(crate) fn parse_font_stretch_val(v: &str) -> Option<f32> {
    let t = v.trim();
    if let Some(p) = parse_stretch_keyword(t) {
        return Some(p);
    }
    if let Some(n) = t.strip_suffix('%') {
        let p = n.trim().parse::<f32>().ok()?;
        return (p.is_finite() && p >= 0.0).then_some(p);
    }
    None
}

/// Parse the `font` shorthand grammar (system font keywords are not
/// modeled): leading style/variant/weight/stretch tokens in any order, then
/// the mandatory size (which may carry a `/line-height` with or without
/// surrounding whitespace), then the mandatory family as the verbatim
/// remainder. em font-size folds against the current context size — exact
/// when the shorthand is the only font-size declaration (own == inherited),
/// an approximation when an earlier declaration already set a size.
pub(crate) fn parse_font_shorthand(v: &str, fonts: &FontCtx) -> Option<FontShorthand> {
    let v = v.trim();
    let first = v.split_whitespace().next()?.to_ascii_lowercase();
    if matches!(
        first.as_str(),
        "caption"
            | "icon"
            | "menu"
            | "message-box"
            | "small-caption"
            | "status-bar"
            | "inherit"
            | "initial"
            | "unset"
            | "revert"
    ) {
        return None;
    }
    let toks = split_font_tokens(v);
    let mut weight = 400u16;
    let mut style = FontStyle::Normal;
    let mut stretch = 100.0f32;
    let mut small_caps = false;
    let mut idx = 0usize;
    while idx < toks.len() {
        let t = toks[idx];
        if let Some(w) = parse_font_weight(t) {
            weight = w;
            idx += 1;
            continue;
        }
        match t.to_ascii_lowercase().as_str() {
            "small-caps" => {
                small_caps = true;
                idx += 1;
            }
            "italic" => {
                style = FontStyle::Italic;
                idx += 1;
            }
            "oblique" => {
                if let Some(next_tok) = toks.get(idx + 1) {
                    if let Some(deg) = parse_angle_deg(next_tok) {
                        style = FontStyle::Oblique(deg);
                        idx += 2;
                        continue;
                    }
                }
                style = FontStyle::Oblique(14.0);
                idx += 1;
            }
            "normal" | "bolder" | "lighter" => idx += 1,
            other => {
                if let Some(st) = parse_stretch_keyword(other) {
                    stretch = st;
                    idx += 1;
                } else {
                    break;
                }
            }
        }
    }
    // Mandatory size — may carry an attached `/line-height` (`20px/1.5`).
    // An unparseable size makes the whole shorthand invalid.
    let size_tok = toks.get(idx)?;
    let (size_str, mut next) = match size_tok.split_once('/') {
        Some((s, lh)) if !s.is_empty() => (s, Some(lh)),
        _ => (*size_tok, None),
    };
    let size = size_px(size_str, fonts)?;
    idx += 1;
    // Detached `/line-height`: `20px / 1.5` or `20px /1.5`.
    if next.is_none() {
        if let Some(t) = toks.get(idx) {
            if *t == "/" {
                next = Some(*toks.get(idx + 1)?);
                idx += 2;
            } else if let Some(rest) = t.strip_prefix('/') {
                next = Some(rest);
                idx += 1;
            }
        }
    }
    let line_height = next.and_then(parse_line_height).map(|raw| match raw {
        LineHeightRaw::Normal => LineHeightSpec::Normal,
        LineHeightRaw::Number(n) => LineHeightSpec::Number(n),
        LineHeightRaw::Len(CssLength::Px(px)) => LineHeightSpec::Px(px),
        // em folds against the shorthand's NEW size (spec: line-height
        // computes after font-size within the shorthand); % behaves like a
        // number multiplier, matching the line-height longhand arm.
        LineHeightRaw::Len(CssLength::Em(n)) => LineHeightSpec::Px(n * size),
        LineHeightRaw::Len(CssLength::Rem(n)) => LineHeightSpec::Px(n * fonts.root),
        LineHeightRaw::Len(CssLength::Percent(p)) => LineHeightSpec::Number(p / 100.0),
        LineHeightRaw::Len(CssLength::Vw(n)) => LineHeightSpec::Px(n * fonts.viewport_w / 100.0),
        LineHeightRaw::Len(CssLength::Vh(n)) => LineHeightSpec::Px(n * fonts.viewport_h / 100.0),
        LineHeightRaw::Len(CssLength::Vmin(n)) => {
            LineHeightSpec::Px(n * fonts.viewport_w.min(fonts.viewport_h) / 100.0)
        }
        LineHeightRaw::Len(CssLength::Vmax(n)) => {
            LineHeightSpec::Px(n * fonts.viewport_w.max(fonts.viewport_h) / 100.0)
        }
        // ch/ex fold at the 0.5em fallback, basis = the shorthand's new size.
        LineHeightRaw::Len(CssLength::Ch(n)) | LineHeightRaw::Len(CssLength::Ex(n)) => {
            LineHeightSpec::Px(n * 0.5 * size)
        }
    });
    // Mandatory family: the verbatim remainder (quoted names included).
    if idx >= toks.len() {
        return None;
    }
    let family = toks[idx..].join(" ");
    Some(FontShorthand {
        weight,
        style,
        stretch,
        size_px: Some(size),
        line_height,
        family,
        small_caps,
    })
}

/// Fold a font-size token from the shorthand against the context. `None`
/// when the token is not a parseable size (the whole shorthand is invalid
/// without one).
fn size_px(size_str: &str, fonts: &FontCtx) -> Option<f32> {
    parse_font_size_len(size_str).map(|l| {
        font_size_px(
            l,
            fonts.own,
            fonts.root,
            (fonts.viewport_w, fonts.viewport_h),
        )
    })
}

pub(crate) fn parse_font_weight(v: &str) -> Option<u16> {
    match v.trim() {
        "normal" => Some(400),
        "bold" => Some(700),
        other => {
            let n = other.parse::<u16>().ok()?;
            (1..=9).contains(&(n / 100)).then_some(n)
        }
    }
}
