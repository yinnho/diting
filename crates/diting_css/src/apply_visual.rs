//! Declaration appliers: display, paint, font, box model, text sizing.
//!
//! `apply_one` dispatches into these. This module names the keyword
//! parsers, the length helpers, and the color probe each property reads.

use crate::apply_decl::scheme_dark_of;
use crate::calc;
use crate::color::{self, parse_color};
use crate::color_modern::ModernColor;
use crate::computed::ComputedStyle;
use crate::font_shorthand::{
    parse_font_shorthand, parse_font_stretch_val, parse_font_style_val, parse_font_weight,
};
use crate::geom::{
    clamp_finite_px, parse_css_length, parse_line_height, resolve_len, Color, CssLength, FontCtx,
    Length, LineHeightRaw, LineHeightSpec, Sides, SvgPaint,
};
use crate::len_parse::{
    css_box_offset, css_len, css_len_sizing, expand_sides, parse_font_size_len, set_side,
    sides_no_auto, split_sides, CssF32,
};
use crate::style_kw::{
    border_style_kw, parse_outline_offset_kw, parse_outline_shorthand, parse_outline_style_kw,
    parse_outline_width_kw, parse_text_decoration, parse_text_decoration_shorthand, BorderCollapse,
    BorderStyle, BorderStyleKw, DecoStyle, DecoThick, Display, FontVariantEmoji,
    FontVariantPosition, OutlineStyleParse, OutlineWidthParse, OverflowWrap, TableLayout,
    VerticalAlign, WebkitBoxKind, WhiteSpaceCollapse, WritingMode,
};
use crate::text_align::{TextAlign, TextAlignLast, TextDirection, TextTransform};
use crate::ua::parse_list_style_type;

/// Cap multi-entry CSS image/gradient lists (`background-image`, `mask-image`,
/// `background`, `mask`) so adversarial 10,000-layer or 10,000-stop gradients
/// cannot blow up memory or CPU during CSSOM color rewriting or paint.
const MAX_IMAGE_LAYERS: usize = 128;
const MAX_GRADIENT_ARGS: usize = 257; // 256 color stops + optional direction/position
const MAX_IMAGE_PAREN_DEPTH: usize = 32;

