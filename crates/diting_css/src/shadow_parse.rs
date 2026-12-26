//! Parsers for `box-shadow`, `text-shadow`, `mix-blend-mode`, backdrop blur.
//!
//! The public names stay re-exported from the crate root. This module names
//! the color, length, and math parsers a shadow layer resolves through.

use diting_dom::split_top_level_commas;

use crate::Color;
use crate::calc::eval_math_call;
use crate::color::parse_color;
use crate::geom::{FontCtx, Length, parse_css_length, resolve_len};

/// One parsed `box-shadow` layer (blitz#349 family, v1): offsets/blur/
/// spread in px (em/rem folded at cascade time), color resolved at parse
/// time (`currentColor` folds against the color value cascaded so far).
/// `inset` parses and reports through the CSSOM but the paint half is
/// outer-only for v1 — a documented divergence, not a parse failure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxShadow {
    pub dx: f32,
    pub dy: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub inset: bool,
}

/// One `text-shadow` layer (blitz#271 family): offset + optional blur
/// around a color. No spread, no `inset` — both are parse errors here.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextShadow {
    pub dx: f32,
    pub dy: f32,
    pub blur: f32,
    pub color: Color,
}

/// `mix-blend-mode` (#222): the mode an element's whole rendering composites
/// onto its backdrop with. The separable modes blend per channel; the last
/// four operate on the color's hue/saturation/luminosity triple instead.
/// `plus-lighter` is deliberately absent — it needs a second source plane
/// the compositing model here doesn't have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MixBlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

/// `box-shadow` v1 parser (blitz#349 family): comma-separated `<shadow>`
/// layers, each `<color>? && <length>{2,4} && inset?` in any order. Two
/// lengths minimum (dx, dy, then blur, then spread); a negative blur
/// invalidates the layer, a negative spread is legal. A missing color folds
/// against the `color` value cascaded so far (the spec's order-dependent
/// currentColor rule). `inset` layers parse and report through the CSSOM
/// but never reach the paint half — documented v1 divergence.
/// Maximum comma-separated layers accepted in a single `box-shadow` or
/// `text-shadow` declaration (prevents thousands of blur/SDF passes from a
/// tiny hostile stylesheet).
const MAX_SHADOW_LAYERS: usize = 128;

pub fn parse_box_shadow(
    value: &str,
    current_color: Option<Color>,
    fonts: &FontCtx,
) -> Option<Vec<BoxShadow>> {
    let parts = split_top_level_commas(value);
    if parts.len() > MAX_SHADOW_LAYERS {
        return None;
    }
    let mut layers = Vec::with_capacity(parts.len());
    for part in parts {
        let mut inset = false;
        let mut color: Option<Color> = None;
        let mut lengths: Vec<f32> = Vec::new();
        for tok in split_top_level_units(&part) {
            if tok.eq_ignore_ascii_case("inset") {
                if inset {
                    return None;
                }
                inset = true;
            } else if let Some(c) = parse_color(tok) {
                if color.is_some() {
                    return None;
                }
                color = Some(c);
            } else {
                if lengths.len() >= 4 {
                    return None;
                }
                lengths.push(resolve_shadow_len(tok, fonts)?);
            }
        }
        if lengths.len() < 2 {
            return None;
        }
        let blur = lengths.get(2).copied().unwrap_or(0.0);
        if blur < 0.0 {
            return None;
        }
        layers.push(BoxShadow {
            dx: lengths[0],
            dy: lengths[1],
            blur,
            spread: lengths.get(3).copied().unwrap_or(0.0),
            color: color.unwrap_or_else(|| current_color.unwrap_or(Color(0, 0, 0, 255))),
            inset,
        });
    }
    Some(layers)
}

/// `text-shadow` layers (blitz#271 family): `<color>? && <length>{2,3}` per
/// comma-separated layer — no 4th length, no `inset` (either is an invalid
/// declaration, not a parse-through), negative blur invalid, missing color
/// folds to currentColor like box-shadow.
pub fn parse_text_shadow(
    value: &str,
    current_color: Option<Color>,
    fonts: &FontCtx,
) -> Option<Vec<TextShadow>> {
    let parts = split_top_level_commas(value);
    if parts.len() > MAX_SHADOW_LAYERS {
        return None;
    }
    let mut layers = Vec::with_capacity(parts.len());
    for part in parts {
        let mut color: Option<Color> = None;
        let mut lengths: Vec<f32> = Vec::new();
        for tok in split_top_level_units(&part) {
            if tok.eq_ignore_ascii_case("inset") {
                return None;
            } else if let Some(c) = parse_color(tok) {
                if color.is_some() {
                    return None;
                }
                color = Some(c);
            } else {
                if lengths.len() >= 3 {
                    return None;
                }
                lengths.push(resolve_shadow_len(tok, fonts)?);
            }
        }
        if lengths.len() < 2 {
            return None;
        }
        let blur = lengths.get(2).copied().unwrap_or(0.0);
        if blur < 0.0 {
            return None;
        }
        layers.push(TextShadow {
            dx: lengths[0],
            dy: lengths[1],
            blur,
            color: color.unwrap_or_else(|| current_color.unwrap_or(Color(0, 0, 0, 255))),
        });
    }
    Some(layers)
}

