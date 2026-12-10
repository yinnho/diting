//! Phase D1q: Pure-Rust CSS color, keyword, and shorthand normalizers for `getComputedStyle`.

use super::blob_form_d1e::v8_str;
use super::computed_style_tables_d1q::{named_color, COMPUTED_PROPS_KEBAB};
use super::convert::throw_dom_exception;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

fn js_parse_float_prefix(s: &str) -> Option<f64> {
    let t = s.trim_start();
    if t.is_empty() {
        return None;
    }
    let bytes = t.as_bytes();
    let mut i = 0;
    if bytes[i] == b'+' || bytes[i] == b'-' {
        i += 1;
    }
    let mut digits = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        digits = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            digits = true;
            i += 1;
        }
    }
    if !digits {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let save = i;
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            i = save;
        }
    }
    t[..i].parse::<f64>().ok().filter(|n| n.is_finite())
}

fn js_round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    (x + 0.5).floor()
}

pub(super) fn format_cssom_color(c: [u8; 4]) -> String {
    let [r, g, b, a] = c;
    if a == 255 {
        return format!("rgb({r}, {g}, {b})");
    }
    let exact = f64::from(a) / 255.0;
    let two = js_round(exact * 100.0) / 100.0;
    let mut s = if js_round(two * 255.0) as i32 == i32::from(a) {
        format!("{two:.2}")
    } else {
        format!("{exact:.3}")
    };
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s.is_empty() {
        s.push('0');
    }
    format!("rgba({r}, {g}, {b}, {s})")
}

fn chan255(tok: &str) -> Option<u8> {
    if tok.ends_with('%') {
        let n = js_parse_float_prefix(tok)?;
        return Some(js_round(n * 2.55).clamp(0.0, 255.0) as u8);
    }
    let n = js_parse_float_prefix(tok)?;
    Some(js_round(n).clamp(0.0, 255.0) as u8)
}

fn alpha255(tok: Option<&str>) -> Option<u8> {
    let Some(raw) = tok else {
        return Some(255);
    };
    let t = raw.trim();
    if t.is_empty() {
        return Some(255);
    }
    if t.ends_with('%') {
        let n = js_parse_float_prefix(t)?;
        return Some(js_round(n * 2.55).clamp(0.0, 255.0) as u8);
    }
    let n = js_parse_float_prefix(t)?;
    Some(js_round(n * 255.0).clamp(0.0, 255.0) as u8)
}

fn parse_hex_color(s: &str) -> Option<[u8; 4]> {
    let h = s.strip_prefix('#')?;
    if h.is_empty() || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match h.len() {
        3 | 4 => {
            let d = |i: usize| u8::from_str_radix(&h[i..i + 1], 16).ok().map(|v| v * 17);
            let a = if h.len() == 4 { d(3)? } else { 255 };
            Some([d(0)?, d(1)?, d(2)?, a])
        }
        6 | 8 => {
            let d = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
            let a = if h.len() == 8 { d(6)? } else { 255 };
            Some([d(0)?, d(2)?, d(4)?, a])
        }
        _ => None,
    }
}

fn split_color_fn(body: &str) -> (Vec<&str>, Option<&str>) {
    let (head, alpha) = match body.find('/') {
        Some(idx) => (&body[..idx], Some(&body[idx + 1..])),
        None => (body, None),
    };
    let ch: Vec<&str> = head
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .collect();
    (ch, alpha)
}

