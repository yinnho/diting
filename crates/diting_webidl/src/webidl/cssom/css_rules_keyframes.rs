//! Split partner for `css_rules_d1m.rs` (god-file ratchet): CSS declaration
//! value canonicalizers and `CSSKeyframesRule` / `CSSGroupingRule` methods.

use v8::{self, Local};

use super::css_rules::{
    build_rule, detach_rule_tree, get_rec, make_decl, mk_rule, notify_sheet_changed,
    sync_rule_list_wrapper, unpack_op, unpack_slot,
};
use super::css_rules_parse::{CssItem, scan_css};
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::core::v8_util::{
    as_arr, prop_arr, prop_obj, prop_str_lossy, prop_u32, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};

crate::webidl::core::v8_util::ext_refs!(pub(crate) EXTERNAL_REFS => cb_rule_method, cb_kf_length_get);

// ============================================================================
// 1. Pure-Rust CSSStyleDeclaration value canonicalizers (moved from css_decl_d1h)
// ============================================================================

pub(crate) fn format_css_color_read_value(name: &str, value: &str) -> String {
    if value.is_empty() || (name != "color" && !name.ends_with("-color")) {
        return value.to_string();
    }
    let bytes = value.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 8);
    let mut i = 0;
    while i < len {
        let rem = &value[i..];
        let prefix_len = if rem
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("rgba("))
        {
            Some(5)
        } else if rem.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("rgb(")) {
            Some(4)
        } else {
            None
        };
        if let Some(plen) = prefix_len
            && let Some(close_rel) = rem[plen..].find(')')
        {
            let inner = &rem[plen..plen + close_rel];
            if inner.contains(',') {
                out.push_str(&rem[..plen]);
                let mut first = true;
                for part in inner.split(',') {
                    if !first {
                        out.push_str(", ");
                    }
                    first = false;
                    out.push_str(part.trim());
                }
                out.push(')');
                i += plen + close_rel + 1;
                continue;
            }
        }
        let ch = rem.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(crate) fn split_css_important(raw: &str) -> (&str, bool) {
    let trimmed = raw.trim();
    if trimmed.len() < 10 {
        return (trimmed, false);
    }
    let tail_start = trimmed.len() - 9;
    if !trimmed.is_char_boundary(tail_start)
        || !trimmed[tail_start..].eq_ignore_ascii_case("important")
    {
        return (trimmed, false);
    }
    let before_kw = trimmed[..tail_start].trim_end_matches(|c: char| c.is_ascii_whitespace());
    if let Some(val) = before_kw.strip_suffix('!') {
        (
            val.trim_end_matches(|c: char| c.is_ascii_whitespace()),
            true,
        )
    } else {
        (trimmed, false)
    }
}

pub(crate) fn is_css_wide_keyword(s: &str) -> bool {
    s.eq_ignore_ascii_case("inherit")
        || s.eq_ignore_ascii_case("initial")
        || s.eq_ignore_ascii_case("unset")
        || s.eq_ignore_ascii_case("revert")
        || s.eq_ignore_ascii_case("revert-layer")
}

pub(crate) fn contains_var_ci(s: &str) -> bool {
    s.as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"var("))
}

fn is_css_value_function(s: &str) -> bool {
    let Some(open) = s.find('(') else {
        return false;
    };
    if open == 0 || !s.ends_with(')') {
        return false;
    }
    let name = &s[..open];
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return false;
    }
    let mut depth = 0i32;
    for b in s[open..].bytes() {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

pub(crate) fn parse_css_number(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    if bytes[i] == b'+' || bytes[i] == b'-' {
        i += 1;
    }
    let mut saw_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        saw_digit = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            saw_digit = true;
            i += 1;
        }
        if i == frac_start {
            return None;
        }
    }
    if !saw_digit {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }
    if i != bytes.len() {
        return None;
    }
    let n = s.parse::<f64>().ok()?;
    n.is_finite().then_some(n)
}

fn format_css_number(n: f64) -> String {
    let norm = if n == 0.0 { 0.0 } else { n };
    norm.to_string()
}

fn parse_css_integer(s: &str) -> Option<i32> {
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

fn has_top_level_colon(s: &str) -> bool {
    let mut quote: u8 = 0;
    let mut paren: i32 = 0;
    let mut esc = false;
    for b in s.bytes() {
        if esc {
            esc = false;
            continue;
        }
        if b == b'\\' {
            esc = true;
            continue;
        }
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = b,
            b'(' => paren += 1,
            b')' => paren = (paren - 1).max(0),
            b':' if paren == 0 => return true,
            _ => {}
        }
    }
    false
}

#[inline]
fn match_css_wide_kw_static(s: &str) -> Option<&'static str> {
    ["initial", "inherit", "unset", "revert", "revert-layer"]
        .into_iter()
        .find(|&kw| s.eq_ignore_ascii_case(kw))
}

#[inline]
fn match_overflow_kw_static(s: &str) -> Option<&'static str> {
    ["visible", "hidden", "clip", "scroll", "auto"]
        .into_iter()
        .find(|&kw| s.eq_ignore_ascii_case(kw))
}