fn valid_image_list(v: &str) -> bool {
    let bytes = v.as_bytes();
    let mut i = 0usize;
    let mut layers = 1usize;
    let mut depth = 0usize;
    // Stack tracking (paren_depth, comma_count) for active `*-gradient(` calls.
    let mut grad_stack: Vec<(usize, usize)> = Vec::new();
    let mut quote: Option<u8> = None;
    let mut ident_start: Option<usize> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                ident_start = None;
                quote = Some(b);
                i += 1;
            }
            b'(' => {
                let fn_name = ident_start.map(|s| &v[s..i]).unwrap_or("");
                ident_start = None;
                // Skip unquoted `url(...)` payloads verbatim so commas inside
                // data URIs never count as layer or gradient separators.
                if fn_name.eq_ignore_ascii_case("url") {
                    i += 1;
                    let mut uq: Option<u8> = None;
                    while i < bytes.len() {
                        let c = bytes[i];
                        if let Some(q) = uq {
                            if c == b'\\' {
                                i += 2;
                                continue;
                            }
                            if c == q {
                                uq = None;
                            }
                        } else if c == b'"' || c == b'\'' {
                            uq = Some(c);
                        } else if c == b')' {
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
                depth += 1;
                if depth > MAX_IMAGE_PAREN_DEPTH {
                    return false;
                }
                if fn_name.len() >= 8
                    && fn_name.as_bytes()[fn_name.len() - 8..].eq_ignore_ascii_case(b"gradient")
                {
                    grad_stack.push((depth, 1));
                }
                i += 1;
            }
            b')' => {
                ident_start = None;
                if grad_stack.last().is_some_and(|&(gd, _)| gd == depth) {
                    grad_stack.pop();
                }
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b',' => {
                ident_start = None;
                if depth == 0 {
                    layers += 1;
                    if layers > MAX_IMAGE_LAYERS {
                        return false;
                    }
                } else if let Some(top) = grad_stack.last_mut() {
                    if top.0 == depth {
                        top.1 += 1;
                        if top.1 > MAX_GRADIENT_ARGS {
                            return false;
                        }
                    }
                }
                i += 1;
            }
            c if c.is_ascii_alphanumeric() || c == b'-' || c == b'_' => {
                if ident_start.is_none() {
                    ident_start = Some(i);
                }
                i += 1;
            }
            _ => {
                ident_start = None;
                i += 1;
            }
        }
    }
    true
}

/// One parenthesis-aware token, lowercased. A second token rejects the
/// longhand (`outline-style: dotted solid` is invalid).
fn one_token(v: &str) -> Option<String> {
    let toks = split_sides(v);
    if toks.len() == 1 {
        Some(toks[0].to_ascii_lowercase())
    } else {
        None
    }
}

/// `apply_one` family: display, table and list layout keywords, vertical-align.
/// `None` = not this family's property; the caller tries the next one.
pub(crate) fn apply_display(
    style: &mut ComputedStyle,
    name: &str,
    _value: &str,
    v: &str,
    fonts: &FontCtx,
) -> Option<bool> {
    Some(match name {
        "display" => {
            // inline-flex/inline-grid (#107) and inline-table (its follow-up):
            // Fusion's .next-input family is `display: inline-table;
            // width: 200px` with `width: 100%` inputs inside — dropping the
            // declaration (the pre-#107 behavior for each missing value)
            // left 32 inputs at width 0 on the Tmall publish page. taffy
            // only needs the container mode, so they map onto plain
            // Flex/Grid/Table; the outer inline participation is a
            // refinement, not a correctness requirement.
            // -webkit-box (#275): the legacy-flexbox line-clamp display.
            // Before this arm existed the declaration DROPPED, so every
            // -webkit-box page already lived with plain block geometry —
            // mapping to Block/InlineBlock changes nothing about layout,
            // it only arms the clamp gate (see clamp_lines). The flag
            // resets on any later valid display declaration.
            let norm = v.split_whitespace().collect::<Vec<_>>().join(" ");
            let v_norm = norm.as_str();
            let webkit_box = match v_norm {
                "-webkit-box" => Some(WebkitBoxKind::Box),
                "-webkit-inline-box" => Some(WebkitBoxKind::InlineBox),
                _ => None,
            };
            style.display = match v_norm {
                "block"
                | "flow-root"
                | "block flow"
                | "block flow-root"
                | "block ruby"
                | "ruby block"
                | "list-item"
                | "block list-item"
                | "list-item block"
                | "list-item block flow" => Some(Display::Block),
                "inline"
                | "inline flow"
                | "inline ruby"
                | "ruby inline"
                | "contents"
                | "inline list-item"
                | "inline flow list-item"
                | "list-item inline"
                | "ruby" => Some(Display::Inline),
                "inline-block" | "inline flow-root" => Some(Display::InlineBlock),
                "flex" | "inline-flex" | "block flex" | "inline flex" => Some(Display::Flex),
                "grid" | "inline-grid" | "block grid" | "inline grid" => Some(Display::Grid),
                "table" | "inline-table" | "block table" | "inline table" => Some(Display::Table),
                "table-row" | "table-header-group" | "table-row-group" | "table-footer-group" => {
                    Some(Display::TableRow)
                }
                "table-cell" => Some(Display::TableCell),
                "table-caption" => Some(Display::TableCaption),
                "none" | "table-column" | "table-column-group" => Some(Display::None),
                "-webkit-box" => Some(Display::Block),
                "-webkit-inline-box" => Some(Display::InlineBlock),
                _ => return Some(false),
            };
            style.webkit_box = webkit_box;
            style.display_from_ua = false;
            style.display_inline_flex = matches!(v_norm, "inline-flex" | "inline flex");
            style.display_inline_grid = matches!(v_norm, "inline-grid" | "inline grid");
            style.display_inline_table = matches!(v_norm, "inline-table" | "inline table");
            style.display_contents = v_norm == "contents";
            style.display_inline_list_item = matches!(
                v_norm,
                "inline list-item" | "inline flow list-item" | "list-item inline"
            );
            true
        }
        "content-visibility" => {
            style.content_visibility = match v {
                "visible" => Some(crate::style_kw::ContentVisibility::Visible),
                "auto" => Some(crate::style_kw::ContentVisibility::Auto),
                "hidden" => Some(crate::style_kw::ContentVisibility::Hidden),
                _ => return Some(false),
            };
            true
        }
        "border-collapse" => {
            style.border_collapse = match v {
                "collapse" => Some(BorderCollapse::Collapse),
                "separate" => Some(BorderCollapse::Separate),
                _ => return Some(false),
            };
            true
        }
        "border-spacing" => {
            let parts: Vec<&str> = v.split_whitespace().collect();
            let parse_px = |tok: &str| -> Option<f32> {
                match parse_css_length(tok)? {
                    CssLength::Px(n) if n >= 0.0 => Some(n),
                    other => match resolve_len(other, fonts) {
                        Length::Px(n) if n >= 0.0 => Some(n),
                        _ => None,
                    },
                }
            };
            match parts.as_slice() {
                [a] => {
                    let Some(x) = parse_px(a) else {
                        return Some(false);
                    };
                    style.border_spacing = Some((x, x));
                    true
                }
                [a, b] => {
                    let (Some(x), Some(y)) = (parse_px(a), parse_px(b)) else {
                        return Some(false);
                    };
                    style.border_spacing = Some((x, y));
                    true
                }
                _ => return Some(false),
            }
        }
        "caption-side" => {
            style.caption_side_bottom = match v {
                "top" => false,
                "bottom" => true,
                _ => return Some(false),
            };
            true
        }
        "table-layout" => {
            style.table_layout = match v {
                "auto" => Some(TableLayout::Auto),
                "fixed" => Some(TableLayout::Fixed),
                _ => return Some(false),
            };
            true
        }
        "list-style-type" => {
            style.list_style_type = parse_list_style_type(v);
            true
        }
        "list-style-position" => {
            style.list_style_position_inside = match v {
                "inside" => Some(true),
                "outside" => Some(false),
                _ => return Some(false),
            };
            true
        }
        "list-style" => {
            // Shorthand: each token feeds its own slot (`type`, `position`);
            // images (url()) drop. `none` alone resets the marker type.
            let mut seen = false;
            for tok in v.split_whitespace() {
                if tok == "inside" {
                    style.list_style_position_inside = Some(true);
                    seen = true;
                    continue;
                }
                if tok == "outside" {
                    style.list_style_position_inside = Some(false);
                    seen = true;
                    continue;
                }
                if tok.starts_with("url(") {
                    continue;
                }
                if let Some(t) = parse_list_style_type(tok) {
                    style.list_style_type = Some(t);
                    seen = true;
                }
            }
            seen
        }
        "vertical-align" => {
            match v {
                "top" => style.vertical_align = Some(VerticalAlign::Top),
                "baseline" => style.vertical_align = Some(VerticalAlign::Baseline),
                "middle" => style.vertical_align = Some(VerticalAlign::Middle),
                "bottom" => style.vertical_align = Some(VerticalAlign::Bottom),
                "sub" => style.vertical_align = Some(VerticalAlign::Sub),
                "super" => style.vertical_align = Some(VerticalAlign::Super),
                _ => match parse_css_length(v).map(|l| resolve_len(l, fonts)) {
                    // Lengths resolve to px now (em against the element's own
                    // font-size); the % keeps its shape for the layout side,
                    // which resolves it against the element's line-height.
                    Some(Length::Px(px)) => style.vertical_align = Some(VerticalAlign::Length(px)),
                    Some(Length::Percent(p)) => {
                        style.vertical_align = Some(VerticalAlign::Percent(p))
                    }
                    _ => return Some(false),
                },
            }
            true
        }
        _ => return None,
    })
}

/// `apply_one` family: text decoration, color/color-scheme, SVG fill/stroke.
/// `None` = not this family's property; the caller tries the next one.
pub(crate) fn apply_paint_text(
    style: &mut ComputedStyle,
    name: &str,
    _value: &str,
    v: &str,
    _fonts: &FontCtx,
) -> Option<bool> {
    Some(match name {
        "text-decoration-line" => match parse_text_decoration(v, false) {
            Some(d) => {
                style.text_decoration_line = Some(d);
                true
            }
            None => false,
        },
        "text-decoration" => match parse_text_decoration_shorthand(v, _fonts) {
            Some(spec) => {
                style.text_decoration_line = Some(spec.line);
                style.text_decoration_style = spec.style;
                style.text_decoration_color = spec.color;
                style.text_decoration_thickness = spec.thick;
                true
            }
            None => false,
        },
        "text-decoration-style" => match v.trim().to_ascii_lowercase().as_str() {
            "solid" => {
                style.text_decoration_style = None;
                true
            }
            "double" => {
                style.text_decoration_style = Some(DecoStyle::Double);
                true
            }
            "dotted" => {
                style.text_decoration_style = Some(DecoStyle::Dotted);
                true
            }
            "dashed" => {
                style.text_decoration_style = Some(DecoStyle::Dashed);
                true
            }
            "wavy" => {
                style.text_decoration_style = Some(DecoStyle::Wavy);
                true
            }
            _ => false,
        },
        "text-decoration-color" => {
            if v.eq_ignore_ascii_case("currentcolor") {
                style.text_decoration_color = None;
                true
            } else {
                parse_color(v)
                    .map(|c| style.text_decoration_color = Some(c))
                    .is_some()
            }
        }
        "outline" => match parse_outline_shorthand(v, _fonts) {
            Some(spec) => {
                style.outline_style = spec.style;
                style.outline_color = spec.color;
                style.outline_width = spec.width;
                true
            }
            None => false,
        },
        "outline-style" => match one_token(v).and_then(|t| parse_outline_style_kw(&t)) {
            Some(OutlineStyleParse::NoneKw) => {
                style.outline_style = None;
                true
            }
            Some(OutlineStyleParse::Set(s)) => {
                style.outline_style = Some(s);
                true
            }
            None => false,
        },
        "outline-color" => match one_token(v) {
            Some(t) if t == "currentcolor" => {
                style.outline_color = None;
                true
            }
            Some(t) => parse_color(&t)
                .map(|c| style.outline_color = Some(c))
                .is_some(),
            None => false,
        },
        "outline-width" => match one_token(v).and_then(|t| parse_outline_width_kw(&t, _fonts)) {
            Some(OutlineWidthParse::Medium) => {
                style.outline_width = None;
                true
            }
            Some(OutlineWidthParse::Px(px)) => {
                style.outline_width = Some(Length::Px(px));
                true
            }
            None => false,
        },
        "outline-offset" => match one_token(v).and_then(|t| parse_outline_offset_kw(&t, _fonts)) {
            Some(px) => {
                style.outline_offset = Some(Length::Px(px));
                true
            }
            None => false,
        },
        "text-decoration-thickness" => match v.trim().to_ascii_lowercase().as_str() {
            "auto" => {
                style.text_decoration_thickness = None;
                true
            }
            "from-font" => {
                style.text_decoration_thickness = Some(DecoThick::FromFont);
                true
            }
            _ => match parse_css_length(v) {
                Some(len) => {
                    style.text_decoration_thickness =
                        Some(DecoThick::Len(resolve_len(len, _fonts)));
                    true
                }
                None => false,
            },
        },
        "color" => color::parse_color_with_scheme(v, scheme_dark_of(style))
            .map(|(c, m)| {
                style.color = Some(c);
                style.color_modern = m;
            })
            .is_some(),
        // `color-scheme` (#18): `normal` (or nothing) stores None — the gCS
        // face reports "normal" for both; authored `light`/`dark` token
        // lists store verbatim (lowercased). `only` and custom schemes fail
        // closed (declaration drops, stays normal) — v1 models the two
        // schemes light-dark() can resolve.
        "color-scheme" => {
            let toks: Vec<String> = v
                .split_whitespace()
                .map(|t| t.to_ascii_lowercase())
                .collect();
            if toks.is_empty() {
                false
            } else if toks.iter().all(|t| t == "normal") {
                style.color_scheme = None;
                true
            } else if toks.iter().all(|t| t == "light" || t == "dark") {
                style.color_scheme = Some(toks.join(" "));
                true
            } else {
                false
            }
        }
        // SVG presentation properties (svg v1): they cascade like any other
        // property — archify-class diagrams color shapes through classes +
        // custom properties (`fill: var(--frontend-fill)`), so the values
        // arrive here var()-substituted. `none` maps to a fully transparent
        // paint (both mean "draw nothing"); `currentColor` stays symbolic
        // and resolves against the element's inherited `color` at svg
        // compile time. url(#paint) references (gradients/patterns) drop
        // the declaration, falling back to inherited/attribute/default.
        "fill" | "stroke" => {
            let paint = if v.eq_ignore_ascii_case("none") {
                SvgPaint::Color(Color(0, 0, 0, 0))
            } else if v.eq_ignore_ascii_case("currentColor") {
                SvgPaint::CurrentColor
            } else {
                match parse_color(v) {
                    Some(c) => SvgPaint::Color(c),
                    None => return Some(false),
                }
            };
            if name == "fill" {
                style.svg_fill = Some(paint);
            } else {
                style.svg_stroke = Some(paint);
            }
            true
        }
        "stroke-width" => match v.css_f32() {
            Some(w) if w >= 0.0 => {
                style.svg_stroke_width = Some(w);
                true
            }
            _ => false,
        },
        "stroke-dasharray" => {
            const MAX_DASHARRAY_ITEMS: usize = 1024;
            let mut list = Vec::new();
            for t in v
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|t| !t.is_empty())
            {
                if list.len() >= MAX_DASHARRAY_ITEMS {
                    return Some(false);
                }
                match t.css_f32().filter(|n| n.is_finite() && *n >= 0.0) {
                    Some(n) => list.push(n),
                    None => return Some(false),
                }
            }
            if !list.is_empty() {
                style.svg_dasharray = Some(Box::new(list));
                true
            } else {
                false
            }
        }
        "stroke-dashoffset" => match v.css_f32() {
            Some(n) => {
                style.svg_dashoffset = Some(n);
                true
            }
            _ => false,
        },
        "visibility" => {
            style.visibility = match v {
                "visible" => Some(crate::style_kw::Visibility::Visible),
                "hidden" => Some(crate::style_kw::Visibility::Hidden),
                "collapse" => Some(crate::style_kw::Visibility::Collapse),
                _ => return Some(false),
            };
            style.visibility_declared = true;
            true
        }
        "pointer-events" => {
            let (none, bbox) = match v {
                "none" => (true, false),
                "bounding-box" | "all" => (false, true),
                "auto" | "visiblepainted" | "visiblefill" | "visiblestroke" | "visible"
                | "painted" | "fill" | "stroke" => (false, false),
                _ => return Some(false),
            };
            style.pointer_events_none = none;
            style.pointer_events_bounding_box = bbox;
            true
        }
        _ => return None,
    })
}

