//! animation shorthand + @keyframes body parsing.
//!
//! This module names the declaration split, the easing tokens, and the
//! number parser it shares with the rest of the cascade.

use crate::len_parse::CssF32;
use crate::split_declarations;
use crate::transition::{AnimationSpec, TimedShorthand};

/// One `@keyframes` stop (`from` = 0, `to` = 1, `NN%` = NN/100) with raw
/// declarations. Values stay raw strings because `var()` in stop values
/// (e.g. `to { opacity: var(--o, 1) }`) substitutes against the custom
/// properties of whichever element declares `animation:` — resolved per
/// element at sample time, not at parse time.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyframeStop {
    pub offset: f32,
    pub decls: Vec<(String, String)>,
}

/// All stops of one `@keyframes` name, sorted by offset ascending.
#[derive(Debug, Clone, PartialEq)]
pub struct Keyframes {
    pub stops: Vec<KeyframeStop>,
}

pub type KeyframesMap = std::collections::HashMap<String, Keyframes>;

/// Parse the body of one `@keyframes` rule: top-level `{ ... }` blocks
/// whose selector is `from`, `to`, or a percentage. Stops sort by offset;
/// a body with no surviving stop yields None.
pub(crate) fn parse_keyframes_body(inner: &str) -> Option<Keyframes> {
    let mut stops = Vec::new();
    let mut sel = String::new();
    let mut body = String::new();
    let mut depth = 0usize;
    let mut in_comment = false;
    let mut chars = inner.chars().peekable();
    let flush = |sel: &mut String, body: &mut String, stops: &mut Vec<KeyframeStop>| {
        let trimmed = sel.trim();
        let offset = if trimmed.eq_ignore_ascii_case("from") {
            Some(0.0)
        } else if trimmed.eq_ignore_ascii_case("to") {
            Some(1.0)
        } else {
            trimmed
                .strip_suffix('%')
                .and_then(|n| n.trim().css_f32().map(|p| p / 100.0))
        };
        if let Some(offset) = offset.filter(|o| o.is_finite() && (0.0..=1.0).contains(o)) {
            let decls = split_declarations(body);
            if !decls.is_empty() {
                stops.push(KeyframeStop { offset, decls });
            }
        }
        sel.clear();
        body.clear();
    };
    while let Some(c) = chars.next() {
        if in_comment {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_comment = false;
            }
            continue;
        }
        if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            in_comment = true;
            continue;
        }
        if c == '{' {
            depth += 1;
            if depth > 1 {
                body.push(c);
            }
        } else if c == '}' && depth > 0 {
            depth -= 1;
            if depth == 0 {
                flush(&mut sel, &mut body, &mut stops);
            } else {
                body.push(c);
            }
        } else if depth == 0 {
            sel.push(c);
        } else {
            body.push(c);
        }
    }
    if !sel.trim().is_empty() {
        flush(&mut sel, &mut body, &mut stops);
    }
    if stops.is_empty() {
        return None;
    }
    stops.sort_by(|a, b| {
        a.offset
            .partial_cmp(&b.offset)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Some(Keyframes { stops })
}

/// Parse the `animation` shorthand (v1 single-animation subset). Time tokens
/// fill duration then delay in order; keyword/cubic-bezier tokens set the
/// easing; `forwards`/`both` set fill; the remaining identifier is the name.
/// `none` as the first non-keyword token means no animation at all.
pub(crate) fn parse_animation_shorthand(v: &str) -> Option<AnimationSpec> {
    let mut timed = TimedShorthand::default();
    let mut fill_forwards = false;
    let mut fill_backwards = false;
    let mut iterations = 1.0f32;
    let mut paused = false;
    let mut direction = 0u8;
    let mut name: Option<String> = None;
    for tok in TimedShorthand::first_entry_tokens(v) {
        let low = tok.to_ascii_lowercase();
        if timed.try_consume(&tok, &low).ok()? {
            continue;
        }
        match low.as_str() {
            "forwards" => fill_forwards = true,
            "backwards" => fill_backwards = true,
            "both" => {
                fill_forwards = true;
                fill_backwards = true;
            }
            "infinite" => iterations = f32::INFINITY,
            "paused" => paused = true,
            "running" => paused = false,
            "normal" => direction = 0,
            "reverse" => direction = 1,
            "alternate" => direction = 2,
            "alternate-reverse" => direction = 3,
            "none" => {}
            _ => {
                if tok.contains('(') {
                    // Unsupported functional timing function invalidates the shorthand.
                    return None;
                } else if tok
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == '.')
                    && !tok.is_empty()
                {
                    if tok
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_digit() || c == '.')
                    {
                        if let Ok(n) = tok.parse::<f32>()
                            && n.is_finite()
                            && n >= 0.0
                        {
                            iterations = n;
                        }
                        continue;
                    }
                    if name.is_none() {
                        name = Some(tok);
                    }
                }
            }
        }
    }
    let name = name?;
    let (duration, delay, easing) = timed.finish();
    Some(AnimationSpec {
        name,
        duration,
        delay,
        easing,
        fill_forwards,
        fill_backwards,
        iterations,
        paused,
        direction,
    })
}

