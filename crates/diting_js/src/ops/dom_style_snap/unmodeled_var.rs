//! Unmodeled CSS `var()` resolution, unconditionally-emitted property
//! classification, and direct streaming JSON string/kv serialization for
//! `dom_style_snap.rs`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use diting_dom::{DomTree, NodeId};

use super::enter_session_props;
use crate::ops::state::CachedUnmodeledVarRule;
use crate::ops::JsState;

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

fn normalize_unmodeled_var_value(prop: &str, raw: &str) -> Option<String> {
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
        "perspective-origin" => Some(v.to_string()),
        _ => {
            if diting_css::supports_declaration(prop, v) {
                Some(v.to_string())
            } else {
                None
            }
        }
    }
}

fn is_valid_custom_name(name: &str) -> bool {
    name.len() > 2
        && name.starts_with("--")
        && !name.bytes().any(|b| {
            b.is_ascii_whitespace()
                || matches!(
                    b,
                    b'{' | b'}' | b'[' | b']' | b'(' | b')' | b';' | b',' | b':' | b'!'
                )
        })
}

fn substitute_vars_unmodeled(
    value: &str,
    custom: &diting_css::CustomProps,
    depth: usize,
) -> Option<String> {
    if depth > 12 {
        return None;
    }
    if !contains_var_ci(value) {
        return Some(value.to_string());
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    loop {
        let Some(start) = rest
            .as_bytes()
            .windows(4)
            .position(|w| w.eq_ignore_ascii_case(b"var("))
        else {
            out.push_str(rest);
            break;
        };
        let bytes = rest.as_bytes();
        let mut stack = vec![b'('];
        let mut quote: Option<u8> = None;
        let mut comma_idx: Option<usize> = None;
        let mut i = start + 4;
        let mut end = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == b'\\' && i + 1 < bytes.len() {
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
                    if comma_idx.is_none() && stack.len() == 1 {
                        return None;
                    }
                    quote = Some(b);
                }
                b'(' | b'[' | b'{' => {
                    if comma_idx.is_none() && stack.len() == 1 {
                        return None;
                    }
                    stack.push(b);
                }
                b')' => {
                    if stack.last() != Some(&b'(') {
                        return None;
                    }
                    stack.pop();
                    if stack.is_empty() {
                        end = Some(i);
                        break;
                    }
                }
                b']' => {
                    if stack.last() != Some(&b'[') {
                        return None;
                    }
                    stack.pop();
                }
                b'}' => {
                    if stack.last() != Some(&b'{') {
                        return None;
                    }
                    stack.pop();
                }
                b',' if stack.len() == 1 && comma_idx.is_none() => comma_idx = Some(i),
                b';' | b'!' if stack.len() == 1 => return None,
                _ => {}
            }
            i += 1;
        }
        let (inner_end, next_off) = match end {
            Some(p) => (p, p + 1),
            None => {
                if stack.iter().any(|&d| d == b'[' || d == b'{') {
                    return None;
                }
                (bytes.len(), bytes.len())
            }
        };
        let (name_raw, fb_raw) = match comma_idx {
            Some(ci) => (&rest[start + 4..ci], Some(&rest[ci + 1..inner_end])),
            None => (&rest[start + 4..inner_end], None),
        };
        let name = name_raw.trim();
        if !is_valid_custom_name(name) {
            return None;
        }
        let repl = match custom
            .get(name)
            .and_then(|v| substitute_vars_unmodeled(v, custom, depth + 1))
        {
            Some(r) => r,
            None => {
                let f = fb_raw?;
                let ft = f.trim();
                let f_eff = if ft.is_empty() && !f.is_empty() {
                    " "
                } else {
                    ft
                };
                substitute_vars_unmodeled(f_eff, custom, depth + 1)?
            }
        };
        out.push_str(&rest[..start]);
        out.push_str(&repl);
        if out.len() > 64 * 1024 {
            return None;
        }
        rest = &rest[next_off..];
    }
    Some(out)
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
            | "font-variant-caps"
            | "font-variant-alternates"
            | "font-variant-emoji"
            | "font-variant-position"
            | "font-variant"
            | "overflow-wrap"
            | "white-space-collapse"
            | "writing-mode"
            | "object-fit"
            | "background-position-x"
            | "container-type"
            | "container-name"
            | "white-space"
            | "text-overflow"
            | "scrollbar-width"
            | "scrollbar-gutter"
            | "line-clamp"
            | "-webkit-line-clamp"
            | "color-scheme"
            | "mask-image"
            | "-webkit-mask-image"
            | "clip-path"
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
    out: &mut Vec<(String, String)>,
) {
    let mut normal_unmodeled: HashMap<Cow<'_, str>, Cow<'_, str>> = HashMap::new();
    let mut important_unmodeled: HashMap<Cow<'_, str>, Cow<'_, str>> = HashMap::new();

    // 1. Matched stylesheet rules via the rightmost-compound indexed matcher
    //    (compiled once per stylesheet key, O(candidate_rules) per element,
    //    zero per-call selector re-parsing or linear scan).
    let rules_holder = cached_unmodeled_var_rules_with_key(gs);
    if let Some((sheet_key, rules)) = rules_holder.as_ref() {
        if !rules.is_empty() {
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
            match substitute_vars_unmodeled(&raw_val, custom_ref, 0) {
                Some(sub) => Cow::Owned(sub),
                None => continue, // IACVT -> fall back to initial/inherited default
            }
        } else {
            raw_val
        };
        if let Some(norm) = normalize_unmodeled_var_value(&prop, &resolved) {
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