fn is_valid_css_length_or_pct_tok(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    if is_css_value_function(&low) {
        return true;
    }
    if let Some(num) = low.strip_suffix('%') {
        return parse_css_number(num).is_some();
    }
    for unit in [
        "px", "em", "rem", "vh", "vw", "vmin", "vmax", "svh", "lvh", "dvh", "svw", "lvw", "dvw",
        "ch", "ex", "cm", "mm", "in", "pt", "pc", "q",
    ] {
        if let Some(num) = low.strip_suffix(unit) {
            return parse_css_number(num).is_some();
        }
    }
    parse_css_number(&low) == Some(0.0)
}

pub(crate) fn canonicalize_overflow_shorthand(
    trimmed: &str,
) -> Option<(&'static str, &'static str)> {
    if let Some(kw) = match_css_wide_kw_static(trimmed) {
        return Some((kw, kw));
    }
    let mut it = trimmed.split_whitespace();
    let a = match_overflow_kw_static(it.next()?)?;
    match (it.next(), it.next()) {
        (None, _) => Some((a, a)),
        (Some(b_raw), None) => Some((a, match_overflow_kw_static(b_raw)?)),
        _ => None,
    }
}

pub(crate) fn canonicalize_flex_shorthand(trimmed: &str) -> Option<(String, String, String)> {
    if let Some(kw) = match_css_wide_kw_static(trimmed) {
        return Some((kw.into(), kw.into(), kw.into()));
    }
    if trimmed.eq_ignore_ascii_case("none") {
        return Some(("0".into(), "0".into(), "auto".into()));
    }
    if trimmed.eq_ignore_ascii_case("auto") {
        return Some(("1".into(), "1".into(), "auto".into()));
    }
    let mut it = trimmed.split_whitespace();
    let mut toks = [""; 3];
    let mut n = 0usize;
    for t in &mut it {
        if n == 3 {
            return None;
        }
        toks[n] = t;
        n += 1;
    }
    let is_basis = |t: &str| {
        t.eq_ignore_ascii_case("auto")
            || t.eq_ignore_ascii_case("content")
            || t.eq_ignore_ascii_case("min-content")
            || t.eq_ignore_ascii_case("max-content")
            || t.eq_ignore_ascii_case("fit-content")
            || is_valid_css_length_or_pct_tok(t)
    };
    let fmt_basis = |t: &str| -> String {
        if t == "0" {
            "0px".into()
        } else {
            t.to_ascii_lowercase()
        }
    };
    match &toks[..n] {
        [a] => {
            if let Some(g) = parse_css_number(a).filter(|&n| n >= 0.0) {
                Some((format_css_number(g), "1".into(), "0px".into()))
            } else if is_basis(a) {
                Some(("1".into(), "1".into(), fmt_basis(a)))
            } else {
                None
            }
        }
        [a, b] => {
            if let Some(g) = parse_css_number(a).filter(|&n| n >= 0.0) {
                if let Some(s) = parse_css_number(b).filter(|&n| n >= 0.0) {
                    Some((format_css_number(g), format_css_number(s), "0px".into()))
                } else if is_basis(b) {
                    Some((format_css_number(g), "1".into(), fmt_basis(b)))
                } else {
                    None
                }
            } else if is_basis(a) {
                let g = parse_css_number(b).filter(|&n| n >= 0.0)?;
                Some((format_css_number(g), "1".into(), fmt_basis(a)))
            } else {
                None
            }
        }
        [a, b, c] => {
            if let (Some(g), Some(s)) = (
                parse_css_number(a).filter(|&n| n >= 0.0),
                parse_css_number(b).filter(|&n| n >= 0.0),
            ) && is_basis(c)
            {
                return Some((format_css_number(g), format_css_number(s), fmt_basis(c)));
            }
            if is_basis(a)
                && let (Some(g), Some(s)) = (
                    parse_css_number(b).filter(|&n| n >= 0.0),
                    parse_css_number(c).filter(|&n| n >= 0.0),
                )
            {
                return Some((format_css_number(g), format_css_number(s), fmt_basis(a)));
            }
            None
        }
        _ => None,
    }
}

fn canonicalize_bg_repeat(trimmed: &str) -> Option<String> {
    if is_css_wide_keyword(trimmed) {
        return Some(trimmed.to_ascii_lowercase());
    }
    if contains_var_ci(trimmed) {
        return Some(trimmed.to_string());
    }
    let mut layers = Vec::new();
    for layer in trimmed.split(',') {
        let toks: Vec<String> = layer
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();
        let is_single_axis = |s: &str| matches!(s, "repeat" | "no-repeat" | "space" | "round");
        let canon = match toks.as_slice() {
            [a] if matches!(
                a.as_str(),
                "repeat" | "no-repeat" | "repeat-x" | "repeat-y" | "space" | "round"
            ) =>
            {
                a.clone()
            }
            [x, y] if is_single_axis(x) && is_single_axis(y) => {
                if x == "repeat" && y == "no-repeat" {
                    "repeat-x".to_string()
                } else if x == "no-repeat" && y == "repeat" {
                    "repeat-y".to_string()
                } else if x == y {
                    x.clone()
                } else {
                    format!("{x} {y}")
                }
            }
            _ => return None,
        };
        layers.push(canon);
    }
    (!layers.is_empty()).then(|| layers.join(", "))
}