/// `apply_one` family: font shorthand, image/mask/clip-path layers, font-family, background.
/// `None` = not this family's property; the caller tries the next one.
pub(crate) fn apply_font_image(
    style: &mut ComputedStyle,
    name: &str,
    _value: &str,
    v: &str,
    fonts: &FontCtx,
) -> Option<bool> {
    Some(match name {
        // `font` shorthand: `[ <style> || <variant> || <weight> || <stretch> ]?
        // <size> [ / <line-height> ]? <family>`. font-style/variant/stretch
        // tokens are accepted and skipped (the style struct models none of
        // them); weight/size/line-height/family apply through the same parse
        // paths as the longhands. Per shorthand reset semantics the modeled
        // longhands reset to their initial first, so `font: 20px serif` on a
        // <b> clears the bold like Chrome (the expanded author-initial
        // declaration beats the UA bolder).
        "font" => match parse_font_shorthand(v, fonts) {
            Some(p) => {
                style.font_weight = Some(p.weight);
                style.font_style = Some(p.style);
                style.font_stretch = Some(p.stretch);
                style.line_height = Some(p.line_height.unwrap_or(LineHeightSpec::Normal));
                if let Some(px) = p.size_px {
                    style.font_size = Some(px);
                }
                style.font_family = Some(std::sync::Arc::from(p.family));
                // font-variant-caps is modeled now, so the shorthand reset
                // covers it too: `font: 20px serif` after small-caps drops
                // the caps like Chrome; `font: small-caps 20px serif` sets it.
                style.font_variant_caps = Some(p.small_caps);
                true
            }
            None => false,
        },
        "font-style" => match parse_font_style_val(v) {
            Some(st) => {
                style.font_style = Some(st);
                true
            }
            None => false,
        },
        "font-stretch" | "font-width" => match parse_font_stretch_val(v) {
            Some(st) => {
                style.font_stretch = Some(st);
                true
            }
            None => false,
        },
        // Raw passthrough: no parsed form, no layout effect — the CSSOM
        // layer reports it verbatim (var() already substituted upstream).
        "background-image" => {
            if !valid_image_list(v) {
                return Some(false);
            }
            style.background_image = Some(v.into());
            true
        }
        // Same raw passthrough as background-image; the CSSOM arm runs the
        // #17 stop re-serialization over it, so only sane image grammars
        // should land in the slot (#22).
        "mask-image" => {
            if !valid_image_list(v) {
                return Some(false);
            }
            let lower = v.to_ascii_lowercase();
            if v.eq_ignore_ascii_case("none")
                || lower.contains("gradient(")
                || lower.starts_with("url(")
                || lower.contains("image(")
                || lower.contains("cross-fade(")
                || lower.contains("element(")
            {
                style.mask_image = Some(v.into());
                true
            } else {
                false
            }
        }
        // `clip-path` raw store, the mask-image posture over shapes (#24):
        // basic shapes, url() references and `none`; anything else (a bare
        // color, a length) is invalid and drops like Chrome's recovery.
        "clip-path" => {
            let lower = v.to_ascii_lowercase();
            if v.eq_ignore_ascii_case("none")
                || lower.starts_with("url(")
                || lower.contains("circle(")
                || lower.contains("ellipse(")
                || lower.contains("inset(")
                || lower.contains("rect(")
                || lower.contains("xywh(")
                || lower.contains("polygon(")
                || lower.contains("path(")
            {
                style.clip_path = Some(v.to_string());
                true
            } else {
                false
            }
        }
        "clip" => {
            let lower = v.to_ascii_lowercase();
            if lower == "auto" || lower == "none" {
                style.clip = None;
                true
            } else if lower.starts_with("rect(") && lower.ends_with(')') {
                style.clip = Some(v.into());
                true
            } else {
                false
            }
        }
        // `mask` shorthand: the `background` posture over mask-image —
        // paren-aware split, gradient/url tokens feed mask_image (layers
        // comma-joined, Chrome-style), `none` and the repeat/position/clip/
        // composite/mode keywords are recognized and ignored (Chrome
        // expands eight longhands; only the image one is modeled, #22).
        // Shorthand resets first like every CSS shorthand.
        "mask" => {
            if !valid_image_list(v) {
                return Some(false);
            }
            style.mask_image = None;
            let mut layers: Vec<&str> = Vec::new();
            let mut applied = false;
            for tok in split_sides(v) {
                let t = tok.trim_end_matches(',');
                if t.to_ascii_lowercase().contains("gradient(") || t.starts_with("url(") {
                    if layers.len() >= MAX_IMAGE_LAYERS {
                        return Some(false);
                    }
                    layers.push(t);
                    applied = true;
                } else if t.eq_ignore_ascii_case("none") {
                    applied = true;
                }
            }
            if !layers.is_empty() {
                style.mask_image = Some(layers.join(", ").into_boxed_str());
            }
            applied
        }
        // Same posture as background-image: the author's stack, verbatim.
        "font-family" => {
            style.font_family = Some(std::sync::Arc::from(v));
            true
        }
        "background-color" => color::parse_color_with_scheme(v, scheme_dark_of(style))
            .map(|(c, m)| {
                style.background_color = Some(c);
                style.background_color_modern = m;
            })
            .is_some(),
        // `background` shorthand: paren-aware token split, then classify —
        // a *-gradient(...) function feeds background_image (the paint
        // layer parses it there), a color token feeds background_color;
        // repeat/position/attachment tokens are accepted and ignored (v1
        // models no other layer longhand). Like every CSS shorthand it
        // RESETS the sub-longhands first — both modeled ones — so
        // `background: #fff` after a gradient clears the image and
        // `background: none` after `background-color: red` clears the
        // color (css-backgrounds-3 §3).
        "background" => {
            if !valid_image_list(v) {
                return Some(false);
            }
            style.background_image = None;
            style.background_color = None;
            style.background_color_modern = None;
            style.background_position_x = None;
            style.background_position_y = None;
            let mut applied = false;
            let mut pos_toks: Vec<&str> = Vec::new();
            for tok in split_sides(v) {
                let t = tok.trim();
                if let Some((c, m)) = color::parse_color_with_scheme(t, scheme_dark_of(style)) {
                    style.background_color = Some(c);
                    style.background_color_modern = m;
                    applied = true;
                } else if t.to_ascii_lowercase().contains("gradient(")
                    || t.to_ascii_lowercase().starts_with("url(")
                {
                    style.background_image = Some(t.into());
                    applied = true;
                } else if matches!(
                    t.to_ascii_lowercase().as_str(),
                    "left" | "right" | "top" | "bottom" | "center"
                ) {
                    pos_toks.push(t);
                    applied = true;
                } else if t.eq_ignore_ascii_case("none") {
                    // Recognized layer values this slice doesn't model.
                    applied = true;
                }
            }
            if !pos_toks.is_empty() {
                let joined = pos_toks.join(" ");
                if let Some((bx, by)) = parse_bg_pos_pair(&joined, fonts) {
                    style.background_position_x = Some(bx);
                    style.background_position_y = Some(by);
                }
            }
            applied
        }
        _ => return None,
    })
}

