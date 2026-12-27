//! Declaration appliers: effects, logical motion, flex/grid, position.
//!
//! `apply_one` dispatches into these. This module names the shorthand
//! parsers, the length helpers, and the keyword types each property writes.

use crate::TextDirection;
use crate::animation::parse_animation_shorthand;
pub(crate) use crate::apply_flex_grid::apply_flex_grid;
use crate::calc;
use crate::computed::ComputedStyle;
use crate::content::{parse_content_value, parse_counter_modifiers, parse_quotes};
use crate::geom::{FontCtx, Length};
use crate::len_parse::{
    CssF32, css_box_offset, css_len, expand_sides, parse_aspect_ratio_full, parse_px_f32,
    split_sides,
};
use crate::shadow_parse::{
    parse_backdrop_blur, parse_box_shadow, parse_mix_blend_mode, parse_text_shadow,
};
use crate::sheet::ContainerType;
use crate::style_kw::{
    BackgroundClip, BoxSizing, ClearSide, FloatSide, ObjectFit, ObjectPositionPart, Overflow,
    PositionMode, TextOverflow, WhiteSpace, WritingMode,
};
use crate::transform::{
    parse_transform_3d_mat4, parse_transform_origin, parse_transform_with_fonts,
};
use crate::transition::{
    Easing, TransitionSpec, parse_easing_token, parse_rotate_prop, parse_scale_prop,
    parse_transition_shorthand, parse_translate_prop,
};

/// Parse an arbitrarily long CSS `<integer>` token and clamp to `i32::MIN..=i32::MAX`.
pub(crate) fn parse_clamped_css_i32(v: &str) -> Option<i32> {
    let s = v.trim();
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let neg = bytes[0] == b'-';
    let start = usize::from(bytes[0] == b'+' || neg);
    if start >= bytes.len() || !bytes[start..].iter().all(u8::is_ascii_digit) {
        return None;
    }
    match s.parse::<i32>() {
        Ok(n) => Some(n),
        Err(_) => Some(if neg { i32::MIN } else { i32::MAX }),
    }
}

