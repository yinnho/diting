//! Pure-Rust CSS color, keyword, and shorthand normalizers for `getComputedStyle`.

use super::computed_style_tables::COMPUTED_PROPS_KEBAB;
pub(crate) use super::css_color::css_computed_color;
use crate::webidl::core::convert::throw_dom_exception;
use crate::webidl::core::v8_util::{as_arr, webidl_cb};
use crate::webidl::fetch::blob_form::v8_str;

pub(crate) fn is_computed_color_prop(kebab: &str) -> bool {
    kebab == "color" || kebab.ends_with("-color")
}

pub(crate) fn css_computed_keyword(kebab: &str, raw: &str) -> Option<String> {
    let v = raw.trim().to_ascii_lowercase();
    if kebab == "column-rule-width" || kebab == "row-rule-width" {
        return match v.as_str() {
            "thin" => Some("1px".to_string()),
            "medium" => Some("3px".to_string()),
            "thick" => Some("5px".to_string()),
            _ => None,
        };
    }
    if (kebab == "column-rule-break" || kebab == "row-rule-break") && v == "auto" {
        return Some("normal".to_string());
    }
    if kebab.starts_with("corner-") && kebab.ends_with("-shape") {
        return match v.as_str() {
            "round" => Some("superellipse(1)".to_string()),
            "bevel" => Some("superellipse(0)".to_string()),
            "scoop" => Some("superellipse(-1)".to_string()),
            "notch" => Some("superellipse(-infinity)".to_string()),
            "squircle" => Some("superellipse(2)".to_string()),
            _ => None,
        };
    }
    if kebab == "offset-rotate" {
        if v == "auto" {
            return Some("auto 0deg".to_string());
        }
        if v == "reverse" {
            return Some("auto 180deg".to_string());
        }
    }
    if kebab == "text-emphasis-position" {
        let parts: Vec<&str> = v.split_whitespace().collect();
        let block = parts.iter().copied().find(|&p| p == "over" || p == "under");
        let side = parts.iter().copied().find(|&p| p == "left" || p == "right");
        if let Some(b) = block {
            if side == Some("right") || side.is_none() {
                return Some(b.to_string());
            }
            if side == Some("left") {
                return Some(format!("{b} left"));
            }
        }
    }
    None
}

fn css_layers<'a>(vals: &[&'a str]) -> Option<Vec<Vec<&'a str>>> {
    let lists: Vec<Vec<&'a str>> = vals
        .iter()
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .collect();
    if lists.iter().any(|l| l.is_empty()) {
        return None;
    }
    let n = lists.iter().map(Vec::len).max().unwrap_or(0);
    let mut rows = Vec::with_capacity(n);
    for i in 0..n {
        rows.push(lists.iter().map(|l| l[i % l.len()]).collect());
    }
    Some(rows)
}