/// `apply_one` family: margins, paddings, borders.
/// `None` = not this family's property; the caller tries the next one.
pub(crate) fn apply_box_model(
    style: &mut ComputedStyle,
    name: &str,
    _value: &str,
    v: &str,
    fonts: &FontCtx,
) -> Option<bool> {
    let len = |val: &str| css_len(val, fonts);
    Some(match name {
        "margin" => {
            let sides = expand_sides(v, fonts);
            style.margin = sides;
            true
        }
        "padding" => {
            // `auto` is illegal for padding: drop the declaration entirely
            // (CSS invalid-declaration recovery).
            let sides = expand_sides(v, fonts);
            match sides_no_auto(&sides) {
                Some(clean) => {
                    style.padding = clean;
                    true
                }
                None => false,
            }
        }
        "margin-top" | "margin-right" | "margin-bottom" | "margin-left" => {
            let len = if v.eq_ignore_ascii_case("auto") {
                Some(Length::Auto)
            } else {
                len(v)
            };
            set_side(&mut style.margin, name, len);
            true
        }
        "padding-top" | "padding-right" | "padding-bottom" | "padding-left" => {
            // padding: auto is illegal - drop the declaration.
            if v.eq_ignore_ascii_case("auto") {
                return Some(false);
            }
            set_side(&mut style.padding, name, len(v));
            true
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
            // <border-width> || <border-style> || <color>, any order. Parse
            // everything first and only then apply: an unparseable token
            // drops the WHOLE declaration (CSS invalid-declaration recovery),
            // with no partial side effects.
            let mut width: Option<Length> = None;
            let mut line: Option<Option<BorderStyle>> = None; // Some(None) = explicit none
            let mut color: Option<Color> = None;
            let mut color_modern: Option<ModernColor> = None;
            for tok in split_sides(v) {
                let w = len(tok).or(match tok {
                    "thin" => Some(Length::Px(1.0)),
                    "medium" => Some(Length::Px(3.0)),
                    "thick" => Some(Length::Px(5.0)),
                    _ => None,
                });
                if let Some(l) = w {
                    width = Some(l);
                    continue;
                }
                match border_style_kw(tok) {
                    BorderStyleKw::Line(bs) => line = Some(Some(bs)),
                    BorderStyleKw::NoBorder => line = Some(None),
                    BorderStyleKw::NotAStyle => {
                        match color::parse_color_with_scheme(tok, scheme_dark_of(style)) {
                            Some((c, m)) => {
                                color = Some(c);
                                color_modern = m;
                            }
                            None => return Some(false),
                        }
                    }
                }
            }
            if let Some(l) = width {
                match name {
                    "border" => {
                        style.border_width = Sides {
                            top: Some(l),
                            right: Some(l),
                            bottom: Some(l),
                            left: Some(l),
                        };
                    }
                    "border-top" => style.border_width.top = Some(l),
                    "border-right" => style.border_width.right = Some(l),
                    "border-bottom" => style.border_width.bottom = Some(l),
                    "border-left" => style.border_width.left = Some(l),
                    _ => unreachable!(),
                }
            }
            match line {
                Some(Some(bs)) => style.border_style = Some(bs),
                Some(None) => style.border_style = None,
                None => {}
            }
            if let Some(c) = color {
                style.border_color = Some(c);
                style.border_color_modern = color_modern;
            }
            width.is_some() || line.is_some() || color.is_some()
        }
        // Per-side width longhands: `border: 1px solid; border-top-width: 0`
        // must leave the other three sides intact (Chrome shows a three-sided
        // outline there — blitz#837's repro shape). The property used to be
        // unknown here, so the side kept the shorthand's width.
        "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width" => {
            let l = match v {
                "thin" => Some(Length::Px(1.0)),
                "medium" => Some(Length::Px(3.0)),
                "thick" => Some(Length::Px(5.0)),
                _ => len(v),
            };
            let Some(l) = l else { return Some(false) };
            match name {
                "border-top-width" => style.border_width.top = Some(l),
                "border-right-width" => style.border_width.right = Some(l),
                "border-bottom-width" => style.border_width.bottom = Some(l),
                _ => style.border_width.left = Some(l),
            }
            true
        }
        "border-width" => {
            let sides = expand_sides(v, fonts);
            style.border_width = sides;
            sides.top.is_some()
        }
        "border-style" => {
            // Uniform keyword only (per-side style lists are later batches).
            match border_style_kw(v) {
                BorderStyleKw::Line(bs) => {
                    style.border_style = Some(bs);
                    true
                }
                BorderStyleKw::NoBorder => {
                    style.border_style = None;
                    true
                }
                BorderStyleKw::NotAStyle => false,
            }
        }
        "border-color" => color::parse_color_with_scheme(v, scheme_dark_of(style))
            .map(|(c, m)| {
                style.border_color = Some(c);
                style.border_color_modern = m;
            })
            .is_some(),
        _ => return None,
    })
}