/// `apply_one` family: containers, overflow, shadows/filters, clamping, transforms.
/// `None` = not this family's property; the caller tries the next one.
pub(crate) fn apply_effects(
    style: &mut ComputedStyle,
    name: &str,
    _value: &str,
    v: &str,
    fonts: &FontCtx,
) -> Option<bool> {
    if let Some(done) = crate::scrollbar::apply_scrollbar(style, name, v) {
        return Some(done);
    }
    Some(match name {
        "container-type" => {
            style.container_type = match v {
                "size" => ContainerType::Size,
                "inline-size" => ContainerType::InlineSize,
                "normal" => ContainerType::Normal,
                _ => return Some(false),
            };
            true
        }
        "container-name" => {
            style.container_name = match v {
                "none" | "" => None,
                ident => Some(ident.to_string()),
            };
            true
        }
        // `font-variant` shorthand: v1 models only the caps subset the
        // engine can synthesize; other feature keywords (ligatures,
        // numeric, east-asian...) reject like other unmodeled values.
        "font-variant" => match v {
            "small-caps" => {
                style.font_variant_caps = Some(true);
                true
            }
            "normal" => {
                style.font_variant_caps = Some(false);
                true
            }
            _ => false,
        },
        "overflow" => {
            let (a, b) = match v.split_whitespace().collect::<Vec<_>>().as_slice() {
                [one] => (*one, *one),
                [x, y] => (*x, *y),
                _ => return Some(false),
            };
            let kw = |t: &str| match t {
                "visible" => Some(Overflow::Visible),
                "hidden" => Some(Overflow::Hidden),
                "clip" => Some(Overflow::Clip),
                "scroll" => Some(Overflow::Scroll),
                "auto" => Some(Overflow::Auto),
                _ => None,
            };
            let (Some(x), Some(y)) = (kw(a), kw(b)) else {
                return Some(false);
            };
            style.overflow_x = Some(x);
            style.overflow_y = Some(y);
            true
        }
        "overflow-x" | "overflow-y" => {
            let Some(o) = (match v.trim() {
                "visible" => Some(Overflow::Visible),
                "hidden" => Some(Overflow::Hidden),
                "clip" => Some(Overflow::Clip),
                "scroll" => Some(Overflow::Scroll),
                "auto" => Some(Overflow::Auto),
                _ => None,
            }) else {
                return Some(false);
            };
            if name.ends_with("-x") {
                style.overflow_x = Some(o);
            } else {
                style.overflow_y = Some(o);
            }
            true
        }
        "box-shadow" => {
            if v.eq_ignore_ascii_case("none") {
                style.box_shadow = None;
                return Some(true);
            }
            match parse_box_shadow(v, style.color, fonts) {
                Some(layers) if !layers.is_empty() => {
                    style.box_shadow = Some(Box::new(layers));
                    true
                }
                _ => false,
            }
        }
        "backdrop-filter" | "-webkit-backdrop-filter" => {
            if v.eq_ignore_ascii_case("none") {
                style.backdrop_blur = None;
                return Some(true);
            }
            match parse_backdrop_blur(v, fonts) {
                Some(px) => {
                    style.backdrop_blur = Some(px);
                    true
                }
                _ => false,
            }
        }
        // Position-face only (#316): any non-none value hijacks fixed and
        // absolute descendants to this containing block; the raw string is
        // kept as-is for the computed-style echo.
        "filter" | "perspective" => {
            if name.eq_ignore_ascii_case("filter") && !v.eq_ignore_ascii_case("none") {
                const MAX_FILTER_FUNCS: usize = 128;
                const MAX_FILTER_DEPTH: usize = 32;
                let mut depth = 0usize;
                let mut funcs = 0usize;
                let mut in_tok = false;
                for b in v.bytes() {
                    match b {
                        b'(' => {
                            depth += 1;
                            if depth > MAX_FILTER_DEPTH {
                                return Some(false);
                            }
                            in_tok = true;
                        }
                        b')' => {
                            depth = depth.saturating_sub(1);
                        }
                        c if c.is_ascii_whitespace() => {
                            if depth == 0 && in_tok {
                                in_tok = false;
                            }
                        }
                        _ => {
                            if depth == 0 && !in_tok {
                                funcs += 1;
                                if funcs > MAX_FILTER_FUNCS {
                                    return Some(false);
                                }
                                in_tok = true;
                            }
                        }
                    }
                }
            }
            let raw = if v.eq_ignore_ascii_case("none") {
                None
            } else {
                Some(v.to_string())
            };
            if name.eq_ignore_ascii_case("filter") {
                style.filter = raw;
            } else {
                style.perspective = raw;
            }
            true
        }
        "mix-blend-mode" => match parse_mix_blend_mode(v) {
            Some(mode) => {
                style.mix_blend_mode = Some(mode);
                true
            }
            None => false,
        },
        "text-shadow" => {
            if v.eq_ignore_ascii_case("none") {
                style.text_shadow = None;
                return Some(true);
            }
            match parse_text_shadow(v, style.color, fonts) {
                Some(layers) if !layers.is_empty() => {
                    style.text_shadow = Some(std::sync::Arc::new(layers));
                    true
                }
                _ => false,
            }
        }
        "white-space" => {
            style.white_space = match v {
                "normal" => Some(WhiteSpace::Normal),
                "nowrap" => Some(WhiteSpace::Nowrap),
                "pre" => Some(WhiteSpace::Pre),
                "pre-wrap" => Some(WhiteSpace::PreWrap),
                "pre-line" => Some(WhiteSpace::PreLine),
                "break-spaces" => Some(WhiteSpace::BreakSpaces),
                _ => return Some(false),
            };
            true
        }
        "text-overflow" => {
            style.text_overflow = match v {
                "clip" => Some(TextOverflow::Clip),
                "ellipsis" => Some(TextOverflow::Ellipsis),
                _ => return Some(false),
            };
            true
        }
        // Both spellings write the same slot; the legacy prefixed name is
        // what card templates actually ship (`display:-webkit-box` +
        // `-webkit-line-clamp:2`). The standard form's trailing
        // `/ <block-ellipsis>` component parses but is ignored (the marker
        // is always U+2026 here). 0 and negatives are invalid per spec —
        // the declaration drops, not clamps to 1.
        "line-clamp" | "-webkit-line-clamp" => {
            let head = v.split('/').next().unwrap_or("").trim();
            style.line_clamp = if head.eq_ignore_ascii_case("none") {
                None
            } else {
                match head.parse::<u32>() {
                    Ok(n) if n >= 1 => Some(n),
                    _ => return Some(false),
                }
            };
            true
        }
        // #275: the legacy-flexbox orient — the second half of Chrome's
        // clamp idiom (`display:-webkit-box; -webkit-box-orient:vertical;
        // -webkit-line-clamp:N`). Only `vertical` (and its block-axis
        // synonym) arms the clamp; horizontal/inline-axis is the initial
        // value and disarms it.
        "-webkit-box-orient" => {
            style.webkit_box_vertical = match v {
                "vertical" | "block-axis" => true,
                "horizontal" | "inline-axis" => false,
                _ => return Some(false),
            };
            true
        }
        "object-fit" => {
            style.object_fit = match v {
                "fill" => Some(ObjectFit::Fill),
                "contain" => Some(ObjectFit::Contain),
                "cover" => Some(ObjectFit::Cover),
                "none" => Some(ObjectFit::None),
                "scale-down" => Some(ObjectFit::ScaleDown),
                _ => return Some(false),
            };
            true
        }
        "z-index" => {
            // `auto` (the initial value) stays None; valid arbitrarily long
            // CSS integers clamp to i32::MIN..=i32::MAX (CSS Values 4).
            style.z_index = match v {
                "auto" => None,
                _ => match parse_clamped_css_i32(v) {
                    Some(n) => Some(n),
                    None => return Some(false),
                },
            };
            true
        }
        "scroll-behavior" => match v.trim() {
            "smooth" => {
                style.scroll_behavior_smooth = true;
                true
            }
            "auto" => {
                style.scroll_behavior_smooth = false;
                true
            }
            _ => false,
        },
        "transform" => {
            if v.eq_ignore_ascii_case("none") {
                style.transform = None;
                style.transform_3d = None;
                true
            } else if let Some(t) = parse_transform_with_fonts(v, fonts) {
                style.transform = Some(t);
                style.transform_3d = None;
                true
            } else if let Some(m) = parse_transform_3d_mat4(v, fonts) {
                style.transform = None;
                style.transform_3d = Some(Box::new(m));
                true
            } else {
                false
            }
        }
        // CSS Transforms L2 individual properties (#140) — the modern
        // longhand spelling Motion/Framer/GSAP/Tailwind v4 sites emit. Each
        // folds into effective_transform() at collect time; `none` resets to
        // nothing, while an invalid declaration leaves any prior value intact.
        "translate" => {
            if v.eq_ignore_ascii_case("none") {
                style.translate_prop = None;
                true
            } else if let Some(tp) = parse_translate_prop(v, fonts) {
                style.translate_prop = Some(Box::new(tp));
                true
            } else {
                false
            }
        }
        "rotate" => {
            if v.eq_ignore_ascii_case("none") {
                style.rotate_prop = None;
                true
            } else if let Some(rp) = parse_rotate_prop(v) {
                style.rotate_prop = Some(rp);
                true
            } else {
                false
            }
        }
        "scale" => {
            if v.eq_ignore_ascii_case("none") {
                style.scale_prop = None;
                true
            } else if let Some(sp) = parse_scale_prop(v) {
                style.scale_prop = Some(sp);
                true
            } else {
                false
            }
        }
        // transform-origin (#244): keywords normalize to percentages. The
        // 2D pivot resolves x/y at collect time; z is stored for the CSSOM.
        "transform-origin" => match parse_transform_origin(v, fonts) {
            Some(origin) => {
                style.transform_origin = Some(origin);
                true
            }
            None => false,
        },
        _ => return None,
    })
}