fn parse_rgb_fn(s: &str) -> Option<[u8; 4]> {
    let body = s
        .strip_prefix("rgba(")
        .or_else(|| s.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let (ch, alpha_tok) = split_color_fn(body);
    if ch.len() != 3 && !(ch.len() == 4 && alpha_tok.is_none()) {
        return None;
    }
    let (r, g, b) = (chan255(ch[0])?, chan255(ch[1])?, chan255(ch[2])?);
    let a = if ch.len() == 4 {
        alpha255(Some(ch[3]))?
    } else {
        alpha255(alpha_tok)?
    };
    Some([r, g, b, a])
}

fn parse_hsl_fn(s: &str) -> Option<[u8; 4]> {
    let body = s
        .strip_prefix("hsla(")
        .or_else(|| s.strip_prefix("hsl("))?
        .strip_suffix(')')?;
    let (ch, alpha_tok) = split_color_fn(body);
    if ch.len() != 3 && !(ch.len() == 4 && alpha_tok.is_none()) {
        return None;
    }
    let mut h = if ch[0].ends_with("turn") {
        js_parse_float_prefix(ch[0])? * 360.0
    } else {
        js_parse_float_prefix(ch[0])?
    };
    let sat = js_parse_float_prefix(ch[1])?.clamp(0.0, 100.0) / 100.0;
    let lig = js_parse_float_prefix(ch[2])?.clamp(0.0, 100.0) / 100.0;
    let a = if ch.len() == 4 {
        alpha255(Some(ch[3]))?
    } else {
        alpha255(alpha_tok)?
    };
    h = ((h % 360.0) + 360.0) % 360.0;
    let c = (1.0 - (2.0 * lig - 1.0).abs()) * sat;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = lig - c / 2.0;
    let (r, g, b) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    Some([
        js_round((r + m) * 255.0) as u8,
        js_round((g + m) * 255.0) as u8,
        js_round((b + m) * 255.0) as u8,
        a,
    ])
}

pub(super) fn css_computed_color(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s == "currentcolor" {
        return None;
    }
    let c = if s == "transparent" {
        Some([0, 0, 0, 0])
    } else {
        named_color(&s)
            .or_else(|| parse_hex_color(&s))
            .or_else(|| parse_rgb_fn(&s))
            .or_else(|| parse_hsl_fn(&s))
    }?;
    Some(format_cssom_color(c))
}

pub(super) fn is_computed_color_prop(kebab: &str) -> bool {
    kebab == "color" || kebab.ends_with("-color")
}

pub(super) fn css_computed_keyword(kebab: &str, raw: &str) -> Option<String> {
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
pub(super) fn css_animation_shorthand(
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

pub(super) fn css_transition_shorthand(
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

pub(super) fn css_collapse4(t: &str, r: &str, b: &str, l: &str) -> String {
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

pub(super) fn css_pair(a: &str, b: &str) -> String {
    if a.is_empty() || b.is_empty() {
        return String::new();
    }
    if a == b {
        a.to_string()
    } else {
        format!("{a} {b}")
    }
}

pub(super) fn css_expand4(raw: &str) -> Option<[String; 4]> {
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

pub(super) fn columns_string(width: &str, count: &str) -> String {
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

pub(super) fn parse_columns(raw: &str) -> (String, String) {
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

pub(super) fn font_synthesis_bits(weight: &str, style: &str, small: &str) -> String {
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

pub(super) fn emphasis_style(style: &str) -> String {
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

pub(super) fn is_len_unit_tok(low: &str) -> bool {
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

pub(super) fn parse_text_decoration(raw: &str) -> (String, String, String, String) {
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

pub(super) fn parse_border_edge(raw: &str) -> (String, String, String) {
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

pub(super) fn is_css_wide_kw(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "inherit" | "initial" | "unset" | "revert" | "revert-layer"
    )
}

pub(super) fn prop_to_kebab(raw_prop: &str) -> String {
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

pub(super) fn is_rebuilt_shorthand(kebab: &str) -> bool {
    matches!(
        kebab,
        "margin"
            | "padding"
            | "border"
            | "outline"
            | "border-top"
            | "border-right"
            | "border-bottom"
            | "border-left"
            | "font"
            | "flex"
            | "flex-flow"
            | "list-style"
            | "background"
            | "animation"
            | "transition"
            | "margin-block"
            | "margin-inline"
            | "padding-block"
            | "padding-inline"
            | "inset"
            | "inset-block"
            | "inset-inline"
            | "border-block"
            | "border-inline"
            | "border-block-start"
            | "border-block-end"
            | "border-inline-start"
            | "border-inline-end"
            | "column-rule"
            | "row-rule"
            | "scroll-margin"
            | "scroll-padding"
            | "text-emphasis"
            | "text-wrap"
            | "columns"
            | "font-synthesis"
            | "-webkit-text-stroke"
            | "gap"
            | "text-decoration"
            | "place-content"
            | "place-items"
            | "place-self"
            | "grid"
            | "grid-area"
    )
}

pub(super) unsafe extern "C" fn cb_cs_readonly_throw(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    throw_dom_exception(
        scope,
        "These styles are computed, and therefore the styles are read-only.",
        "NoModificationAllowedError",
    );
}

pub(super) unsafe extern "C" fn cb_cs_px_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    throw_dom_exception(
        scope,
        "Failed to set an indexed or named property on 'CSSStyleDeclaration': These styles are computed, and therefore read-only.",
        "NoModificationAllowedError",
    );
}

pub(super) unsafe extern "C" fn cb_cs_get_prop_prio(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8_str(scope, "").into());
}

pub(super) unsafe extern "C" fn cb_cs_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.get(0).uint32_value(scope).unwrap_or(u32::MAX) as usize;
    if let Some(&s) = COMPUTED_PROPS_KEBAB.get(idx) {
        rv.set(v8_str(scope, s).into());
        return;
    }
    if let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) {
        let global = scope.get_current_context().global(scope);
        let custom = super::computed_style_proxy_d1q::collect_custom_props(scope, global, ctx);
        if let Some(s) = custom.get(idx.saturating_sub(COMPUTED_PROPS_KEBAB.len())) {
            rv.set(v8_str(scope, s).into());
            return;
        }
    }
    rv.set(v8_str(scope, "").into());
}

pub(super) fn parse_canonical_uint(s: &str) -> Option<usize> {
    if s == "0" {
        return Some(0);
    }
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<usize>().ok()
}