/// Apply one CSS Animations 1 `animation-*` longhand onto `style.animation`
/// (first comma entry, supporting CSS Values 4 `calc()` for time/number).
pub(crate) fn apply_animation_longhand(
    style: &mut crate::ComputedStyle,
    name: &str,
    v: &str,
    fonts: &crate::FontCtx,
) -> bool {
    let first = crate::split_top_level_commas(v)
        .into_iter()
        .next()
        .unwrap_or_default();
    let tok = first.trim();
    if tok.is_empty() {
        return false;
    }
    match name {
        "animation-name" => {
            if tok.eq_ignore_ascii_case("none") {
                if let Some(a) = style.animation.as_deref_mut() {
                    a.name = "none".to_string();
                }
                return true;
            }
            let unquoted = if (tok.starts_with('"') && tok.ends_with('"') && tok.len() >= 2)
                || (tok.starts_with('\'') && tok.ends_with('\'') && tok.len() >= 2)
            {
                &tok[1..tok.len() - 1]
            } else {
                tok
            };
            if unquoted.is_empty() {
                return false;
            }
            let spec = style
                .animation
                .get_or_insert_with(|| Box::new(AnimationSpec::default()));
            spec.name = unquoted.to_string();
            true
        }
        "animation-duration" | "animation-delay" => {
            let secs = if tok.eq_ignore_ascii_case("auto") && name == "animation-duration" {
                Some(0.0)
            } else {
                crate::props_compute::eval_typed_dim(tok, "<time>", fonts).map(|(s, _)| s as f32)
            };
            let Some(s) =
                secs.filter(|s| s.is_finite() && (name == "animation-delay" || *s >= 0.0))
            else {
                return false;
            };
            let spec = style
                .animation
                .get_or_insert_with(|| Box::new(AnimationSpec::default()));
            if name == "animation-duration" {
                spec.duration = s;
            } else {
                spec.delay = s;
            }
            true
        }
        "animation-timing-function" => {
            let Some(e) = crate::transition::parse_easing_token(tok) else {
                return false;
            };
            let spec = style
                .animation
                .get_or_insert_with(|| Box::new(AnimationSpec::default()));
            spec.easing = e;
            true
        }
        "animation-iteration-count" => {
            let count = if tok.eq_ignore_ascii_case("infinite") {
                Some(f32::INFINITY)
            } else {
                crate::props_compute::eval_typed_dim(tok, "<number>", fonts)
                    .map(|(n, _)| n as f32)
                    .filter(|n| n.is_finite() && *n >= 0.0)
            };
            let Some(c) = count else {
                return false;
            };
            let spec = style
                .animation
                .get_or_insert_with(|| Box::new(AnimationSpec::default()));
            spec.iterations = c;
            true
        }
        "animation-fill-mode" => {
            let (fwd, bwd) = match tok.to_ascii_lowercase().as_str() {
                "none" => (false, false),
                "forwards" => (true, false),
                "backwards" => (false, true),
                "both" => (true, true),
                _ => return false,
            };
            let spec = style
                .animation
                .get_or_insert_with(|| Box::new(AnimationSpec::default()));
            spec.fill_forwards = fwd;
            spec.fill_backwards = bwd;
            true
        }
        "animation-direction" => {
            let dir = match tok.to_ascii_lowercase().as_str() {
                "normal" => 0,
                "reverse" => 1,
                "alternate" => 2,
                "alternate-reverse" => 3,
                _ => return false,
            };
            let spec = style
                .animation
                .get_or_insert_with(|| Box::new(AnimationSpec::default()));
            spec.direction = dir;
            true
        }
        "animation-play-state" => {
            let paused = match tok.to_ascii_lowercase().as_str() {
                "running" => false,
                "paused" => true,
                _ => return false,
            };
            let spec = style
                .animation
                .get_or_insert_with(|| Box::new(AnimationSpec::default()));
            spec.paused = paused;
            true
        }
        _ => false,
    }
}