/// `apply_one` family: logical box edges, opacity/zoom, animation/transition, radius.
/// `None` = not this family's property; the caller tries the next one.
pub(crate) fn apply_logical_motion(
    style: &mut ComputedStyle,
    name: &str,
    _value: &str,
    v: &str,
    fonts: &FontCtx,
) -> Option<bool> {
    let len = |val: &str| css_len(val, fonts);
    Some(match name {
        // CSS logical box longhands (#244): horizontal-tb maps block→
        // top/bottom, inline→left/right. Our direction face doesn't mirror
        // inline flow (rtl is a read/alignment face), so inline-start=left
        // is the self-consistent mapping — the declared value lands in the
        // physical slot and layout consumes it like the physical longhand.
        "margin-block-start"
        | "margin-block-end"
        | "margin-inline-start"
        | "margin-inline-end"
        | "padding-block-start"
        | "padding-block-end"
        | "padding-inline-start"
        | "padding-inline-end" => {
            if name.starts_with("padding") && v.eq_ignore_ascii_case("auto") {
                // padding: auto is illegal — drop the declaration.
                return Some(false);
            }
            let len_v = if v.eq_ignore_ascii_case("auto") {
                Some(Length::Auto)
            } else {
                len(v)
            };
            // Resolve logical sides against the element's writing-mode & direction
            // (CSS Logical Properties 1 §3).
            let wm = style.writing_mode;
            let rtl = matches!(style.direction, Some(TextDirection::Rtl));
            let sides = if name.starts_with("margin") {
                &mut style.margin
            } else {
                &mut style.padding
            };
            let is_block_start = matches!(name, "margin-block-start" | "padding-block-start");
            let is_block_end = matches!(name, "margin-block-end" | "padding-block-end");
            let is_inline_start = matches!(name, "margin-inline-start" | "padding-inline-start");
            match wm {
                Some(WritingMode::VerticalRl | WritingMode::SidewaysRl) => {
                    if is_block_start {
                        sides.right = len_v;
                    } else if is_block_end {
                        sides.left = len_v;
                    } else if is_inline_start {
                        if rtl {
                            sides.bottom = len_v;
                        } else {
                            sides.top = len_v;
                        }
                    } else if rtl {
                        sides.top = len_v;
                    } else {
                        sides.bottom = len_v;
                    }
                }
                Some(WritingMode::VerticalLr) => {
                    if is_block_start {
                        sides.left = len_v;
                    } else if is_block_end {
                        sides.right = len_v;
                    } else if is_inline_start {
                        if rtl {
                            sides.bottom = len_v;
                        } else {
                            sides.top = len_v;
                        }
                    } else if rtl {
                        sides.top = len_v;
                    } else {
                        sides.bottom = len_v;
                    }
                }
                Some(WritingMode::SidewaysLr) => {
                    if is_block_start {
                        sides.left = len_v;
                    } else if is_block_end {
                        sides.right = len_v;
                    } else if is_inline_start {
                        if rtl {
                            sides.top = len_v;
                        } else {
                            sides.bottom = len_v;
                        }
                    } else if rtl {
                        sides.bottom = len_v;
                    } else {
                        sides.top = len_v;
                    }
                }
                _ => {
                    if is_block_start {
                        sides.top = len_v;
                    } else if is_block_end {
                        sides.bottom = len_v;
                    } else if is_inline_start {
                        if rtl {
                            sides.right = len_v;
                        } else {
                            sides.left = len_v;
                        }
                    } else if rtl {
                        sides.left = len_v;
                    } else {
                        sides.right = len_v;
                    }
                }
            }
            true
        }
        // Logical 1-2 value shorthands (#244): one value fills start+end,
        // two are (start, end) — NOT the physical TRBL rotation. Invalid
        // tokens drop the whole declaration.
        "margin-block" | "margin-inline" | "padding-block" | "padding-inline" => {
            let parts: Vec<&str> = split_sides(v);
            if parts.is_empty() || parts.len() > 2 {
                return Some(false);
            }
            let (a, b) = (parts[0], if parts.len() == 2 { parts[1] } else { parts[0] });
            if name.starts_with("padding")
                && (a.eq_ignore_ascii_case("auto") || b.eq_ignore_ascii_case("auto"))
            {
                return Some(false);
            }
            let mk = |t: &str| {
                if t.eq_ignore_ascii_case("auto") {
                    Some(Length::Auto)
                } else {
                    len(t)
                }
            };
            let (start, end) = match (mk(a), mk(b)) {
                (Some(s), Some(e)) => (s, e),
                _ => return Some(false),
            };
            let block = name.ends_with("block");
            let wm = style.writing_mode;
            let rtl = matches!(style.direction, Some(TextDirection::Rtl));
            let margins = name.starts_with("margin");
            let sides = if margins {
                &mut style.margin
            } else {
                &mut style.padding
            };
            match wm {
                Some(WritingMode::VerticalRl | WritingMode::SidewaysRl) => {
                    if block {
                        sides.right = Some(start);
                        sides.left = Some(end);
                    } else if rtl {
                        sides.bottom = Some(start);
                        sides.top = Some(end);
                    } else {
                        sides.top = Some(start);
                        sides.bottom = Some(end);
                    }
                }
                Some(WritingMode::VerticalLr) => {
                    if block {
                        sides.left = Some(start);
                        sides.right = Some(end);
                    } else if rtl {
                        sides.bottom = Some(start);
                        sides.top = Some(end);
                    } else {
                        sides.top = Some(start);
                        sides.bottom = Some(end);
                    }
                }
                Some(WritingMode::SidewaysLr) => {
                    if block {
                        sides.left = Some(start);
                        sides.right = Some(end);
                    } else if rtl {
                        sides.top = Some(start);
                        sides.bottom = Some(end);
                    } else {
                        sides.bottom = Some(start);
                        sides.top = Some(end);
                    }
                }
                _ => {
                    if block {
                        sides.top = Some(start);
                        sides.bottom = Some(end);
                    } else if rtl {
                        sides.right = Some(start);
                        sides.left = Some(end);
                    } else {
                        sides.left = Some(start);
                        sides.right = Some(end);
                    }
                }
            }
            true
        }
        "opacity" => {
            // A number in [0, 1] (animation batch A). The initial value 1
            // stores like any other — paint skips alpha work when the
            // accumulated alpha is exactly 1.
            match v.trim().parse::<f32>() {
                Ok(n) if n.is_finite() => {
                    style.opacity = Some(n.clamp(0.0, 1.0));
                    true
                }
                _ => false,
            }
        }
        "zoom" => {
            // Chrome's non-standard zoom (#120): <number> | <percentage> |
            // normal (=1). "reset" (new Chrome's unzoom) stays out of scope —
            // unparsed, like any keyword we don't model. Zero/negative zoom
            // is invalid per Chrome's parser.
            let t = v.trim();
            let z = if t.eq_ignore_ascii_case("normal") {
                Some(1.0)
            } else if let Some(pct) = t.strip_suffix('%') {
                pct.trim().css_f32().map(|n| n / 100.0)
            } else {
                t.css_f32()
            };
            match z {
                Some(n) if n.is_finite() && n > 0.0 => {
                    style.zoom = Some(n);
                    style.zoom_declared = Some(n);
                    true
                }
                _ => false,
            }
        }
        "animation" => {
            // Stored, not applied here: the sampler resolves it against
            // the stylesheet's @keyframes table at sample time.
            style.animation = parse_animation_shorthand(v).map(Box::new);
            style.animation.is_some()
        }
        "animation-name"
        | "animation-duration"
        | "animation-delay"
        | "animation-timing-function"
        | "animation-iteration-count"
        | "animation-fill-mode"
        | "animation-direction"
        | "animation-play-state" => {
            crate::animation::apply_animation_longhand(style, name, v, fonts)
        }
        "transition" => {
            // Same storage-only contract as `animation`: the cascade
            // records the spec; trigger detection lives in the JS face
            // and interpolation in the exit sampler. Comma lists collapse
            // to the first entry.
            style.transition = parse_transition_shorthand(v).map(Box::new);
            style.transition.is_some()
        }
        "transition-property" => {
            // First comma entry only. `none` disables transitions for the
            // element (the spec is dropped); a later duration/delay
            // longhand would re-create it with the initial value "all".
            let tok = v.split(',').next().unwrap_or("").trim();
            if tok.eq_ignore_ascii_case("none") {
                style.transition = None;
                true
            } else if !tok.is_empty()
                && tok
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
            {
                let spec = style.transition.get_or_insert_with(|| {
                    Box::new(TransitionSpec {
                        property: None,
                        duration: 0.0,
                        delay: 0.0,
                        easing: Easing::CubicBezier(0.25, 0.1, 0.25, 1.0),
                        behavior_allow_discrete: false,
                    })
                });
                spec.property = Some(if tok.starts_with("--") {
                    tok.to_string()
                } else {
                    tok.to_ascii_lowercase()
                });
                true
            } else {
                false
            }
        }
        "transition-duration" | "transition-delay" => {
            // First comma entry; ms folds to seconds. Duration must be >= 0;
            // delay may be negative (starts mid-transition).
            let t = v.split(',').next().unwrap_or("").trim();
            let low = t.to_ascii_lowercase();
            let secs = low
                .strip_suffix("ms")
                .and_then(|n| n.css_f32().map(|n| n / 1000.0))
                .or_else(|| low.strip_suffix('s').and_then(|n| n.css_f32()));
            let ok = secs.filter(|s| s.is_finite() && (name == "transition-delay" || *s >= 0.0));
            match ok {
                Some(s) => {
                    let spec = style.transition.get_or_insert_with(|| {
                        Box::new(TransitionSpec {
                            property: None,
                            duration: 0.0,
                            delay: 0.0,
                            easing: Easing::CubicBezier(0.25, 0.1, 0.25, 1.0),
                            behavior_allow_discrete: false,
                        })
                    });
                    if name == "transition-duration" {
                        spec.duration = s;
                    } else {
                        spec.delay = s;
                    }
                    true
                }
                _ => false,
            }
        }
        "transition-timing-function" => {
            let first = crate::split_top_level_commas(v)
                .into_iter()
                .next()
                .unwrap_or_default();
            match parse_easing_token(first.trim()) {
                Some(e) => {
                    let spec = style.transition.get_or_insert_with(|| {
                        Box::new(TransitionSpec {
                            property: None,
                            duration: 0.0,
                            delay: 0.0,
                            easing: e,
                            behavior_allow_discrete: false,
                        })
                    });
                    spec.easing = e;
                    true
                }
                None => false,
            }
        }
        "transition-behavior" => {
            let tok = v
                .split(',')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            match tok.as_str() {
                "normal" | "allow-discrete" => {
                    let allow = tok == "allow-discrete";
                    let spec = style.transition.get_or_insert_with(|| {
                        Box::new(TransitionSpec {
                            property: None,
                            duration: 0.0,
                            delay: 0.0,
                            easing: Easing::CubicBezier(0.25, 0.1, 0.25, 1.0),
                            behavior_allow_discrete: allow,
                        })
                    });
                    spec.behavior_allow_discrete = allow;
                    true
                }
                _ => false,
            }
        }
        "border-radius" => {
            // CSS syntax: 1-4 horizontal radii, optionally `/` plus 1-4
            // vertical radii (the elliptical form). Corners fill in CSS
            // order (TL TR BR BL) from however many values are given.
            let (horiz, vert) = match v.split_once('/') {
                Some((h, s)) => (h, Some(s)),
                None => (v, None),
            };
            let parse_list = |s: &str| -> Option<Vec<Length>> {
                let vals: Vec<Option<Length>> = s.split_whitespace().map(len).collect();
                if vals.iter().any(|v| v.is_none()) || vals.is_empty() || vals.len() > 4 {
                    return None;
                }
                Some(vals.into_iter().flatten().collect())
            };
            let Some(h) = parse_list(horiz) else {
                return Some(false);
            };
            let vlist = match vert {
                Some(s) => match parse_list(s) {
                    Some(v) if v.len() == h.len() => v,
                    _ => return Some(false),
                },
                None => h.clone(),
            };
            // Expand n values to four corners per the CSS mirror rule.
            let expand = |vals: &[Length]| -> [Length; 4] {
                match vals {
                    [a] => [*a, *a, *a, *a],
                    [a, b] => [*a, *b, *a, *b],
                    [a, b, c] => [*a, *b, *c, *b],
                    vals => [vals[0], vals[1], vals[2], vals[3]],
                }
            };
            let hc = expand(&h);
            let vc = expand(&vlist);
            style.corner_radii = Some([
                (hc[0], vc[0]),
                (hc[1], vc[1]),
                (hc[2], vc[2]),
                (hc[3], vc[3]),
            ]);
            // Keep the uniform shortcut in sync for the common 1-value case.
            if matches!(&hc, [a, b, c, d] if a == b && b == c && c == d) && hc[0] == vc[0] {
                style.border_radius = Some(hc[0]);
            } else {
                style.border_radius = None;
            }
            true
        }
        "object-position" => {
            let part = |s: &str| -> Option<ObjectPositionPart> {
                match s {
                    // Keyword positions are their percentage equivalents.
                    "left" | "top" => Some(ObjectPositionPart::Percent(0.0)),
                    "center" => Some(ObjectPositionPart::Percent(50.0)),
                    "right" | "bottom" => Some(ObjectPositionPart::Percent(100.0)),
                    _ => {
                        let num = s.strip_suffix('%').and_then(|n| n.css_f32());
                        if let Some(p) = num {
                            return Some(ObjectPositionPart::Percent(p));
                        }
                        parse_px_f32(s).map(ObjectPositionPart::Px)
                    }
                }
            };
            let vals: Vec<ObjectPositionPart> = v.split_whitespace().filter_map(part).collect();
            match vals.as_slice() {
                [x] => {
                    style.object_position = Some(Box::new((*x, ObjectPositionPart::Percent(50.0))));
                }
                [x, y] => {
                    style.object_position = Some(Box::new((*x, *y)));
                }
                _ => return Some(false),
            }
            true
        }
        _ => return None,
    })
}