#[allow(clippy::too_many_arguments)] // CSS animation shorthand has 8 grammar longhands
pub(crate) fn css_animation_shorthand(
    dur: &str,
    ease: &str,
    delay: &str,
    iter: &str,
    dir: &str,
    fill: &str,
    play: &str,
    name: &str,
) -> String {
    let Some(rows) = css_layers(&[dur, ease, delay, iter, dir, fill, play, name]) else {
        return String::new();
    };
    rows.into_iter()
        .map(|r| {
            let mut bits = Vec::new();
            let delay_set = r[2] != "0s";
            if r[0] != "0s" || delay_set {
                bits.push(r[0]);
            }
            if r[1] != "ease" {
                bits.push(r[1]);
            }
            if delay_set {
                bits.push(r[2]);
            }
            if r[3] != "1" {
                bits.push(r[3]);
            }
            if r[4] != "normal" {
                bits.push(r[4]);
            }
            if r[5] != "none" {
                bits.push(r[5]);
            }
            if r[6] != "running" {
                bits.push(r[6]);
            }
            if r[7] != "none" {
                bits.push(r[7]);
            }
            if bits.is_empty() {
                "none".to_string()
            } else {
                bits.join(" ")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn css_transition_shorthand(
    prop: &str,
    dur: &str,
    ease: &str,
    delay: &str,
    behavior: &str,
) -> String {
    let Some(rows) = css_layers(&[prop, dur, ease, delay, behavior]) else {
        return String::new();
    };
    rows.into_iter()
        .map(|r| {
            let mut bits = Vec::new();
            let delay_set = r[3] != "0s";
            if r[0] != "all" {
                bits.push(r[0]);
            }
            if r[1] != "0s" || delay_set {
                bits.push(r[1]);
            }
            if r[2] != "ease" {
                bits.push(r[2]);
            }
            if delay_set {
                bits.push(r[3]);
            }
            if r[4] != "normal" {
                bits.push(r[4]);
            }
            if bits.is_empty() {
                "all".to_string()
            } else {
                bits.join(" ")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn css_collapse4(t: &str, r: &str, b: &str, l: &str) -> String {
    if t.is_empty() || r.is_empty() || b.is_empty() || l.is_empty() {
        return String::new();
    }
    if t == r && r == b && b == l {
        return t.to_string();
    }
    if t == b && r == l {
        return format!("{t} {r}");
    }
    if r == l {
        return format!("{t} {r} {b}");
    }
    format!("{t} {r} {b} {l}")
}

pub(crate) fn css_pair(a: &str, b: &str) -> String {
    if a.is_empty() || b.is_empty() {
        return String::new();
    }
    if a == b {
        a.to_string()
    } else {
        format!("{a} {b}")
    }
}

pub(crate) fn css_expand4(raw: &str) -> Option<[String; 4]> {
    let p: Vec<&str> = raw.split_whitespace().collect();
    if p.is_empty() || p.len() > 4 {
        return None;
    }
    let t = p[0];
    let r = p.get(1).copied().unwrap_or(t);
    let b = p.get(2).copied().unwrap_or(t);
    let l = p.get(3).copied().unwrap_or(r);
    Some([t.to_string(), r.to_string(), b.to_string(), l.to_string()])
}

pub(crate) fn columns_string(width: &str, count: &str) -> String {
    let w = width.is_empty() || width == "auto";
    let n = count.is_empty() || count == "auto";
    if w && n {
        "auto".to_string()
    } else if w {
        count.to_string()
    } else if n {
        width.to_string()
    } else {
        format!("{width} {count}")
    }
}

pub(crate) fn parse_columns(raw: &str) -> (String, String) {
    let mut width = String::new();
    let mut count = String::new();
    for t in raw.split_whitespace() {
        if t.eq_ignore_ascii_case("auto") {
            continue;
        }
        let is_pos_num = {
            let mut sp = t.split('.');
            match (sp.next(), sp.next(), sp.next()) {
                (Some(a), None, None) => !a.is_empty() && a.bytes().all(|b| b.is_ascii_digit()),
                (Some(a), Some(b), None) => {
                    !a.is_empty()
                        && !b.is_empty()
                        && a.bytes().all(|x| x.is_ascii_digit())
                        && b.bytes().all(|x| x.is_ascii_digit())
                }
                _ => false,
            }
        };
        if is_pos_num {
            count = t.to_string();
        } else {
            width = t.to_string();
        }
    }
    (
        if width.is_empty() {
            "auto".to_string()
        } else {
            width
        },
        if count.is_empty() {
            "auto".to_string()
        } else {
            count
        },
    )
}

pub(crate) fn font_synthesis_bits(weight: &str, style: &str, small: &str) -> String {
    let mut bits = Vec::new();
    if weight != "none" {
        bits.push("weight");
    }
    if style != "none" {
        bits.push("style");
    }
    if small != "none" {
        bits.push("small-caps");
    }
    if bits.is_empty() {
        "none".to_string()
    } else {
        bits.join(" ")
    }
}

pub(crate) fn emphasis_style(style: &str) -> String {
    if style.is_empty() {
        return String::new();
    }
    if style
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("filled "))
    {
        style[7..].to_string()
    } else {
        style.to_string()
    }
}

pub(crate) fn is_len_unit_tok(low: &str) -> bool {
    let Some(num) = low
        .strip_suffix("rem")
        .or_else(|| low.strip_suffix("px"))
        .or_else(|| low.strip_suffix("em"))
        .or_else(|| low.strip_suffix('%'))
    else {
        return false;
    };
    if num == "0" {
        return true;
    }
    let rest = num.strip_prefix('-').unwrap_or(num);
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

pub(crate) fn parse_text_decoration(raw: &str) -> (String, String, String, String) {
    let mut lines: Vec<String> = Vec::new();
    let mut style = String::new();
    let mut color = String::new();
    let mut thick = String::new();
    let mut none = false;
    for p in raw.split_whitespace() {
        let low = p.to_ascii_lowercase();
        if matches!(
            low.as_str(),
            "underline" | "overline" | "line-through" | "blink" | "none"
        ) {
            if low == "none" {
                none = true;
                lines.clear();
            } else if !lines.contains(&low) {
                lines.push(low);
            }
        } else if matches!(
            low.as_str(),
            "solid" | "double" | "dotted" | "dashed" | "wavy"
        ) {
            style = low;
        } else if low == "auto" || low == "from-font" || is_len_unit_tok(&low) {
            thick = if low == "0" {
                "0px".to_string()
            } else {
                p.to_string()
            };
        } else {
            color = css_computed_color(p).unwrap_or_else(|| p.to_string());
        }
    }
    let line = if none && lines.is_empty() {
        "none".to_string()
    } else {
        ["underline", "overline", "line-through", "blink"]
            .into_iter()
            .filter(|k| lines.iter().any(|l| l == k))
            .collect::<Vec<_>>()
            .join(" ")
    };
    (line, style, color, thick)
}

pub(crate) fn parse_border_edge(raw: &str) -> (String, String, String) {
    let mut width = String::new();
    let mut style = String::new();
    let mut color = String::new();
    for p in raw.split_whitespace() {
        let low = p.to_ascii_lowercase();
        if matches!(
            low.as_str(),
            "none"
                | "hidden"
                | "dotted"
                | "dashed"
                | "solid"
                | "double"
                | "groove"
                | "ridge"
                | "inset"
                | "outset"
        ) {
            style = low;
        } else if let Some(w) = match low.as_str() {
            "thin" => Some("1px"),
            "medium" => Some("3px"),
            "thick" => Some("5px"),
            _ => None,
        } {
            width = w.to_string();
        } else if is_len_unit_tok(&low) {
            width = if low == "0" {
                "0px".to_string()
            } else {
                p.to_string()
            };
        } else {
            color = css_computed_color(p).unwrap_or_else(|| p.to_string());
        }
    }
    (width, style, color)
}

pub(crate) fn is_css_wide_kw(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "inherit" | "initial" | "unset" | "revert" | "revert-layer"
    )
}

pub(crate) fn prop_to_kebab(raw_prop: &str) -> String {
    if raw_prop.starts_with("--") {
        return raw_prop.to_string();
    }
    let mut out = String::with_capacity(raw_prop.len() + 4);
    for ch in raw_prop.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch.to_ascii_lowercase());
        }
    }
    if out.starts_with("webkit-") {
        format!("-{out}")
    } else {
        out
    }
}

#[rustfmt::skip]
pub(crate) fn is_rebuilt_shorthand(kebab: &str) -> bool {
    matches!(
        kebab,
        "margin" | "padding" | "border" | "border-width" | "border-style" | "border-color"
        | "outline" | "border-top" | "border-right"
        | "border-bottom" | "border-left" | "font" | "flex" | "flex-flow" | "list-style"
        | "background" | "animation" | "transition" | "margin-block" | "margin-inline"
        | "padding-block" | "padding-inline" | "inset" | "inset-block" | "inset-inline"
        | "border-block" | "border-inline" | "border-block-start" | "border-block-end"
        | "border-inline-start" | "border-inline-end" | "border-block-width" | "border-block-style"
        | "border-block-color" | "border-inline-width" | "border-inline-style" | "border-inline-color"
        | "column-rule" | "row-rule" | "rule" | "rule-break" | "rule-color" | "rule-style"
        | "rule-width" | "rule-visibility-items" | "rule-inset" | "rule-inset-cap"
        | "rule-inset-end" | "rule-inset-junction" | "rule-inset-start" | "column-rule-inset"
        | "column-rule-inset-cap" | "column-rule-inset-end" | "column-rule-inset-junction"
        | "column-rule-inset-start" | "row-rule-inset" | "row-rule-inset-cap" | "row-rule-inset-end"
        | "row-rule-inset-junction" | "row-rule-inset-start" | "scroll-margin" | "scroll-padding"
        | "scroll-margin-block" | "scroll-margin-inline" | "scroll-padding-block"
        | "scroll-padding-inline" | "text-emphasis" | "text-wrap" | "text-box" | "columns"
        | "font-synthesis" | "-webkit-text-stroke" | "gap" | "grid-gap" | "grid-row-gap"
        | "grid-column-gap" | "grid-template" | "text-decoration" | "place-content"
        | "place-items" | "place-self" | "grid" | "grid-area" | "container" | "animation-range"
        | "interest-delay" | "position-try" | "scroll-timeline" | "view-timeline"
        | "timeline-trigger" | "timeline-trigger-activation-range" | "timeline-trigger-active-range"
        | "page-break-after" | "page-break-before" | "page-break-inside" | "word-wrap" | "size"
        | "page" | "page-margin-safety" | "page-orientation"
        | "corner-shape" | "corner-top-shape" | "corner-right-shape" | "corner-bottom-shape"
        | "corner-left-shape" | "corner-block-start-shape" | "corner-block-end-shape"
        | "corner-inline-start-shape" | "corner-inline-end-shape"
    )
}

webidl_cb!(pub(crate) fn cb_cs_readonly_throw(scope) {
    throw_dom_exception(
        scope,
        "These styles are computed, and therefore the styles are read-only.",
        "NoModificationAllowedError",
    );
});

webidl_cb!(pub(crate) fn cb_cs_px_set(scope) {
    throw_dom_exception(
        scope,
        "Failed to set an indexed or named property on 'CSSStyleDeclaration': These styles are computed, and therefore read-only.",
        "NoModificationAllowedError",
    );
});

pub(crate) fn cs_item_impl(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    let idx = args.get(0).uint32_value(scope).unwrap_or(u32::MAX) as usize;
    if let Some(&s) = COMPUTED_PROPS_KEBAB.get(idx) {
        rv.set(v8_str(scope, s).into());
        return;
    }
    if let Some(ctx) = as_arr(args.data()) {
        let global = scope.get_current_context().global(scope);
        if let Some(sv) = super::computed_style_proxy::custom_prop_at(
            scope,
            global,
            ctx,
            idx - COMPUTED_PROPS_KEBAB.len(),
        ) {
            rv.set(sv);
            return;
        }
    }
    rv.set(v8_str(scope, "").into());
}

pub(crate) fn parse_canonical_uint(s: &str) -> Option<usize> {
    if s == "0" {
        return Some(0);
    }
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<usize>().ok()
}

pub(crate) const INVALID_PSEUDO_SENTINEL: &str = "\0invalid_pseudo";

#[rustfmt::skip]
const KNOWN_PSEUDOS: &[&str] = &[
    "::before", "::after", "::first-line", "::first-letter", "::marker", "::backdrop",
    "::placeholder", "::selection", "::file-selector-button", "::cue", "::target-text",
    "::spelling-error", "::grammar-error", "::details-content", "::checkmark", "::picker-icon",
    "::view-transition",
];

fn unescape_pseudo_ident(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    let mut first = true;
    let mut after_single_dash = false;
    while let Some(c) = chars.next() {
        if c == '\\' {
            let &next = chars.peek()?;
            if matches!(next, '\n' | '\r' | '\x0c') {
                return None;
            }
            let decoded = if next.is_ascii_hexdigit() {
                let mut val = 0u32;
                let mut digits = 0;
                while digits < 6 {
                    if let Some(&h) = chars.peek()
                        && let Some(d) = h.to_digit(16)
                    {
                        val = (val << 4) | d;
                        digits += 1;
                        chars.next();
                        continue;
                    }
                    break;
                }
                if let Some(&ws) = chars.peek() {
                    if ws == '\r' {
                        chars.next();
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                    } else if matches!(ws, ' ' | '\t' | '\n' | '\x0c') {
                        chars.next();
                    }
                }
                if val == 0 || (0xD800..=0xDFFF).contains(&val) || val > 0x10_FFFF {
                    '\u{FFFD}'
                } else {
                    char::from_u32(val).unwrap_or('\u{FFFD}')
                }
            } else {
                chars.next().unwrap()
            };
            out.push(decoded);
            first = false;
            after_single_dash = false;
            continue;
        }
        let valid_name = c.is_ascii_alphanumeric() || c == '-' || c == '_' || (c as u32) >= 0x80;
        if !valid_name {
            return None;
        }
        if first {
            if c.is_ascii_digit() {
                return None;
            }
            if c == '-' {
                after_single_dash = true;
            }
            first = false;
        } else if after_single_dash {
            if c.is_ascii_digit() {
                return None;
            }
            after_single_dash = false;
        }
        out.push(c);
    }
    if out == "-" {
        return None;
    }
    Some(out)
}

/// CSSOM §6.4 `getComputedStyle(elt, pseudoElt)` pseudo-element parsing.
pub(crate) fn normalize_pseudo_elt(
    scope: &mut v8::PinScope<'_, '_>,
    pseudo_val: v8::Local<'_, v8::Value>,
) -> Result<Option<String>, ()> {
    if pseudo_val.is_null_or_undefined() {
        return Ok(None);
    }
    let Some(raw_js) = pseudo_val.to_string(scope) else {
        return Err(());
    };
    let raw = raw_js.to_rust_string_lossy(scope);
    if raw.is_empty() || !raw.starts_with(':') {
        return Ok(None);
    }
    if raw.contains('\0') {
        return Ok(Some(INVALID_PSEUDO_SENTINEL.to_string()));
    }
    let (double_colon, after_colons) = if let Some(r) = raw.strip_prefix("::") {
        (true, r)
    } else {
        (false, &raw[1..])
    };
    if let Some(lp) = after_colons.find('(') {
        if !double_colon {
            return Ok(Some(INVALID_PSEUDO_SENTINEL.to_string()));
        }
        let fn_raw = &after_colons[..lp];
        let Some(fn_name) = unescape_pseudo_ident(fn_raw).map(|x| x.to_ascii_lowercase()) else {
            return Ok(Some(INVALID_PSEUDO_SENTINEL.to_string()));
        };
        let rest = &after_colons[lp + 1..];
        let inner = if let Some(stripped) = rest.strip_suffix(')') {
            stripped
        } else if rest.contains(')') {
            return Ok(Some(INVALID_PSEUDO_SENTINEL.to_string()));
        } else {
            rest
        };
        let arg = inner.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c'));
        if matches!(
            fn_name.as_str(),
            "highlight"
                | "view-transition-group"
                | "view-transition-image-pair"
                | "view-transition-old"
                | "view-transition-new"
        ) && let Some(id) = unescape_pseudo_ident(arg)
        {
            return Ok(Some(format!("::{fn_name}({id})")));
        }
        if fn_name == "picker" && rest.ends_with(')') && arg.eq_ignore_ascii_case("select") {
            return Ok(Some("::picker(select)".to_string()));
        }
        return Ok(Some(INVALID_PSEUDO_SENTINEL.to_string()));
    }
    let Some(ident) = unescape_pseudo_ident(after_colons).map(|x| x.to_ascii_lowercase()) else {
        return Ok(Some(INVALID_PSEUDO_SENTINEL.to_string()));
    };
    if !double_colon {
        if matches!(
            ident.as_str(),
            "before" | "after" | "first-line" | "first-letter"
        ) {
            return Ok(Some(format!("::{ident}")));
        }
        return Ok(Some(INVALID_PSEUDO_SENTINEL.to_string()));
    }
    let canon = format!("::{ident}");
    if KNOWN_PSEUDOS.contains(&canon.as_str()) {
        return Ok(Some(canon));
    }
    Ok(Some(INVALID_PSEUDO_SENTINEL.to_string()))
}

/// True when the computed-style proxy must behave as an empty
/// `CSSStyleDeclaration` (`length === 0`, all values `""`).
pub(crate) fn is_empty_computed_style(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: v8::Local<'_, v8::Array>,
) -> bool {
    use crate::webidl::core::v8_util::as_obj;
    let pseudo_opt = ctx
        .get_index(scope, 2)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    if pseudo_opt.as_deref() == Some(INVALID_PSEUDO_SENTINEL) {
        return true;
    }
    let Some(el) = ctx.get_index(scope, 0) else {
        return false;
    };
    let el_obj = as_obj(el);
    let nid_opt = el_obj
        .and_then(|eo| crate::dom_wrapper::dom_node_nid(scope, eo))
        .and_then(|n| u32::try_from(n).ok());
    let sig_opt = if pseudo_opt.is_none() && nid_opt.is_some() {
        super::computed_style::CsEpochSig::current(scope)
    } else {
        None
    };
    let global = scope.get_current_context().global(scope);
    is_empty_computed_style_el(
        scope,
        global,
        el,
        el_obj,
        pseudo_opt.as_deref(),
        nid_opt,
        sig_opt,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn is_empty_computed_style_el(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
    el: v8::Local<'_, v8::Value>,
    el_obj: Option<v8::Local<'_, v8::Object>>,
    pseudo: Option<&str>,
    nid_opt: Option<u32>,
    sig_opt: Option<super::computed_style::CsEpochSig>,
) -> bool {
    use crate::webidl::core::v8_util::{as_obj, prop_bool};
    use crate::webidl::fetch::blob_form::{call_method, get_prop};
    if pseudo == Some(INVALID_PSEUDO_SENTINEL) {
        return true;
    }
    let Some(eo) = el_obj else {
        return false;
    };
    if el.is_null_or_undefined() {
        return false;
    }
    if let (Some(sig), Some(nid)) = (sig_opt, nid_opt)
        && let Some(cached) = super::computed_style::cs_fast_get_empty(scope, sig, nid)
    {
        return cached;
    }
    let Some(nid_v) = crate::dom_wrapper::dom_node_nid_opt(scope, eo) else {
        return false;
    };
    let res = if let Some(conn) =
        crate::webidl::dom::domcore_node::main_doc_connected_fast(scope, global, nid_v)
    {
        !conn || is_outside_flat_tree_nid(scope, nid_opt)
    } else {
        let doc_opt = get_prop(scope, eo, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(as_obj);
        let is_conn = prop_bool(scope, eo, "isConnected");
        if is_conn {
            if doc_opt
                .and_then(|doc| get_prop(scope, doc, "defaultView"))
                .is_some_and(|dv| dv.is_null())
                || is_outside_flat_tree_nid(scope, nid_opt)
            {
                true
            } else {
                doc_opt.is_some_and(|doc| is_in_hidden_iframe(scope, doc))
            }
        } else if let Some(doc) = doc_opt
            && get_prop(scope, doc, "defaultView").is_some_and(|v| !v.is_null_or_undefined())
        {
            let doc_root = get_prop(scope, doc, "documentElement");
            if doc_root.is_some_and(|dr| dr.strict_equals(el)) {
                is_in_hidden_iframe(scope, doc)
            } else if let Some(contains) = get_prop(scope, doc, "contains")
                && contains.is_function()
                && call_method(scope, doc, "contains", &[el])
                    .is_some_and(|v| v.boolean_value(scope))
            {
                is_outside_flat_tree_nid(scope, nid_opt) || is_in_hidden_iframe(scope, doc)
            } else {
                true
            }
        } else {
            true
        }
    };
    if let (Some(sig), Some(nid)) = (sig_opt, nid_opt) {
        super::computed_style::cs_fast_put_empty(scope, sig, nid, res);
    }
    res
}

fn is_outside_flat_tree_nid(scope: &mut v8::PinScope<'_, '_>, nid_opt: Option<u32>) -> bool {
    let Some(nid_u) = nid_opt else {
        return false;
    };
    crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let dom = h.0;
        let mut cur = diting_dom::NodeId::new(nid_u);
        for _ in 0..256 {
            let parent_opt = dom.with_node(cur, |n| n.parent).flatten();
            let Some(p) = parent_opt else {
                break;
            };
            if dom.shadow_root(p).is_some() && dom.assigned_slot(cur).is_none() {
                return true;
            }
            cur = p;
        }
        false
    })
    .unwrap_or(false)
}

fn is_in_hidden_iframe(scope: &mut v8::PinScope<'_, '_>, doc: v8::Local<'_, v8::Object>) -> bool {
    use crate::webidl::core::v8_util::as_obj;
    use crate::webidl::fetch::blob_form::get_prop;
    let mut cur_doc = Some(doc);
    for _ in 0..16 {
        let Some(d) = cur_doc else {
            break;
        };
        let Some(iframe) = get_prop(scope, d, "_iframeEl")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(as_obj)
            .or_else(|| {
                get_prop(scope, d, "defaultView")
                    .and_then(as_obj)
                    .and_then(|w| get_prop(scope, w, "frameElement"))
                    .filter(|v| v.is_object() && !v.is_null())
                    .and_then(as_obj)
            })
        else {
            break;
        };
        // Fast pure-Rust ancestor chain check when the enclosing `<iframe>`
        // lives in the main document: replaces up to 64 JS `parentElement` +
        // `computed_style_prop` calls with a single Rust style-chain query.
        if let Some(iframe_nid) = crate::dom_wrapper::dom_node_nid(scope, iframe)
            && iframe_nid >= 0
            && crate::dom_direct::with_dom_tree_ref(scope, |h| h.is_connected(iframe_nid))
                == Some(true)
            && let Some(Some(hidden)) = crate::layout_host::with_layout_host_ref(scope, |h| {
                h.has_display_none_chain_in(iframe_nid, None)
            })
        {
            return hidden;
        }
        let mut cur_el = Some(iframe);
        for _ in 0..64 {
            let Some(e) = cur_el else {
                break;
            };
            if let Some(nid_i) = crate::dom_wrapper::dom_node_nid(scope, e)
                && nid_i >= 0
                && let Some(disp) = crate::layout_host::with_layout_host_ref(scope, |h| {
                    h.computed_style_prop(nid_i, "display|style_only")
                })
                && disp.eq_ignore_ascii_case("none")
            {
                return true;
            }
            cur_el = get_prop(scope, e, "parentElement")
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(as_obj);
        }
        cur_doc = get_prop(scope, iframe, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(as_obj)
            .filter(|od| !od.strict_equals(d.into()));
    }
    false
}