/// `mix-blend-mode` (#222): one of the 16 spec keywords, else a parse
/// error (the prior computed value stands). Case-sensitive like the
/// keywords' lowercase spellings in Chrome's parser.
pub fn parse_mix_blend_mode(value: &str) -> Option<MixBlendMode> {
    Some(match value {
        "normal" => MixBlendMode::Normal,
        "multiply" => MixBlendMode::Multiply,
        "screen" => MixBlendMode::Screen,
        "overlay" => MixBlendMode::Overlay,
        "darken" => MixBlendMode::Darken,
        "lighten" => MixBlendMode::Lighten,
        "color-dodge" => MixBlendMode::ColorDodge,
        "color-burn" => MixBlendMode::ColorBurn,
        "hard-light" => MixBlendMode::HardLight,
        "soft-light" => MixBlendMode::SoftLight,
        "difference" => MixBlendMode::Difference,
        "exclusion" => MixBlendMode::Exclusion,
        "hue" => MixBlendMode::Hue,
        "saturation" => MixBlendMode::Saturation,
        "color" => MixBlendMode::Color,
        "luminosity" => MixBlendMode::Luminosity,
        _ => return None,
    })
}

/// `backdrop-filter` / `-webkit-backdrop-filter` filter-function list parser:
/// accepts whitespace-separated CSS filter functions (`blur(<length>)` plus
/// standard companion functions `saturate`, `brightness`, `contrast`,
/// `opacity`, `grayscale`, `sepia`, `hue-rotate`, `invert`, `drop-shadow`).
/// Multiple `blur()` calls combine by Gaussian convolution (`sqrt(sum(r_i^2))`).
/// Returns `None` on malformed syntax, unknown functions, negative or `%` blur
/// lengths, or lists containing no `blur()` function (paint only models blur).
pub fn parse_backdrop_blur(value: &str, fonts: &FontCtx) -> Option<f32> {
    let bytes = value.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut count = 0usize;
    let mut has_blur = false;
    let mut blur_sq_sum = 0.0f64;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        count += 1;
        if count > MAX_SHADOW_LAYERS {
            return None;
        }
        let name_start = i;
        while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
            i += 1;
        }
        if i == name_start || i >= len || bytes[i] != b'(' {
            return None;
        }
        let name = &value[name_start..i];
        i += 1; // consume '('
        let arg_start = i;
        let mut depth = 1usize;
        while i < len && depth > 0 {
            match bytes[i] {
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
            if depth > 0 {
                i += 1;
            }
        }
        if depth != 0 {
            return None;
        }
        let inner = value[arg_start..i].trim();
        i += 1; // consume matching ')'
        // Adjacent non-whitespace after ')' is only valid if another function starts cleanly.
        if name.eq_ignore_ascii_case("blur") {
            if inner.is_empty() {
                return None;
            }
            let px = resolve_shadow_len(inner, fonts)?;
            if px < 0.0 {
                return None;
            }
            has_blur = true;
            blur_sq_sum += (px as f64) * (px as f64);
        } else if !is_valid_non_blur_filter_fn(name, inner) {
            return None;
        }
    }

    if !has_blur {
        return None;
    }
    let total = blur_sq_sum.sqrt() as f32;
    total.is_finite().then_some(total)
}

fn is_valid_non_blur_filter_fn(name: &str, inner: &str) -> bool {
    if inner.is_empty() {
        return false;
    }
    let low = name.to_ascii_lowercase();
    match low.as_str() {
        "saturate" | "brightness" | "contrast" | "opacity" | "grayscale" | "sepia" | "invert" => {
            if inner.len() >= 6 && inner[..5].eq_ignore_ascii_case("calc(") && inner.ends_with(')')
            {
                return true;
            }
            let num = inner.strip_suffix('%').unwrap_or(inner);
            num.parse::<f32>().is_ok_and(|v| v.is_finite() && v >= 0.0)
        }
        "hue-rotate" => {
            if inner == "0"
                || (inner.len() >= 6
                    && inner[..5].eq_ignore_ascii_case("calc(")
                    && inner.ends_with(')'))
            {
                return true;
            }
            let low_arg = inner.to_ascii_lowercase();
            let num = low_arg
                .strip_suffix("grad")
                .or_else(|| low_arg.strip_suffix("turn"))
                .or_else(|| low_arg.strip_suffix("deg"))
                .or_else(|| low_arg.strip_suffix("rad"));
            num.is_some_and(|n| n.parse::<f32>().is_ok_and(|v| v.is_finite()))
        }
        "drop-shadow" => true,
        _ => false,
    }
}

/// Shadow lengths resolve em/rem against the cascade fonts and fold calc();
/// % is rejected (it would need the shadow receiver's box).
fn resolve_shadow_len(val: &str, fonts: &FontCtx) -> Option<f32> {
    if let Some(Length::Px(px)) = eval_math_call(val, fonts) {
        return px.is_finite().then_some(px);
    }
    match parse_css_length(val.trim()).map(|l| resolve_len(l, fonts)) {
        Some(Length::Px(px)) if px.is_finite() => Some(px),
        _ => None,
    }
}

/// Whitespace split at parenthesis depth 0 — the functional token
/// (`rgb(0 0 0 / 50%)`) stays whole, its inner spaces unsplit.
fn split_top_level_units(value: &str) -> Vec<&str> {
    let mut units = Vec::new();
    let mut depth = 0usize;
    let mut start: Option<usize> = None;
    for (i, b) in value.bytes().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ if b.is_ascii_whitespace() && depth == 0 => {
                if let Some(s) = start.take() {
                    units.push(&value[s..i]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
    }
    if let Some(s) = start {
        units.push(&value[s..]);
    }
    units
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round41_shadow_and_backdrop_blur_reject_non_finite_lengths() {
        let fonts = FontCtx::default();
        assert!(parse_box_shadow("0 0 1e39px red", None, &fonts).is_none());
        assert!(parse_text_shadow("0 0 1e39px red", None, &fonts).is_none());
        assert!(parse_backdrop_blur("blur(1e39px)", &fonts).is_none());
        assert!(parse_box_shadow("2px 4px 6px red", None, &fonts).is_some());
        assert_eq!(parse_backdrop_blur("blur(8px)", &fonts), Some(8.0));
    }
}