pub(crate) fn split_bg_position_xy(trimmed: &str) -> Option<(String, String)> {
    if is_css_wide_keyword(trimmed) {
        let kw = trimmed.to_ascii_lowercase();
        return Some((kw.clone(), kw));
    }
    if contains_var_ci(trimmed) {
        return None;
    }
    let is_x_kw = |s: &str| matches!(s, "left" | "right");
    let is_y_kw = |s: &str| matches!(s, "top" | "bottom");
    let is_len = |s: &str| is_valid_css_length_or_pct_tok(s);
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for layer in trimmed.split(',') {
        let toks: Vec<String> = layer
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();
        let (x, y) = match toks.as_slice() {
            [a] => {
                if is_x_kw(a) || is_len(a) {
                    (a.clone(), "center".to_string())
                } else if is_y_kw(a) {
                    ("center".to_string(), a.clone())
                } else if a == "center" {
                    ("center".to_string(), "center".to_string())
                } else {
                    return None;
                }
            }
            [a, b] => {
                if (is_x_kw(a) || a == "center" || is_len(a))
                    && (is_y_kw(b) || b == "center" || is_len(b))
                {
                    (a.clone(), b.clone())
                } else if (is_y_kw(a) && (is_x_kw(b) || b == "center"))
                    || (a == "center" && is_x_kw(b))
                {
                    (b.clone(), a.clone())
                } else {
                    return None;
                }
            }
            [a, b, c] => {
                if is_x_kw(a) && is_len(b) && (is_y_kw(c) || c == "center") {
                    (format!("{a} {b}"), c.clone())
                } else if is_y_kw(a) && is_len(b) && (is_x_kw(c) || c == "center") {
                    (c.clone(), format!("{a} {b}"))
                } else if (is_x_kw(a) || a == "center") && is_y_kw(b) && is_len(c) {
                    (a.clone(), format!("{b} {c}"))
                } else if (is_y_kw(a) || a == "center") && is_x_kw(b) && is_len(c) {
                    (format!("{b} {c}"), a.clone())
                } else {
                    return None;
                }
            }
            [a, b, c, d] => {
                if is_x_kw(a) && is_len(b) && is_y_kw(c) && is_len(d) {
                    (format!("{a} {b}"), format!("{c} {d}"))
                } else if is_y_kw(a) && is_len(b) && is_x_kw(c) && is_len(d) {
                    (format!("{c} {d}"), format!("{a} {b}"))
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        xs.push(super::css_decl::serialize::canonicalize_css_numeric_tokens(
            &x,
        ));
        ys.push(super::css_decl::serialize::canonicalize_css_numeric_tokens(
            &y,
        ));
    }
    (!xs.is_empty()).then(|| (xs.join(", "), ys.join(", ")))
}

fn canonicalize_bg_position(trimmed: &str) -> Option<String> {
    if is_css_wide_keyword(trimmed) {
        return Some(trimmed.to_ascii_lowercase());
    }
    if contains_var_ci(trimmed) {
        return Some(trimmed.to_string());
    }
    let (xs, ys) = split_bg_position_xy(trimmed)?;
    let layers: Vec<String> = xs
        .split(',')
        .zip(ys.split(','))
        .map(|(x, y)| {
            format!(
                "{} {}",
                super::css_decl::serialize::canonicalize_css_numeric_tokens(x.trim()),
                super::css_decl::serialize::canonicalize_css_numeric_tokens(y.trim())
            )
        })
        .collect();
    Some(layers.join(", "))
}

pub(crate) fn canonicalize_css_decl_value(prop: &str, raw: &str) -> Option<String> {
    if prop.starts_with("--") {
        if raw.is_empty() {
            return None;
        }
        let t = raw.trim();
        return Some(if t.is_empty() {
            " ".to_string()
        } else {
            t.to_string()
        });
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || has_top_level_colon(trimmed) {
        return None;
    }
    if contains_var_ci(trimmed) && !super::css_decl::helpers::is_valid_var_syntax(trimmed) {
        return None;
    }
    match prop {
        "font-family" => {
            if is_css_wide_keyword(trimmed) {
                Some(trimmed.to_ascii_lowercase())
            } else {
                super::css_dom::canon_font_family(trimmed)
            }
        }
        "all" => {
            if is_css_wide_keyword(trimmed) {
                Some(trimmed.to_ascii_lowercase())
            } else if contains_var_ci(trimmed) {
                Some(trimmed.to_string())
            } else {
                None
            }
        }
        "overflow-x" | "overflow-y" => {
            if is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if contains_var_ci(trimmed) {
                return Some(trimmed.to_string());
            }
            match_overflow_kw_static(trimmed).map(str::to_string)
        }
        "background-repeat" => canonicalize_bg_repeat(trimmed),
        "background-position" => canonicalize_bg_position(trimmed),
        "color"
        | "background-color"
        | "border-top-color"
        | "border-right-color"
        | "border-bottom-color"
        | "border-left-color"
        | "text-decoration-color"
        | "caret-color"
        | "accent-color"
        | "column-rule-color" => super::css_decl::helpers::canonicalize_specified_color(trimmed),
        "outline-color" => {
            if trimmed.eq_ignore_ascii_case("auto") || trimmed.eq_ignore_ascii_case("invert") {
                Some(trimmed.to_ascii_lowercase())
            } else {
                super::css_decl::helpers::canonicalize_specified_color(trimmed)
            }
        }
        "font" => Some(super::css_decl::helpers::canonicalize_font_shorthand(
            trimmed,
        )),
        "src" | "background-image" | "list-style-image" => {
            if is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if contains_var_ci(trimmed) {
                return Some(trimmed.to_string());
            }
            let with_urls = super::css_decl::helpers::canonicalize_url_tokens(trimmed);
            Some(super::css_decl::helpers::canonicalize_math_fn_commas(
                &with_urls,
            ))
        }
        "content" => Some(super::css_decl::serialize::canonicalize_content_value(
            trimmed,
        )),
        "flex-basis" => {
            if is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if contains_var_ci(trimmed) {
                return Some(trimmed.to_string());
            }
            let low = trimmed.to_ascii_lowercase();
            if low == "0" {
                Some("0px".to_string())
            } else {
                Some(super::css_decl::helpers::canonicalize_math_fn_commas(
                    trimmed,
                ))
            }
        }
        "display" => {
            if is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if contains_var_ci(trimmed) {
                return Some(trimmed.to_string());
            }
            let low = trimmed.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "block"
                    | "inline"
                    | "inline-block"
                    | "flex"
                    | "inline-flex"
                    | "grid"
                    | "inline-grid"
                    | "none"
                    | "contents"
                    | "flow-root"
                    | "list-item"
                    | "table"
                    | "inline-table"
                    | "table-row"
                    | "table-cell"
                    | "table-row-group"
                    | "table-header-group"
                    | "table-footer-group"
                    | "table-column"
                    | "table-column-group"
                    | "table-caption"
                    | "ruby"
                    | "ruby-base"
                    | "ruby-text"
                    | "-webkit-box"
                    | "-webkit-inline-box"
            )
            .then_some(low)
        }
        "position" => {
            if is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if contains_var_ci(trimmed) {
                return Some(trimmed.to_string());
            }
            let low = trimmed.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "static" | "relative" | "absolute" | "fixed" | "sticky"
            )
            .then_some(low)
        }
        "visibility" => {
            if is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if contains_var_ci(trimmed) {
                return Some(trimmed.to_string());
            }
            let low = trimmed.to_ascii_lowercase();
            matches!(low.as_str(), "visible" | "hidden" | "collapse").then_some(low)
        }
        "opacity"
        | "fill-opacity"
        | "stroke-opacity"
        | "flood-opacity"
        | "stop-opacity"
        | "shape-image-threshold" => {
            if is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if is_css_value_function(trimmed) {
                return Some(trimmed.to_string());
            }
            if let Some(pct) = trimmed.strip_suffix('%') {
                let n = parse_css_number(pct)?;
                return Some(format!("{}%", format_css_number(n)));
            }
            let n = parse_css_number(trimmed)?;
            Some(format_css_number(n))
        }
        "flex-grow" | "flex-shrink" => {
            if is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if is_css_value_function(trimmed) {
                return Some(trimmed.to_string());
            }
            let n = parse_css_number(trimmed)?;
            (n >= 0.0).then(|| format_css_number(n))
        }
        "z-index" => {
            if trimmed.eq_ignore_ascii_case("auto") || is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if is_css_value_function(trimmed) {
                return Some(trimmed.to_string());
            }
            let n = parse_css_integer(trimmed)?;
            Some(n.to_string())
        }
        "scroll-behavior" => {
            if is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if contains_var_ci(trimmed) {
                return Some(trimmed.to_string());
            }
            let low = trimmed.to_ascii_lowercase();
            matches!(low.as_str(), "auto" | "smooth").then_some(low)
        }
        "order" => {
            if is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if is_css_value_function(trimmed) {
                return Some(trimmed.to_string());
            }
            let n = parse_css_integer(trimmed)?;
            Some(n.to_string())
        }
        "page-orientation" | "size" => {
            super::css_decl::serialize::validate_page_descriptor_value(prop, trimmed)
        }
        _ => {
            let norm = super::css_decl::serialize::canonicalize_css_numeric_tokens(trimmed);
            Some(super::css_decl::helpers::canonicalize_math_fn_commas(&norm))
        }
    }
}

/// Constituent longhands for expanded box/gap shorthands.
pub(crate) fn shorthand_longhands(prop: &str) -> Option<&'static [&'static str]> {
    match prop {
        "overflow" => Some(&["overflow-x", "overflow-y"]),
        "flex" => Some(&["flex-grow", "flex-shrink", "flex-basis"]),
        "padding" => Some(&[
            "padding-top",
            "padding-right",
            "padding-bottom",
            "padding-left",
        ]),
        "padding-inline" => Some(&["padding-inline-start", "padding-inline-end"]),
        "padding-block" => Some(&["padding-block-start", "padding-block-end"]),
        "margin" => Some(&["margin-top", "margin-right", "margin-bottom", "margin-left"]),
        "margin-inline" => Some(&["margin-inline-start", "margin-inline-end"]),
        "margin-block" => Some(&["margin-block-start", "margin-block-end"]),
        "inset" => Some(&["top", "right", "bottom", "left"]),
        "inset-inline" => Some(&["inset-inline-start", "inset-inline-end"]),
        "inset-block" => Some(&["inset-block-start", "inset-block-end"]),
        "gap" => Some(&["row-gap", "column-gap"]),
        "border-width" => Some(&[
            "border-top-width",
            "border-right-width",
            "border-bottom-width",
            "border-left-width",
        ]),
        "border-style" => Some(&[
            "border-top-style",
            "border-right-style",
            "border-bottom-style",
            "border-left-style",
        ]),
        "border-color" => Some(&[
            "border-top-color",
            "border-right-color",
            "border-bottom-color",
            "border-left-color",
        ]),
        "border" => Some(&[
            "border-top-width",
            "border-top-style",
            "border-top-color",
            "border-right-width",
            "border-right-style",
            "border-right-color",
            "border-bottom-width",
            "border-bottom-style",
            "border-bottom-color",
            "border-left-width",
            "border-left-style",
            "border-left-color",
            "border-image",
        ]),
        "border-top" => Some(&["border-top-width", "border-top-style", "border-top-color"]),
        "border-right" => Some(&[
            "border-right-width",
            "border-right-style",
            "border-right-color",
        ]),
        "border-bottom" => Some(&[
            "border-bottom-width",
            "border-bottom-style",
            "border-bottom-color",
        ]),
        "border-left" => Some(&[
            "border-left-width",
            "border-left-style",
            "border-left-color",
        ]),
        "outline" => Some(&["outline-width", "outline-style", "outline-color"]),
        "list-style" => Some(&["list-style-position", "list-style-image", "list-style-type"]),
        "background-position" => Some(&["background-position-x", "background-position-y"]),
        _ => None,
    }
}

fn split_ws_respecting_parens(raw: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    for ch in raw.chars() {
        if ch == '(' || ch == '[' {
            depth += 1;
            cur.push(ch);
        } else if ch == ')' || ch == ']' {
            depth -= 1;
            if depth < 0 {
                return None;
            }
            cur.push(ch);
        } else if depth == 0 && ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if depth != 0 {
        return None;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Some(out)
}

fn is_valid_length_or_pct_tok(
    tok: &str,
    allow_neg: bool,
    allow_auto: bool,
    allow_bw_kw: bool,
) -> bool {
    let low = tok.to_ascii_lowercase();
    if allow_auto && low == "auto" {
        return true;
    }
    if allow_bw_kw && matches!(low.as_str(), "thin" | "medium" | "thick") {
        return true;
    }
    if is_css_value_function(tok) {
        return true;
    }
    if let Ok(n) = tok.parse::<f64>() {
        return n == 0.0;
    }
    let bytes = tok.as_bytes();
    let mut i = 0;
    if bytes.first().is_some_and(|&b| b == b'+' || b == b'-') {
        i = 1;
    }
    let num_start = 0;
    let mut has_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
    }
    if !has_digit {
        return false;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_start {
            i = j;
        }
    }
    let Ok(num) = tok[num_start..i].parse::<f64>() else {
        return false;
    };
    if !allow_neg && num < 0.0 {
        return false;
    }
    let unit = tok[i..].to_ascii_lowercase();
    matches!(
        unit.as_str(),
        "px" | "em"
            | "rem"
            | "%"
            | "vh"
            | "vw"
            | "vi"
            | "vb"
            | "vmin"
            | "vmax"
            | "svh"
            | "lvh"
            | "dvh"
            | "svw"
            | "lvw"
            | "dvw"
            | "ch"
            | "ex"
            | "q"
            | "mm"
            | "cm"
            | "in"
            | "pt"
            | "pc"
            | "lh"
            | "rlh"
    )
}

#[rustfmt::skip]
fn is_valid_border_style_tok(tok: &str) -> bool {
    matches!(
        tok.to_ascii_lowercase().as_str(),
        "none" | "hidden" | "dotted" | "dashed" | "solid" | "double" | "groove" | "ridge"
        | "inset" | "outset"
    )
}

/// Expand `padding`, `margin`, `inset`, `gap`, `border-width`, `border-style`,
/// `border-color` into `(longhand, value)` pairs. Returns `Some(None)` if `prop`
/// is one of those shorthands and `raw_val` is INVALID; `None` if `prop` is not
/// handled here.
pub(crate) fn expand_box_shorthand(
    prop: &str,
    raw_val: &str,
) -> Option<Option<Vec<(&'static str, String)>>> {
    let longhands = match prop {
        "padding" | "padding-inline" | "padding-block" | "margin" | "margin-inline"
        | "margin-block" | "inset" | "inset-inline" | "inset-block" | "gap" | "border-width"
        | "border-style" | "border-color" => shorthand_longhands(prop)?,
        _ => return None,
    };
    let trimmed = raw_val.trim();
    if trimmed.is_empty() {
        return Some(None);
    }
    if is_css_wide_keyword(trimmed) {
        let low = trimmed.to_ascii_lowercase();
        return Some(Some(
            longhands.iter().map(|&lh| (lh, low.clone())).collect(),
        ));
    }
    let Some(toks) = split_ws_respecting_parens(trimmed) else {
        return Some(None);
    };
    if toks.is_empty() || toks.len() > longhands.len() {
        return Some(None);
    }
    let valid_tok = |t: &str| -> bool {
        match prop {
            "padding" | "padding-inline" | "padding-block" => {
                is_valid_length_or_pct_tok(t, false, false, false)
            }
            "margin" | "margin-inline" | "margin-block" | "inset" | "inset-inline"
            | "inset-block" => is_valid_length_or_pct_tok(t, true, true, false),
            "gap" => {
                t.eq_ignore_ascii_case("normal")
                    || is_valid_length_or_pct_tok(t, false, false, false)
            }
            "border-width" => is_valid_length_or_pct_tok(t, false, false, true),
            "border-style" => is_valid_border_style_tok(t),
            "border-color" => super::css_decl::helpers::canonicalize_specified_color(t).is_some(),
            _ => false,
        }
    };
    if !toks.iter().all(|t| valid_tok(t)) {
        return Some(None);
    }
    let norm_tok = |t: &str| -> String {
        if t.parse::<f64>().ok() == Some(0.0) && !t.contains('(') {
            "0px".to_string()
        } else if prop == "border-style" {
            t.to_ascii_lowercase()
        } else if prop == "border-color" {
            super::css_decl::helpers::canonicalize_specified_color(t)
                .unwrap_or_else(|| t.to_string())
        } else {
            let norm = super::css_decl::serialize::canonicalize_css_numeric_tokens(t);
            super::css_decl::helpers::canonicalize_math_fn_commas(&norm)
        }
    };
    if longhands.len() == 2 {
        let a = norm_tok(&toks[0]);
        let b = norm_tok(toks.get(1).unwrap_or(&toks[0]));
        return Some(Some(vec![(longhands[0], a), (longhands[1], b)]));
    }
    let t = norm_tok(&toks[0]);
    let r = norm_tok(toks.get(1).unwrap_or(&toks[0]));
    let b = norm_tok(toks.get(2).unwrap_or(&toks[0]));
    let l = norm_tok(toks.get(3).or_else(|| toks.get(1)).unwrap_or(&toks[0]));
    Some(Some(vec![
        (longhands[0], t),
        (longhands[1], r),
        (longhands[2], b),
        (longhands[3], l),
    ]))
}

pub(crate) fn reconstruct_box_shorthand(vals: &[&str]) -> String {
    if vals.len() == 2 {
        if vals[0] == vals[1] {
            vals[0].to_string()
        } else {
            format!("{} {}", vals[0], vals[1])
        }
    } else if vals.len() == 4 {
        let (t, r, b, l) = (vals[0], vals[1], vals[2], vals[3]);
        if t == r && r == b && b == l {
            t.to_string()
        } else if t == b && r == l {
            format!("{t} {r}")
        } else if r == l {
            format!("{t} {r} {b}")
        } else {
            format!("{t} {r} {b} {l}")
        }
    } else {
        vals.join(" ")
    }
}

// ============================================================================
// 2. CSSKeyframesRule / CSSKeyframeRule / CSSGroupingRule / @import layerName
// ============================================================================

/// Validate and normalize CSSKeyframes `keyText` (CSS Animations Level 1):
/// comma-separated `from` / `to` / `<percentage>` in `0%..=100%`.
pub(crate) fn validate_and_norm_key_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for seg in trimmed.split(',') {
        let s = seg.trim();
        if s.is_empty() {
            return None;
        }
        if s.eq_ignore_ascii_case("from") {
            parts.push("0%".to_string());
        } else if s.eq_ignore_ascii_case("to") {
            parts.push("100%".to_string());
        } else {
            let num_s = s.strip_suffix('%')?;
            if num_s.bytes().any(|b| b.is_ascii_whitespace()) {
                return None;
            }
            let n = parse_css_number(num_s)?;
            if !(0.0..=100.0).contains(&n) {
                return None;
            }
            parts.push(format!("{}%", format_css_number(n)));
        }
    }
    (!parts.is_empty()).then(|| super::css_rules_parse::norm_key_text(&parts.join(", ")))
}

/// Strictly parse `@import` `layerName`: skips leading `<url>`/`<string>`,
/// only matches top-level `layer` or `layer(<name>)` BEFORE `supports(...)`
/// (prevents false-positive `layerName` on `@import url(...) supports(layer(...))`).
pub(crate) fn parse_import_layer_name_strict(rest: &str) -> Option<String> {
    let s = rest.trim_start();
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let after_url = if bytes[0] == b'"' || bytes[0] == b'\'' {
        let q = bytes[0];
        let mut i = 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == q {
                i += 1;
                break;
            }
            i += 1;
        }
        &s[i..]
    } else if s.len() >= 4 && s.as_bytes()[..4].eq_ignore_ascii_case(b"url(") {
        let mut depth = 1i32;
        let mut q: Option<u8> = None;
        let mut i = 4;
        while i < bytes.len() && depth > 0 {
            let b = bytes[i];
            if let Some(qc) = q {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == qc {
                    q = None;
                }
            } else {
                match b {
                    b'"' | b'\'' => q = Some(b),
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
            }
            i += 1;
        }
        &s[i..]
    } else {
        return None;
    };

    let rem = after_url.trim_start();
    if rem.len() < 5 || !rem.as_bytes()[..5].eq_ignore_ascii_case(b"layer") {
        return None;
    }
    let after_kw = &rem[5..];
    if let Some(in_paren) = after_kw.strip_prefix('(') {
        let mut depth = 1i32;
        let mut end = None;
        for (idx, b) in in_paren.bytes().enumerate() {
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(idx);
                        break;
                    }
                }
                _ => {}
            }
        }
        let inner = in_paren[..end?].trim();
        if inner.is_empty() {
            return None;
        }
        super::css_rules_parse::parse_import_layer_name(&rem[..6 + end? + 1])
    } else if after_kw.is_empty() || after_kw.as_bytes()[0].is_ascii_whitespace() {
        Some(String::new())
    } else {
        None
    }
}