/// `apply_one` family: position/float/clear, generated content, insets, min/max sizes.
/// `None` = not this family's property; the caller tries the next one.
pub(crate) fn apply_position(
    style: &mut ComputedStyle,
    name: &str,
    value: &str,
    v: &str,
    fonts: &FontCtx,
) -> Option<bool> {
    let len = |val: &str| css_len(val, fonts);
    let box_offset = |slot: &mut Option<Length>| css_box_offset(slot, v, fonts);
    Some(match name {
        "position" => {
            style.position = match v {
                "static" => Some(PositionMode::Static),
                "relative" => Some(PositionMode::Relative),
                "absolute" => Some(PositionMode::Absolute),
                "fixed" => Some(PositionMode::Fixed),
                "sticky" => Some(PositionMode::Sticky),
                _ => return Some(false),
            };
            true
        }
        "float" => {
            style.float_side = match v {
                "left" => Some(FloatSide::Left),
                "right" => Some(FloatSide::Right),
                "none" => None,
                _ => return Some(false),
            };
            true
        }
        "clear" => {
            style.clear_side = match v {
                "left" => Some(ClearSide::Left),
                "right" => Some(ClearSide::Right),
                "both" => Some(ClearSide::Both),
                "inline-start" => Some(ClearSide::InlineStart),
                "inline-end" => Some(ClearSide::InlineEnd),
                "none" => None,
                _ => return Some(false),
            };
            true
        }
        "contain" => {
            let low = v.to_ascii_lowercase();
            if low == "none" {
                style.contain_layout = false;
                style.contain_paint = false;
                style.rare_layout_mut().contain_raw = Some("none".to_string());
                true
            } else if low == "strict" || low == "content" {
                style.contain_layout = true;
                style.contain_paint = true;
                style.rare_layout_mut().contain_raw = Some(low);
                true
            } else {
                let mut layout = false;
                let mut paint = false;
                let mut valid = false;
                let mut toks = Vec::new();
                for tok in low.split_whitespace() {
                    match tok {
                        "layout" => {
                            layout = true;
                            valid = true;
                            toks.push(tok);
                        }
                        "paint" => {
                            paint = true;
                            valid = true;
                            toks.push(tok);
                        }
                        "size" | "inline-size" | "style" => {
                            valid = true;
                            toks.push(tok);
                        }
                        _ => return Some(false),
                    }
                }
                if !valid {
                    return Some(false);
                }
                style.contain_layout = layout;
                style.contain_paint = paint;
                style.rare_layout_mut().contain_raw = Some(toks.join(" "));
                true
            }
        }
        "will-change" => {
            let low = v.to_ascii_lowercase();
            if low == "auto" {
                style.will_change_cb = false;
                style.rare_layout_mut().will_change = Some("auto".to_string());
                true
            } else {
                let mut cb = false;
                let mut toks = Vec::new();
                for tok in low.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                    toks.push(tok);
                    if matches!(
                        tok,
                        "transform"
                            | "perspective"
                            | "filter"
                            | "backdrop-filter"
                            | "-webkit-backdrop-filter"
                            | "contain"
                            | "transform-style"
                            | "translate"
                            | "rotate"
                            | "scale"
                    ) {
                        cb = true;
                    }
                }
                if toks.is_empty() {
                    return Some(false);
                }
                style.will_change_cb = cb;
                style.rare_layout_mut().will_change = Some(toks.join(", "));
                true
            }
        }
        "transform-style" => {
            let low = v.to_ascii_lowercase();
            match low.as_str() {
                "preserve-3d" => {
                    style.transform_style_preserve_3d = true;
                    true
                }
                "flat" => {
                    style.transform_style_preserve_3d = false;
                    true
                }
                _ => return Some(false),
            }
        }
        "break-before" | "break-after" => {
            let low = v.to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "auto"
                    | "avoid"
                    | "always"
                    | "all"
                    | "avoid-page"
                    | "page"
                    | "left"
                    | "right"
                    | "recto"
                    | "verso"
                    | "avoid-column"
                    | "column"
                    | "avoid-region"
                    | "region"
            ) {
                if name == "break-before" {
                    style.rare_layout_mut().break_before = Some(low);
                } else {
                    style.rare_layout_mut().break_after = Some(low);
                }
                true
            } else {
                false
            }
        }
        "page-break-before" | "page-break-after" => {
            let mapped = match v.to_ascii_lowercase().as_str() {
                "auto" => "auto",
                "always" => "page",
                "avoid" => "avoid",
                "left" => "left",
                "right" => "right",
                _ => return Some(false),
            };
            if name == "page-break-before" {
                style.rare_layout_mut().break_before = Some(mapped.to_string());
            } else {
                style.rare_layout_mut().break_after = Some(mapped.to_string());
            }
            true
        }
        "overflow-clip-margin" => {
            let low = v.to_ascii_lowercase();
            let mut visual_box: Option<&str> = None;
            let mut margin_px: Option<f32> = None;
            let mut count = 0usize;
            for tok in low.split_whitespace() {
                count += 1;
                if count > 2 {
                    return Some(false);
                }
                match tok {
                    "content-box" | "padding-box" | "border-box" if visual_box.is_none() => {
                        visual_box = Some(tok);
                    }
                    _ if margin_px.is_none() => {
                        let Some(Length::Px(n)) = css_len(tok, fonts) else {
                            return Some(false);
                        };
                        if !n.is_finite() || n < 0.0 {
                            return Some(false);
                        }
                        margin_px = Some(n);
                    }
                    _ => return Some(false),
                }
            }
            if count == 0 {
                return Some(false);
            }
            let norm = match (visual_box, margin_px) {
                (Some(vb), Some(px)) if px > 0.0 => format!("{vb} {px}px"),
                (Some(vb), _) => vb.to_string(),
                (None, Some(px)) => format!("{px}px"),
                (None, None) => return Some(false),
            };
            style.rare_layout_mut().overflow_clip_margin = Some(norm);
            true
        }
        "content" => match parse_content_value(value) {
            // none/normal (or unparseable) leave the field unset: no pseudo
            // box. `content` only ever matters on a generated-content pseudo.
            Some(cv) => {
                style.content = Some(cv);
                true
            }
            None => false,
        },
        "counter-reset" => match parse_counter_modifiers(value, false) {
            Some(m) => {
                style.counter_reset = m.into();
                true
            }
            None => false,
        },
        "counter-increment" => match parse_counter_modifiers(value, true) {
            Some(m) => {
                style.counter_increment = m.into();
                true
            }
            None => false,
        },
        "quotes" => match parse_quotes(value) {
            Some(q) => {
                style.quotes = Some(std::sync::Arc::new(q));
                true
            }
            None => false,
        },
        // Box offsets route through `box_offset` (#129 family): `auto`
        // resets, unparseable values drop without touching the cascade.
        "top" => box_offset(&mut style.top),
        "right" => box_offset(&mut style.right),
        "bottom" => box_offset(&mut style.bottom),
        "left" => box_offset(&mut style.left),
        // inset shorthand: <length-percentage>{1,4} | auto. Same expansion
        // family as margin, but auto is the property initial value here
        // (None slots, not Length::Auto) and `inset: auto` resets all four.
        "inset" => {
            if v.eq_ignore_ascii_case("auto") {
                style.top = None;
                style.right = None;
                style.bottom = None;
                style.left = None;
                true
            } else {
                let sides = expand_sides(v, fonts);
                let conv = |x: Option<Length>| match x {
                    Some(Length::Auto) => None,
                    other => other,
                };
                style.top = conv(sides.top);
                style.right = conv(sides.right);
                style.bottom = conv(sides.bottom);
                style.left = conv(sides.left);
                style.top.is_some()
                    || style.right.is_some()
                    || style.bottom.is_some()
                    || style.left.is_some()
            }
        }
        // min/max-width sizing keywords are valid CSS but not resolved by the
        // layout layer yet — they stay unparsed (drop to auto) rather than
        // parse-into-nothing.
        "min-width" => {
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
        }
        "max-width" => {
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
        }
        "min-height" => {
            if v.eq_ignore_ascii_case("auto") {
                style.min_height = None;
                return Some(true);
            }
            style.min_height = len(v);
            style.min_height.is_some()
        }
        "max-height" => {
            if v.eq_ignore_ascii_case("none") {
                style.max_height = None;
                return Some(true);
            }
            style.max_height = len(v);
            style.max_height.is_some()
        }
        "aspect-ratio" => {
            if let Some((ratio, has_ratio)) = parse_aspect_ratio_full(v) {
                style.aspect_ratio = ratio;
                style.has_aspect_ratio_val = has_ratio;
                true
            } else {
                false
            }
        }
        "box-sizing" => {
            style.box_sizing = match v {
                "content-box" => Some(BoxSizing::ContentBox),
                "border-box" => Some(BoxSizing::BorderBox),
                _ => return Some(false),
            };
            true
        }
        "background-clip" | "-webkit-background-clip" => {
            style.background_clip = Some(match v {
                "text" => BackgroundClip::Text,
                "border-box" => BackgroundClip::BorderBox,
                "padding-box" => BackgroundClip::PaddingBox,
                "content-box" => BackgroundClip::ContentBox,
                _ => return Some(false),
            });
            true
        }
        // box-decoration-break (#218): v1 consumed only by the inline
        // background-clip: text fill — `clone` restarts the gradient per
        // wrapped line, the initial `slice` keeps one continuous box.
        "box-decoration-break" | "-webkit-box-decoration-break" => {
            style.box_decoration_clone = match v {
                "clone" => true,
                "slice" => false,
                _ => return Some(false),
            };
            true
        }
        _ => return None,
    })
}
