//! Unmodeled CSS `var()` resolution, unconditionally-emitted property
//! classification, and direct streaming JSON string/kv serialization for
//! `dom_style_snap.rs`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use diting_dom::{DomTree, NodeId};

use super::enter_session_props;
use crate::ops::JsState;
use crate::ops::state::CachedUnmodeledVarRule;

fn contains_ascii_ci(haystack: &str, needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle_lower.len())
        .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

fn contains_var_ci(s: &str) -> bool {
    contains_ascii_ci(s, b"var(")
}

fn strip_important_tail(val: &str) -> (&str, bool) {
    let t = val.trim_end();
    if t.len() >= 10 && t.as_bytes()[t.len() - 10..].eq_ignore_ascii_case(b"!important") {
        (t[..t.len() - 10].trim_end(), true)
    } else if let Some(bang) = t.rfind('!') {
        if t[bang + 1..].trim().eq_ignore_ascii_case("important") {
            return (t[..bang].trim_end(), true);
        }
        (val, false)
    } else {
        (val, false)
    }
}

fn is_css_wide_keyword(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer"
    )
}

fn fmt_po_px(v: f64) -> String {
    let v = if v.abs() < 1e-6 { 0.0 } else { v };
    let r = v.round();
    if (v - r).abs() < 1e-4 {
        format!("{}px", r as i64)
    } else {
        let s = format!("{v:.4}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        format!("{s}px")
    }
}

fn split_top_ws(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    for (i, c) in s.char_indices() {
        match c {
            '(' => {
                depth += 1;
                if start.is_none() {
                    start = Some(i);
                }
            }
            ')' => depth = (depth - 1).max(0),
            c if depth == 0 && c.is_whitespace() => {
                if let Some(st) = start.take() {
                    out.push(&s[st..i]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    out
}

fn resolve_perspective_origin(
    raw: &str,
    origin_box: Option<(f32, f32)>,
    fonts: &diting_css::FontCtx,
) -> Option<String> {
    let toks = split_top_ws(raw.trim());
    let is_h = |t: &str| t.eq_ignore_ascii_case("left") || t.eq_ignore_ascii_case("right");
    let is_v = |t: &str| t.eq_ignore_ascii_case("top") || t.eq_ignore_ascii_case("bottom");
    let is_c = |t: &str| t.eq_ignore_ascii_case("center");
    let is_kw = |t: &str| is_h(t) || is_v(t) || is_c(t);

    let (x_tok, y_tok): (&str, &str) = match toks.as_slice() {
        [a] => {
            if is_v(a) {
                ("center", *a)
            } else {
                (*a, "center")
            }
        }
        [a, b] => {
            if (is_h(a) && is_h(b)) || (is_v(a) && is_v(b)) {
                return None;
            }
            if is_v(a) || is_h(b) {
                if is_kw(a) && is_kw(b) {
                    (*b, *a)
                } else {
                    return None;
                }
            } else {
                (*a, *b)
            }
        }
        _ => return None,
    };
    let parse_axis = |tok: &str, horiz: bool| -> Option<(f64, f64)> {
        if tok.eq_ignore_ascii_case("center") {
            Some((0.0, 50.0))
        } else if (horiz && tok.eq_ignore_ascii_case("left"))
            || (!horiz && tok.eq_ignore_ascii_case("top"))
        {
            Some((0.0, 0.0))
        } else if (horiz && tok.eq_ignore_ascii_case("right"))
            || (!horiz && tok.eq_ignore_ascii_case("bottom"))
        {
            Some((0.0, 100.0))
        } else {
            diting_css::eval_typed_dim(tok, "<length-percentage>", fonts)
        }
    };
    let (x_px, x_pct) = parse_axis(x_tok, true)?;
    let (y_px, y_pct) = parse_axis(y_tok, false)?;
    if let Some((w, h)) = origin_box {
        let x = x_px + (x_pct / 100.0) * f64::from(w);
        let y = y_px + (y_pct / 100.0) * f64::from(h);
        Some(format!("{} {}", fmt_po_px(x), fmt_po_px(y)))
    } else {
        let fmt_comp = |px: f64, pct: f64| -> String {
            if pct.abs() < 1e-9 {
                fmt_po_px(px)
            } else if px.abs() < 1e-9 {
                format!("{pct}%")
            } else {
                format!("calc({pct}% + {})", fmt_po_px(px))
            }
        };
        Some(format!(
            "{} {}",
            fmt_comp(x_px, x_pct),
            fmt_comp(y_px, y_pct)
        ))
    }
}

fn normalize_unmodeled_var_value(
    prop: &str,
    raw: &str,
    origin_box: Option<(f32, f32)>,
    fonts: &diting_css::FontCtx,
) -> Option<String> {
    let v = raw.trim();
    if v.is_empty() || is_css_wide_keyword(v) {
        return None;
    }
    match prop {
        "background-attachment" => {
            let parts: Vec<String> = v
                .split(',')
                .map(|p| p.trim().to_ascii_lowercase())
                .collect();
            if parts
                .iter()
                .all(|p| matches!(p.as_str(), "scroll" | "fixed" | "local"))
            {
                Some(parts.join(", "))
            } else {
                None
            }
        }
        "background-repeat" => {
            let low = v.to_ascii_lowercase();
            let toks: Vec<&str> = low.split_whitespace().collect();
            let ok = match toks.as_slice() {
                ["repeat" | "no-repeat" | "repeat-x" | "repeat-y" | "space" | "round"] => true,
                [a, b] => {
                    matches!(*a, "repeat" | "no-repeat" | "space" | "round")
                        && matches!(*b, "repeat" | "no-repeat" | "space" | "round")
                }
                _ => false,
            };
            ok.then(|| toks.join(" "))
        }
        "perspective-origin" => resolve_perspective_origin(v, origin_box, fonts),
        _ => {
            if diting_css::supports_declaration(prop, v) {
                Some(v.to_string())
            } else {
                None
            }
        }
    }
}

/// Properties that `computed_style_snapshot_json` ALWAYS emits for
/// `pseudo_kind == 0` (either unconditionally from `computed_style_value` or
/// unconditionally from `used_geometry` for `left`/`top`/`right`/`bottom`).
/// Filtering these out ONCE when building `var_rules_cache` eliminates the vast
/// majority of stylesheet `var()` rules before indexing or matching.
pub(super) fn is_always_emitted_prop(prop: &str) -> bool {
    matches!(
        prop,
        "position"
            | "z-index"
            | "display"
            | "float"
            | "clear"
            | "content"
            | "box-sizing"
            | "background-clip"
            | "overflow"
            | "overflow-x"
            | "overflow-y"
            | "border-collapse"
            | "list-style-position"
            | "table-layout"
            | "text-decoration-line"
            | "text-decoration-style"
            | "text-decoration-thickness"
            | "outline-style"
            | "outline-width"
            | "outline-offset"
            | "text-align"
            | "text-align-last"
            | "direction"
            | "line-height"
            | "word-spacing"
            | "font-style"
            | "font-variant-caps"
            | "font-variant-alternates"
            | "font-variant-emoji"
            | "font-variant-position"
            | "font-variant"
            | "overflow-wrap"
            | "white-space-collapse"
            | "writing-mode"
            | "object-fit"
            | "background-position"
            | "background-position-x"
            | "background-position-y"
            | "container-type"
            | "container-name"
            | "white-space"
            | "text-overflow"
            | "scrollbar-width"
            | "scrollbar-gutter"
            | "line-clamp"
            | "-webkit-line-clamp"
            | "color-scheme"
            | "accent-color"
            | "mask-image"
            | "-webkit-mask-image"
            | "clip-path"
            | "contain"
            | "will-change"
            | "transform-style"
            | "overflow-clip-margin"
            | "break-before"
            | "break-after"
            | "page-break-before"
            | "page-break-after"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "border-top-width"
            | "border-right-width"
            | "border-bottom-width"
            | "border-left-width"
            | "border-top-style"
            | "border-right-style"
            | "border-bottom-style"
            | "border-left-style"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-block-start"
            | "margin-block-end"
            | "margin-inline-start"
            | "margin-inline-end"
            | "padding-block-start"
            | "padding-block-end"
            | "padding-inline-start"
            | "padding-inline-end"
            | "transform-origin"
            | "border-radius"
            | "box-shadow"
            | "backdrop-filter"
            | "-webkit-backdrop-filter"
            | "filter"
            | "perspective"
            | "text-shadow"
            | "flex-direction"
            | "flex-wrap"
            | "flex-grow"
            | "flex-shrink"
            | "row-gap"
            | "column-gap"
            | "column-width"
            | "column-count"
            | "column-span"
            | "grid-template-rows"
            | "grid-template-columns"
            | "grid-template-areas"
            | "grid-auto-flow"
            | "grid-auto-rows"
            | "grid-auto-columns"
            | "grid-row-start"
            | "grid-row-end"
            | "grid-column-start"
            | "grid-column-end"
            | "justify-content"
            | "justify-items"
            | "justify-self"
            | "align-content"
            | "align-items"
            | "align-self"
            | "opacity"
            | "zoom"
            | "animation-name"
            | "animation-duration"
            | "animation-delay"
            | "animation-timing-function"
            | "animation-fill-mode"
            | "animation-iteration-count"
            | "animation-direction"
            | "animation-play-state"
            | "animation-timeline"
            | "animation-range-start"
            | "animation-range-end"
            | "transition-property"
            | "transition-duration"
            | "transition-delay"
            | "transition-timing-function"
            | "transition-behavior"
            | "scroll-behavior"
            | "left"
            | "top"
            | "right"
            | "bottom"
            | "width"
            | "height"
            | "min-width"
            | "max-width"
            | "min-height"
            | "max-height"
    )
}

/// Bitmask slot for the 14 properties in `COMPUTED_STYLE_PROPS` whose
/// `computed_style_value` may return `None` when unset/unmodeled.
#[inline]
pub(super) fn cond_prop_bit(prop: &str) -> Option<u16> {
    Some(match prop {
        "visibility" => 1 << 0,
        "pointer-events" => 1 << 1,
        "vertical-align" => 1 << 2,
        "text-decoration-color" => 1 << 3,
        "outline-color" => 1 << 4,
        "font-size" => 1 << 5,
        "font-weight" => 1 << 6,
        "text-transform" => 1 << 7,
        "color" => 1 << 8,
        "background-color" => 1 << 9,
        "background-image" => 1 << 10,
        "font-family" => 1 << 11,
        "flex-basis" => 1 << 12,
        "transform" => 1 << 13,
        "resize" => 1 << 14,
        _ => return None,
    })
}

#[inline]
fn is_prop_emitted(prop: &str, emitted_cond: u16) -> bool {
    is_always_emitted_prop(prop) || cond_prop_bit(prop).is_some_and(|bit| (emitted_cond & bit) != 0)
}

/// Append a JSON-escaped string literal (`"..."`) directly into `out`.
#[cfg(all(test, feature = "screenshot"))]
pub(super) fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    let bytes = s.as_bytes();
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'"' => Some("\\\""),
            b'\\' => Some("\\\\"),
            b'\x08' => Some("\\b"),
            b'\x0c' => Some("\\f"),
            b'\n' => Some("\\n"),
            b'\r' => Some("\\r"),
            b'\t' => Some("\\t"),
            0..=0x1f => None,
            _ => continue,
        };
        if start < i {
            out.push_str(&s[start..i]);
        }
        if let Some(e) = esc {
            out.push_str(e);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "\\u{:04x}", b);
        }
        start = i + 1;
    }
    if start < bytes.len() {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

#[inline]
#[cfg(all(test, feature = "screenshot"))]
pub(super) fn push_json_kv(out: &mut String, first: &mut bool, key: &str, val: &str) {
    if *first {
        *first = false;
    } else {
        out.push(',');
    }
    push_json_str(out, key);
    out.push(':');
    push_json_str(out, val);
}

pub(super) fn cached_unmodeled_var_rules_with_key(
    gs: &JsState,
) -> Option<(u64, Arc<Vec<CachedUnmodeledVarRule>>)> {
    let sheet_key = gs.sheet_parse_cache.borrow().as_ref().map(|(k, _)| *k)?;
    if let Some(hit) = gs
        .var_rules_cache
        .borrow()
        .as_ref()
        .and_then(|(k, arc)| (*k == sheet_key).then(|| Arc::clone(arc)))
    {
        return Some((sheet_key, hit));
    }
    let built: Vec<CachedUnmodeledVarRule> = {
        let guard = gs.sheet_parse_cache.borrow();
        let (_, parsed) = guard.as_ref()?;
        let mut out = Vec::new();
        for r in &parsed.0 {
            if !r.has_var_ref()
                && !contains_ascii_ci(&r.declarations, b"background-attachment")
                && !contains_ascii_ci(&r.declarations, b"perspective-origin")
            {
                continue;
            }
            let mut decls = Vec::new();
            for d in r.parsed_decls() {
                if d.is_custom || is_always_emitted_prop(&d.name) {
                    continue;
                }
                if d.has_var
                    || matches!(
                        d.name.as_str(),
                        "background-attachment" | "perspective-origin"
                    )
                {
                    decls.push((d.name.clone(), d.value.clone(), d.important));
                }
            }
            if !decls.is_empty() {
                out.push((r.selector.clone(), decls));
            }
        }
        out
    };
    let arc = Arc::new(built);
    *gs.var_rules_cache.borrow_mut() = Some((sheet_key, Arc::clone(&arc)));
    Some((sheet_key, arc))
}

/// Apply `var()` substitution (and unmodeled-property resolution like
/// `background-attachment` / `perspective-origin`) from matched stylesheet
/// rules and inline `style` onto the streaming computed-style JSON snapshot so
/// `getComputedStyle` resolves `var()` for every CSS property and never leaks
/// raw `"var(...)"`.
#[allow(clippy::too_many_arguments)]
pub(super) fn populate_unmodeled_var_props(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    custom: &diting_css::CustomProps,
    is_iframe_node: bool,
    emitted_cond: u16,
    origin_box: Option<(f32, f32)>,
    own_font_size: f32,
    viewport: (f32, f32),
    out: &mut Vec<(String, String)>,
) {
    let mut normal_unmodeled: HashMap<Cow<'_, str>, Cow<'_, str>> = HashMap::new();
    let mut important_unmodeled: HashMap<Cow<'_, str>, Cow<'_, str>> = HashMap::new();

    // 1. Matched stylesheet rules via the rightmost-compound indexed matcher
    //    (compiled once per stylesheet key, O(candidate_rules) per element,
    //    zero per-call selector re-parsing or linear scan).
    let rules_holder = cached_unmodeled_var_rules_with_key(gs);
    if let Some((sheet_key, rules)) = rules_holder.as_ref()
        && !rules.is_empty()
    {
        let matched = dom.match_indexed_selectors(
            nid,
            *sheet_key,
            rules.len(),
            || rules.iter().map(|(sel, _)| sel.as_str()).collect(),
            |ri| {
                rules[ri]
                    .1
                    .iter()
                    .any(|(prop, _, _)| !is_prop_emitted(prop, emitted_cond))
            },
        );
        for ri in matched {
            for (prop, val_no_imp, is_imp) in &rules[ri].1 {
                if is_prop_emitted(prop, emitted_cond) {
                    continue;
                }
                let dst = if *is_imp {
                    &mut important_unmodeled
                } else {
                    &mut normal_unmodeled
                };
                dst.insert(
                    Cow::Borrowed(prop.as_str()),
                    Cow::Borrowed(val_no_imp.as_str()),
                );
            }
        }
    }

    // 2. Inline `style` attribute on top of normal rules (borrows attribute
    //    slice directly with zero allocation when no var()/unmodeled prop).
    dom.with_node(nid, |n| {
        let Some(inline) = n.get_attribute("style") else {
            return;
        };
        if !contains_var_ci(inline)
            && !contains_ascii_ci(inline, b"background-attachment")
            && !contains_ascii_ci(inline, b"perspective-origin")
        {
            return;
        }
        for (prop, raw_val) in diting_css::split_declarations(inline) {
            if prop.starts_with("--") || is_prop_emitted(&prop, emitted_cond) {
                continue;
            }
            let (val_no_imp, is_imp) = strip_important_tail(&raw_val);
            let interested = contains_var_ci(val_no_imp)
                || matches!(
                    prop.as_str(),
                    "background-attachment" | "perspective-origin"
                );
            if !interested {
                continue;
            }
            let dst = if is_imp {
                &mut important_unmodeled
            } else {
                &mut normal_unmodeled
            };
            dst.insert(Cow::Owned(prop), Cow::Owned(val_no_imp.to_string()));
        }
    });

    for (prop, val) in important_unmodeled {
        normal_unmodeled.insert(prop, val);
    }

    if normal_unmodeled.is_empty() {
        return;
    }

    let mut merged_custom: Option<diting_css::CustomProps> = None;
    let mut props_guard: Option<diting_css::props::PropsScopeGuard> = None;
    let mut checked_missing = false;
    let fonts = diting_css::FontCtx {
        own: own_font_size,
        root: 16.0,
        viewport_w: viewport.0,
        viewport_h: viewport.1,
    };
    for (prop, raw_val) in normal_unmodeled {
        let resolved: Cow<'_, str> = if contains_var_ci(&raw_val) {
            if !checked_missing {
                checked_missing = true;
                if !is_iframe_node {
                    props_guard.get_or_insert_with(|| enter_session_props(gs, false));
                    let missing = diting_css::props::missing_initials(custom);
                    if !missing.is_empty() {
                        let mut c = custom.clone();
                        c.extend(missing);
                        merged_custom = Some(c);
                    }
                }
            }
            let custom_ref = merged_custom.as_ref().unwrap_or(custom);
            match diting_css::substitute_vars(&raw_val, custom_ref, 0) {
                Some(sub) => Cow::Owned(sub),
                None => continue, // IACVT -> fall back to initial/inherited default
            }
        } else {
            raw_val
        };
        if let Some(norm) = normalize_unmodeled_var_value(&prop, &resolved, origin_box, &fonts) {
            out.push((prop.into_owned(), norm));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::strip_important_tail;

    #[test]
    fn strip_important_tail_handles_multibyte_utf8_at_minus_10_without_panic() {
        // Reproduces the production crash.log panic where len() - 10 landed
        // inside a 2-byte NBSP (\u{a0}) or 3-byte CJK character.
        let nbsp = "'\u{a0}' 123456789";
        assert_eq!(strip_important_tail(nbsp), (nbsp, false));

        let cjk = "字体测试123456789";
        assert_eq!(strip_important_tail(cjk), (cjk, false));

        let cjk_imp = "字体测试 !IMPORTANT";
        assert_eq!(strip_important_tail(cjk_imp), ("字体测试", true));

        let spaced_imp = "字体测试 ! important";
        assert_eq!(strip_important_tail(spaced_imp), ("字体测试", true));
    }
}