/// Validate & normalize a CSS selector directly via `diting_dom::selector`.
pub(crate) fn validate_and_norm_selector_via_op(
    _scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    raw: &str,
) -> Option<String> {
    diting_dom::selector::parse_and_serialize_cssom_selector(raw).filter(|s| !s.is_empty())
}

/// Sync indexed properties `0..kids.length()` on a `CSSKeyframesRule` instance
/// so `keyframesRule[i]` works as a live indexed getter.
pub(crate) fn sync_keyframes_indices(
    scope: &mut v8::PinScope<'_, '_>,
    kf_rule: Local<'_, v8::Object>,
    kids: Local<'_, v8::Array>,
) {
    let new_len = kids.length();
    let old_len = prop_u32(scope, kf_rule, "_kfSyncedLen").unwrap_or(0);
    for i in 0..new_len {
        if let Some(el) = kids.get_index(scope, i) {
            let _ = kf_rule.set_index(scope, i, el);
        }
    }
    for j in new_len..old_len {
        let _ = kf_rule.delete_index(scope, j);
    }
    let lv = v8::Integer::new_from_unsigned(scope, new_len);
    let lk = v8_str(scope, "_kfSyncedLen");
    let _ = kf_rule.define_own_property(
        scope,
        lk.into(),
        lv.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
}

pub(crate) fn build_keyframe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    item: &CssItem,
    parent: Local<'s, v8::Value>,
    sheet: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let norm_kt = validate_and_norm_key_text(&item.head)?;
    let data = v8::Object::new(scope);
    let kv = v8_str(scope, "keyframe");
    let kt = v8_str(scope, &norm_kt);
    let decl_str = scan_css(&item.body)
        .into_iter()
        .filter(|y| !y.block)
        .map(|y| y.head)
        .collect::<Vec<_>>()
        .join("; ");
    set_prop(scope, data, "kind", kv.into());
    set_prop(scope, data, "keyText", kt.into());
    set_prop(scope, data, "parent", parent);
    set_prop(scope, data, "sheet", sheet);
    let r = mk_rule(scope, global, slot, "CSSKeyframeRule", data)?;
    if let Some(st) = make_decl(scope, global, &decl_str, r) {
        set_prop(scope, data, "style", st.into());
    }
    Some(r)
}