/// Largest computed font-size in px. Glyph rasterisation sizes buffers from
/// the font-size, so an unbounded (or non-finite) value would allocate
/// without limit; 10000px is far past anything a real page renders.
pub(crate) const MAX_FONT_SIZE_PX: f32 = 10_000.0;

/// Clamp a resolved font-size to `[0, MAX_FONT_SIZE_PX]`; a non-finite size
/// falls back to `fallback` (the parent's size, or the 16px default).
pub(crate) fn sanitize_font_size(px: f32, fallback: f32) -> f32 {
    let px = if px.is_finite() {
        px
    } else if fallback.is_finite() {
        fallback
    } else {
        16.0
    };
    px.clamp(0.0, MAX_FONT_SIZE_PX)
}

/// `apply_one` family: font-size, width/height, text alignment and spacing.
/// `None` = not this family's property; the caller tries the next one.
pub(crate) fn apply_text_sizing(
    style: &mut ComputedStyle,
    name: &str,
    _value: &str,
    v: &str,
    fonts: &FontCtx,
) -> Option<bool> {
    let len = |val: &str| css_len(val, fonts);
    let len_sizing = |val: &str| css_len_sizing(val, fonts);
    Some(match name {
        "font-size" => {
            // Resolved by the cascade's font-size pre-pass (em/% need the
            // PARENT font-size); here only px/keywords can apply directly.
            // em/rem/% handled by the pre-pass, not this arm.
            parse_font_size_len(v)
                .map(|l| {
                    if let CssLength::Px(px) = l {
                        let fallback = style.font_size.unwrap_or(16.0);
                        style.font_size = Some(sanitize_font_size(px, fallback))
                    }
                })
                .is_some()
        }
        "width" => {
            // `auto` is a LEGAL value (None IS the auto slot) — dropping it
            // would strand an earlier `width: 200px` past an intended reset,
            // the #65 height trap in miniature. Everything else that fails
            // to reduce is a parse-time drop in Chrome: the already-cascaded
            // slot survives untouched (box_offset posture, #334).
            if v.eq_ignore_ascii_case("auto") {
                style.width = None;
                style.width_expr = None;
                return Some(true);
            }
            match (len_sizing(v), calc::pct_math(v, fonts)) {
                (Some(l), _) => {
                    style.width = Some(l);
                    style.width_expr = None;
                    true
                }
                (None, Some((l, e))) => {
                    style.width = Some(l);
                    style.width_expr = Some(e);
                    true
                }
                (None, None) => false,
            }
        }
        // `height: auto` must APPLY as Length::Auto, not drop: `auto` is a
        // legal value, and dropping the declaration leaves an earlier
        // `height: 100%` standing — a print block's `html,body{height:auto}`
        // then never clears the screen value, so the §10.5 fold (#65) has
        // nothing to fold (the computed height stays a viewport percent and
        // the deck stays pinned at one screen tall).
        "height" => {
            let l = if v.eq_ignore_ascii_case("auto") {
                Some(Length::Auto)
            } else {
                len(v)
            };
            l.map(|l| style.height = Some(l)).is_some()
        }
        "inline-size" | "block-size" => {
            let is_vert = matches!(
                style.writing_mode,
                Some(
                    WritingMode::VerticalRl
                        | WritingMode::VerticalLr
                        | WritingMode::SidewaysRl
                        | WritingMode::SidewaysLr
                )
            );
            let maps_to_width = (name == "inline-size") != is_vert;
            if maps_to_width {
                if v.eq_ignore_ascii_case("auto") {
                    style.width = None;
                    style.width_expr = None;
                    return Some(true);
                }
                match (len_sizing(v), calc::pct_math(v, fonts)) {
                    (Some(l), _) => {
                        style.width = Some(l);
                        style.width_expr = None;
                        true
                    }
                    (None, Some((l, e))) => {
                        style.width = Some(l);
                        style.width_expr = Some(e);
                        true
                    }
                    (None, None) => false,
                }
            } else {
                let l = if v.eq_ignore_ascii_case("auto") {
                    Some(Length::Auto)
                } else {
                    len(v)
                };
                l.map(|l| style.height = Some(l)).is_some()
            }
        }
        "min-inline-size" | "min-block-size" => {
            let is_vert = matches!(
                style.writing_mode,
                Some(
                    WritingMode::VerticalRl
                        | WritingMode::VerticalLr
                        | WritingMode::SidewaysRl
                        | WritingMode::SidewaysLr
                )
            );
            let maps_to_width = (name == "min-inline-size") != is_vert;
            if maps_to_width {
                if v.eq_ignore_ascii_case("auto") {
                    style.min_width = None;
                    style.min_width_expr = None;
                    return Some(true);
                }
                style.min_width = len(v);
                style.min_width_expr = None;
                if let (None, Some((l, e))) = (style.min_width, calc::pct_math(v, fonts)) {
                    (style.min_width, style.min_width_expr) = (Some(l), Some(e));
                }
                style.min_width.is_some()
            } else {
                if v.eq_ignore_ascii_case("auto") {
                    style.min_height = None;
                    return Some(true);
                }
                style.min_height = len(v);
                style.min_height.is_some()
            }
        }
        "max-inline-size" | "max-block-size" => {
            let is_vert = matches!(
                style.writing_mode,
                Some(
                    WritingMode::VerticalRl
                        | WritingMode::VerticalLr
                        | WritingMode::SidewaysRl
                        | WritingMode::SidewaysLr
                )
            );
            let maps_to_width = (name == "max-inline-size") != is_vert;
            if maps_to_width {
                if v.eq_ignore_ascii_case("none") {
                    style.max_width = None;
                    style.max_width_expr = None;
                    return Some(true);
                }
                style.max_width = len(v);
                style.max_width_expr = None;
                if let (None, Some((l, e))) = (style.max_width, calc::pct_math(v, fonts)) {
                    (style.max_width, style.max_width_expr) = (Some(l), Some(e));
                }
                style.max_width.is_some()
            } else {
                if v.eq_ignore_ascii_case("none") {
                    style.max_height = None;
                    return Some(true);
                }
                style.max_height = len(v);
                style.max_height.is_some()
            }
        }
        "inset-block-start" => css_box_offset(&mut style.top, v, fonts),
        "inset-block-end" => css_box_offset(&mut style.bottom, v, fonts),
        "inset-inline-start" => css_box_offset(&mut style.left, v, fonts),
        "inset-inline-end" => css_box_offset(&mut style.right, v, fonts),
        "inset-block" | "inset-inline" => {
            let parts = split_sides(v);
            let (first, second) = match parts.as_slice() {
                [one] => (*one, *one),
                [a, b] => (*a, *b),
                _ => return Some(false),
            };
            let parse_part = |tok: &str| -> Result<Option<Length>, ()> {
                if tok.eq_ignore_ascii_case("auto") {
                    Ok(None)
                } else {
                    len(tok).map(Some).ok_or(())
                }
            };
            let (Ok(a), Ok(b)) = (parse_part(first), parse_part(second)) else {
                return Some(false);
            };
            if name == "inset-block" {
                style.top = a;
                style.bottom = b;
            } else {
                style.left = a;
                style.right = b;
            }
            true
        }
        "font-weight" => {
            let weight = parse_font_weight(v);
            style.font_weight = weight;
            weight.is_some()
        }
        "line-height" => parse_line_height(v)
            .map(|raw| {
                style.line_height = Some(match raw {
                    LineHeightRaw::Normal => LineHeightSpec::Normal,
                    LineHeightRaw::Number(n) => LineHeightSpec::Number(clamp_finite_px(n)),
                    LineHeightRaw::Len(CssLength::Px(px)) => {
                        LineHeightSpec::Px(clamp_finite_px(px))
                    }
                    // em/rem fold against the element's OWN font-size (the
                    // cascade's FontCtx carries it); % behaves like a number.
                    LineHeightRaw::Len(CssLength::Em(n)) => {
                        LineHeightSpec::Px(clamp_finite_px(n * fonts.own))
                    }
                    LineHeightRaw::Len(CssLength::Rem(n)) => {
                        LineHeightSpec::Px(clamp_finite_px(n * fonts.root))
                    }
                    LineHeightRaw::Len(CssLength::Percent(p)) => {
                        LineHeightSpec::Number(clamp_finite_px(p / 100.0))
                    }
                    LineHeightRaw::Len(CssLength::Vw(n)) => {
                        LineHeightSpec::Px(clamp_finite_px(n * fonts.viewport_w / 100.0))
                    }
                    LineHeightRaw::Len(CssLength::Vh(n)) => {
                        LineHeightSpec::Px(clamp_finite_px(n * fonts.viewport_h / 100.0))
                    }
                    LineHeightRaw::Len(CssLength::Vmin(n)) => LineHeightSpec::Px(clamp_finite_px(
                        n * fonts.viewport_w.min(fonts.viewport_h) / 100.0,
                    )),
                    LineHeightRaw::Len(CssLength::Vmax(n)) => LineHeightSpec::Px(clamp_finite_px(
                        n * fonts.viewport_w.max(fonts.viewport_h) / 100.0,
                    )),
                    // ch/ex fold at the same 0.5em fallback as resolve_len.
                    LineHeightRaw::Len(CssLength::Ch(n)) | LineHeightRaw::Len(CssLength::Ex(n)) => {
                        LineHeightSpec::Px(clamp_finite_px(n * 0.5 * fonts.own))
                    }
                })
            })
            .is_some(),
        "text-align" => {
            style.text_align = match v {
                "left" => Some(TextAlign::Left),
                "start" => Some(TextAlign::Start),
                "center" => Some(TextAlign::Center),
                "right" => Some(TextAlign::Right),
                "end" => Some(TextAlign::End),
                // Consumed as start by layout (no stretch machinery, #214) —
                // parsing it keeps the computed face honest and lets
                // text-align-last target justify paragraphs' last line.
                "justify" => Some(TextAlign::Justify),
                _ => return Some(false),
            };
            true
        }
        "text-align-last" => {
            style.text_align_last = match v {
                "auto" => Some(TextAlignLast::Auto),
                "left" => Some(TextAlignLast::Left),
                "start" => Some(TextAlignLast::Start),
                "center" => Some(TextAlignLast::Center),
                "right" => Some(TextAlignLast::Right),
                "end" => Some(TextAlignLast::End),
                "justify" => Some(TextAlignLast::Justify),
                _ => return Some(false),
            };
            true
        }
        "direction" => {
            style.direction = match v {
                "ltr" => Some(TextDirection::Ltr),
                "rtl" => Some(TextDirection::Rtl),
                _ => return Some(false),
            };
            true
        }
        "word-spacing" => {
            // `normal` is the explicit initial; px lengths (negative allowed)
            // apply as-is, em/rem fold against the font context. Percent is
            // relative to the containing block's inline advance (needs
            // geometry this layer lacks) — rejected like other %-lengths.
            if v.eq_ignore_ascii_case("normal") {
                style.word_spacing = None;
                return Some(true);
            }
            match len(v) {
                Some(Length::Px(px)) => {
                    style.word_spacing = Some(px);
                    true
                }
                _ => false,
            }
        }
        "font-variant-caps" => {
            style.font_variant_caps = match v {
                "small-caps" => Some(true),
                "normal" => Some(false),
                _ => return Some(false),
            };
            true
        }
        "font-variant-alternates" => {
            let low = v.to_ascii_lowercase();
            let ok = low == "normal"
                || low == "historical-forms"
                || [
                    "stylistic(",
                    "styleset(",
                    "character-variant(",
                    "swash(",
                    "ornaments(",
                    "annotation(",
                ]
                .iter()
                .any(|p| low.contains(p));
            if !ok {
                return Some(false);
            }
            style.font_variant_alternates = if low == "normal" {
                Some("normal".to_string())
            } else {
                Some(v.split_whitespace().collect::<Vec<_>>().join(" "))
            };
            true
        }
        "font-variant-emoji" => {
            style.font_variant_emoji = match v.to_ascii_lowercase().as_str() {
                "normal" => Some(FontVariantEmoji::Normal),
                "text" => Some(FontVariantEmoji::Text),
                "emoji" => Some(FontVariantEmoji::Emoji),
                "unicode" => Some(FontVariantEmoji::Unicode),
                _ => return Some(false),
            };
            true
        }
        "font-variant-position" => {
            style.font_variant_position = match v.to_ascii_lowercase().as_str() {
                "normal" => Some(FontVariantPosition::Normal),
                "sub" => Some(FontVariantPosition::Sub),
                "super" => Some(FontVariantPosition::Super),
                _ => return Some(false),
            };
            true
        }
        "overflow-wrap" | "word-wrap" => {
            style.overflow_wrap = match v.to_ascii_lowercase().as_str() {
                "normal" => Some(OverflowWrap::Normal),
                "break-word" => Some(OverflowWrap::BreakWord),
                "anywhere" => Some(OverflowWrap::Anywhere),
                _ => return Some(false),
            };
            true
        }
        "white-space-collapse" => {
            style.white_space_collapse = match v.to_ascii_lowercase().as_str() {
                "collapse" => Some(WhiteSpaceCollapse::Collapse),
                "preserve" => Some(WhiteSpaceCollapse::Preserve),
                "preserve-breaks" => Some(WhiteSpaceCollapse::PreserveBreaks),
                "preserve-spaces" => Some(WhiteSpaceCollapse::PreserveSpaces),
                "break-spaces" => Some(WhiteSpaceCollapse::BreakSpaces),
                _ => return Some(false),
            };
            true
        }
        "writing-mode" | "-webkit-writing-mode" => {
            style.writing_mode = match v.to_ascii_lowercase().as_str() {
                "horizontal-tb" => Some(WritingMode::HorizontalTb),
                "vertical-rl" => Some(WritingMode::VerticalRl),
                "vertical-lr" => Some(WritingMode::VerticalLr),
                "sideways-rl" => Some(WritingMode::SidewaysRl),
                "sideways-lr" => Some(WritingMode::SidewaysLr),
                _ => return Some(false),
            };
            true
        }
        "background-position-x" => match parse_bg_pos_axis(v, true, fonts) {
            Some(s) => {
                style.background_position_x = Some(s);
                true
            }
            None => false,
        },
        "background-position-y" => match parse_bg_pos_axis(v, false, fonts) {
            Some(s) => {
                style.background_position_y = Some(s);
                true
            }
            None => false,
        },
        "background-position" => match parse_bg_pos_pair(v, fonts) {
            Some((bx, by)) => {
                style.background_position_x = Some(bx);
                style.background_position_y = Some(by);
                true
            }
            None => false,
        },
        "text-transform" => {
            style.text_transform = match v {
                "none" => Some(TextTransform::None),
                "uppercase" => Some(TextTransform::Uppercase),
                "lowercase" => Some(TextTransform::Lowercase),
                "capitalize" => Some(TextTransform::Capitalize),
                _ => return Some(false),
            };
            true
        }
        _ => return None,
    })
}