fn has_single_clean_block(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut depth = 0i32;
    let mut saw_open = false;
    let mut close_pos = None;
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
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'{' => {
                if close_pos.is_some() {
                    return false;
                }
                saw_open = true;
                depth += 1;
            }
            b'}' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
                if depth == 0 && saw_open {
                    close_pos = Some(i);
                }
            }
            _ => {
                if close_pos.is_some() && !b.is_ascii_whitespace() {
                    return false;
                }
            }
        }
        i += 1;
    }
    saw_open && depth == 0 && close_pos.is_some()
}

fn owner_ctor_name(scope: &mut v8::PinScope<'_, '_>, owner: Local<v8::Object>) -> String {
    prop_obj(scope, owner, "constructor")
        .and_then(|c| get_prop(scope, c, "name"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "CSSGroupingRule".to_string())
}

webidl_cb!(pub(crate) fn cb_kf_length_get(scope, args, mut rv) {
    let slot = unpack_slot(args.data().int32_value(scope).unwrap_or(0));
    let global = scope.get_current_context().global(scope);
    let len = get_rec(scope, global, slot, args.this().into())
        .and_then(|d| get_prop(scope, d, "children"))
        .and_then(as_arr)
        .map(|a| a.length())
        .unwrap_or(0);
    rv.set_uint32(len);
});

// Rule methods:
// 0: Grouping/Style insertRule(text, index)
// 1: Grouping/Style deleteRule(index)
// 2: Keyframes appendRule(text)
// 3: Keyframes deleteRule(sel)
// 4: Keyframes findRule(sel)
webidl_cb!(pub(crate) fn cb_rule_method(scope, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);
    let owner = args.this();
    let d = get_rec(scope, global, slot, owner.into())?;
    let kids = prop_arr(scope, d, "children")?;

    match op {
        0 => {
            if args.length() < 1 {
                let cname = owner_ctor_name(scope, owner);
                throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute 'insertRule' on '{cname}': 1 argument required, but only 0 present."
                    ),
                );
                return None;
            }
            let text_js = args.get(0).to_string(scope)?;
            let idx = if args.get(1).is_undefined() {
                0u32
            } else {

                args.get(1).uint32_value(scope)?
            };
            let len = kids.length();
            if idx > len {
                let cname = owner_ctor_name(scope, owner);
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'insertRule' on '{cname}': The index provided ({idx}) is larger than the maximum index ({len})."
                    ),
                    "IndexSizeError",
                );
                return None;
            }
            let text = text_js.to_rust_string_lossy(scope);
            let items = scan_css(&text);
            if items.len() != 1 {
                let cname = owner_ctor_name(scope, owner);
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'insertRule' on '{cname}': Failed to parse the rule '{text}'."
                    ),
                    "SyntaxError",
                );
                return None;
            }
            let sheet = get_prop(scope, d, "sheet").unwrap_or_else(|| v8::null(scope).into());
            let Some(r) = build_rule(scope, global, slot, &items[0], owner.into(), sheet) else {
                let cname = owner_ctor_name(scope, owner);
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'insertRule' on '{cname}': Failed to parse the rule '{text}'."
                    ),
                    "SyntaxError",
                );
                return None;
            };
            // CSSOM §6.4.1: `@import` and `@namespace` cannot be inserted into a CSSGroupingRule.
            let new_kind = get_rec(scope, global, slot, r.into())
                .and_then(|rd| get_prop(scope, rd, "kind"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if new_kind == "import" || new_kind == "namespace" {
                let cname = owner_ctor_name(scope, owner);
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'insertRule' on '{cname}': Failed to insert the rule."
                    ),
                    "HierarchyRequestError",
                );
                return None;
            }
            let iv = v8::Integer::new_from_unsigned(scope, idx);
            let zv = v8::Integer::new(scope, 0);
            let _ = call_method(
                scope,
                kids.into(),
                "splice",
                &[iv.into(), zv.into(), r.into()],
            );
            sync_rule_list_wrapper(scope, global, slot, kids);
            notify_sheet_changed(scope, d);
            rv.set(iv.into());
        }
        1 => {
            if args.length() < 1 {
                let cname = owner_ctor_name(scope, owner);
                throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute 'deleteRule' on '{cname}': 1 argument required, but only 0 present."
                    ),
                );
                return None;
            }
            let idx = args.get(0).uint32_value(scope)?;
            let len = kids.length();
            if idx >= len {
                let cname = owner_ctor_name(scope, owner);
                let raw_idx = args.get(0).to_rust_string_lossy(scope);
                let max = len as i64 - 1;
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'deleteRule' on '{cname}': The index provided ({raw_idx}) is larger than the maximum index ({max})."
                    ),
                    "IndexSizeError",
                );
                return None;
            }
            let removed = kids.get_index(scope, idx);
            let iv = v8::Integer::new_from_unsigned(scope, idx);
            let one = v8::Integer::new(scope, 1);
            let _ = call_method(scope, kids.into(), "splice", &[iv.into(), one.into()]);
            if let Some(r) = removed {
                detach_rule_tree(scope, global, slot, r, 0);
            }
            sync_rule_list_wrapper(scope, global, slot, kids);
            notify_sheet_changed(scope, d);
        }
        2 => {
            let text = args.get(0).to_rust_string_lossy(scope);
            if !has_single_clean_block(&text) {
                return None;
            }
            let items = scan_css(&text);
            if items.len() != 1 || !items[0].block {
                return None;
            }
            let sheet = get_prop(scope, d, "sheet").unwrap_or_else(|| v8::null(scope).into());
            if let Some(k) = build_keyframe(scope, global, slot, &items[0], owner.into(), sheet) {
                let len = kids.length();
                kids.set_index(scope, len, k.into());
                sync_rule_list_wrapper(scope, global, slot, kids);
                sync_keyframes_indices(scope, owner, kids);
                notify_sheet_changed(scope, d);
            }
        }
        3 | 4 => {
            let Some(sel) = validate_and_norm_key_text(&args.get(0).to_rust_string_lossy(scope))
            else {
                if op == 4 {
                    rv.set_null();
                }
                return None;
            };
            // CSS Animations Level 1: `findRule` and `deleteRule` resolve the
            // LAST matching keyframe rule (reverse scan).
            let mut found: Option<(u32, Local<v8::Value>)> = None;
            for i in (0..kids.length()).rev() {
                let Some(k) = kids.get_index(scope, i) else {
                    continue;
                };
                if let Some(kd) = get_rec(scope, global, slot, k)
                    && prop_str_lossy(scope, kd, "keyText") == Some(sel.clone()) {
                        found = Some((i, k));
                        break;
                    }
            }
            if op == 3 {
                if let Some((i, removed)) = found {
                    let iv = v8::Integer::new_from_unsigned(scope, i);
                    let one = v8::Integer::new(scope, 1);
                    let _ = call_method(scope, kids.into(), "splice", &[iv.into(), one.into()]);
                    detach_rule_tree(scope, global, slot, removed, 0);
                    sync_rule_list_wrapper(scope, global, slot, kids);
                    sync_keyframes_indices(scope, owner, kids);
                    notify_sheet_changed(scope, d);
                }
            } else if let Some((_, k)) = found {
                rv.set(k);
            } else {
                rv.set_null();
            }
        }
        _ => {}
    }
});