fn format_bg_pos_len(l: Length) -> Option<String> {
    match l {
        Length::Px(px) => Some(if (px - px.round()).abs() < f32::EPSILON {
            format!("{}px", px as i64)
        } else {
            format!("{px}px")
        }),
        Length::Percent(p) => Some(if (p - p.round()).abs() < f32::EPSILON {
            format!("{}%", p as i64)
        } else {
            format!("{p}%")
        }),
        Length::Calc { percent, px } => Some(format!("calc({percent}% + {px}px)")),
        _ => None,
    }
}

fn parse_bg_pos_axis(v: &str, is_x: bool, fonts: &FontCtx) -> Option<String> {
    let low = v.trim().to_ascii_lowercase();
    match (is_x, low.as_str()) {
        (true, "left" | "x-start") | (false, "top" | "y-start") => Some("0%".to_string()),
        (_, "center") => Some("50%".to_string()),
        (true, "right" | "x-end") | (false, "bottom" | "y-end") => Some("100%".to_string()),
        _ => css_len(v.trim(), fonts).and_then(format_bg_pos_len),
    }
}

fn parse_bg_pos_pair(v: &str, fonts: &FontCtx) -> Option<(String, String)> {
    let parts = split_sides(v);
    match parts.as_slice() {
        [one] => {
            let low = one.to_ascii_lowercase();
            match low.as_str() {
                "top" => Some(("50%".to_string(), "0%".to_string())),
                "bottom" => Some(("50%".to_string(), "100%".to_string())),
                "left" => Some(("0%".to_string(), "50%".to_string())),
                "right" => Some(("100%".to_string(), "50%".to_string())),
                "center" => Some(("50%".to_string(), "50%".to_string())),
                _ => parse_bg_pos_axis(one, true, fonts).map(|x| (x, "50%".to_string())),
            }
        }
        [a, b] => {
            let al = a.to_ascii_lowercase();
            let bl = b.to_ascii_lowercase();
            let a_vert = matches!(al.as_str(), "top" | "bottom");
            let b_horiz = matches!(bl.as_str(), "left" | "right");
            if a_vert || b_horiz {
                let bx = parse_bg_pos_axis(b, true, fonts)?;
                let by = parse_bg_pos_axis(a, false, fonts)?;
                Some((bx, by))
            } else {
                let bx = parse_bg_pos_axis(a, true, fonts)?;
                let by = parse_bg_pos_axis(b, false, fonts)?;
                Some((bx, by))
            }
        }
        _ => None,
    }
}
