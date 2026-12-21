//! `@font-face` rule extraction and `src` source-list parsing.

/// One parsed `@font-face` rule extracted from a stylesheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CssFontFaceRule {
    pub family: String,
    pub src: String,
    pub style: Option<String>,
    pub weight: Option<String>,
    pub stretch: Option<String>,
    pub unicode_range: Option<String>,
    pub variant: Option<String>,
    pub feature_settings: Option<String>,
    pub variation_settings: Option<String>,
    pub display: Option<String>,
    pub ascent_override: Option<String>,
    pub descent_override: Option<String>,
    pub line_gap_override: Option<String>,
    pub size_adjust: Option<String>,
}

/// One entry in a `@font-face` `src` descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontFaceSource {
    Url(String),
    Local(String),
}

use crate::vars::strip_css_comments;

fn unquote(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

fn split_decls(body: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut esc = false;
    for (i, ch) in body.char_indices() {
        if esc {
            esc = false;
            continue;
        }
        if let Some(q) = quote {
            if ch == '\\' {
                esc = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            ';' if depth == 0 => {
                if let Some((k, v)) = body[start..i].split_once(':') {
                    out.push((k.trim(), v.trim()));
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < body.len() {
        if let Some((k, v)) = body[start..].split_once(':') {
            out.push((k.trim(), v.trim()));
        }
    }
    out
}

/// Extract all `@font-face` rules from a CSS stylesheet in declaration order.
pub fn parse_font_face_rules(css: &str) -> Vec<CssFontFaceRule> {
    if !css.to_ascii_lowercase().contains("@font-face") {
        return Vec::new();
    }
    let clean = strip_css_comments(css);
    let mut out = Vec::new();
    let bytes = clean.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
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
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'@'
            && bytes
                .get(i..i + 10)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"@font-face"))
        {
            let mut j = i + 10;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'{' {
                let body_start = j + 1;
                j += 1;
                let mut brace = 1i32;
                let mut bq: Option<u8> = None;
                while j < bytes.len() && brace > 0 {
                    let c = bytes[j];
                    if let Some(q) = bq {
                        if c == b'\\' && j + 1 < bytes.len() {
                            j += 2;
                            continue;
                        }
                        if c == q {
                            bq = None;
                        }
                    } else if c == b'"' || c == b'\'' {
                        bq = Some(c);
                    } else if c == b'{' {
                        brace += 1;
                    } else if c == b'}' {
                        brace -= 1;
                        if brace == 0 {
                            break;
                        }
                    }
                    j += 1;
                }
                let body = &clean[body_start..j.min(bytes.len())];
                let mut family: Option<String> = None;
                let mut src: Option<String> = None;
                let mut style = None;
                let mut weight = None;
                let mut stretch = None;
                let mut unicode_range = None;
                let mut variant = None;
                let mut feature_settings = None;
                let mut variation_settings = None;
                let mut display = None;
                let mut ascent_override = None;
                let mut descent_override = None;
                let mut line_gap_override = None;
                let mut size_adjust = None;
                for (k, v) in split_decls(body) {
                    if v.is_empty() {
                        continue;
                    }
                    match k.to_ascii_lowercase().as_str() {
                        "font-family" => family = Some(unquote(v)),
                        "src" => src = Some(v.to_string()),
                        "font-style" => style = Some(v.to_string()),
                        "font-weight" => weight = Some(v.to_string()),
                        "font-stretch" | "font-width" => stretch = Some(v.to_string()),
                        "unicode-range" => unicode_range = Some(v.to_string()),
                        "font-variant" => variant = Some(v.to_string()),
                        "font-feature-settings" => feature_settings = Some(v.to_string()),
                        "font-variation-settings" => variation_settings = Some(v.to_string()),
                        "font-display" => display = Some(v.to_string()),
                        "ascent-override" => ascent_override = Some(v.to_string()),
                        "descent-override" => descent_override = Some(v.to_string()),
                        "line-gap-override" => line_gap_override = Some(v.to_string()),
                        "size-adjust" => size_adjust = Some(v.to_string()),
                        _ => {}
                    }
                }
                if let (Some(fam), Some(s)) = (family, src) {
                    if !fam.is_empty() && !s.is_empty() {
                        out.push(CssFontFaceRule {
                            family: fam,
                            src: s,
                            style,
                            weight,
                            stretch,
                            unicode_range,
                            variant,
                            feature_settings,
                            variation_settings,
                            display,
                            ascent_override,
                            descent_override,
                            line_gap_override,
                            size_adjust,
                        });
                    }
                }
                i = (j + 1).min(bytes.len());
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Split a `@font-face` `src` descriptor into ordered `url(...)` / `local(...)` entries.
pub fn parse_font_face_sources(src: &str) -> Vec<FontFaceSource> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in src.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            cur.push(ch);
            if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '\\' {
            escaped = true;
            cur.push(ch);
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            cur.push(ch);
            continue;
        }
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth = (depth - 1).max(0);
        }
        if ch == ',' && depth == 0 {
            parts.push(cur.trim().to_string());
            cur.clear();
            continue;
        }
        cur.push(ch);
    }
    if !cur.trim().is_empty() {
        parts.push(cur.trim().to_string());
    }
    let mut out = Vec::new();
    for p in parts {
        let low = p.to_ascii_lowercase();
        if low.starts_with("url(") {
            if let Some(close) = find_matching_paren(&p, 3) {
                let inner = unquote(&p[4..close]);
                if !inner.is_empty() {
                    out.push(FontFaceSource::Url(inner));
                }
            }
        } else if low.starts_with("local(") {
            if let Some(close) = find_matching_paren(&p, 5) {
                let inner = unquote(&p[6..close]);
                if !inner.is_empty() {
                    out.push(FontFaceSource::Local(inner));
                }
            }
        }
    }
    out
}

fn find_matching_paren(s: &str, open_idx: usize) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (off, ch) in s[open_idx + 1..].char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '\\' {
            escaped = true;
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch == ')' {
            return Some(open_idx + 1 + off);
        }
    }
    None
}

/// Parsed CSS Fonts 4 `font-style` descriptor range on `@font-face` / `FontFace`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FontFaceStyle {
    Normal,
    Italic,
    Oblique(f32, f32),
}

const NAMED_STRETCH: &[(&str, f32)] = &[
    ("ultra-condensed", 50.0),
    ("extra-condensed", 62.5),
    ("condensed", 75.0),
    ("semi-condensed", 87.5),
    ("normal", 100.0),
    ("semi-expanded", 112.5),
    ("expanded", 125.0),
    ("extra-expanded", 150.0),
    ("ultra-expanded", 200.0),
];

/// Split a CSS descriptor value into whitespace-separated tokens while keeping
/// parenthesized functions (like `calc(...)`) and quoted strings intact.
/// Returns `None` on unbalanced parentheses or unterminated quotes.
pub fn split_paren_tokens(s: &str) -> Option<Vec<&str>> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut start: Option<usize> = None;
    for (idx, ch) in s.char_indices() {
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
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            c if depth == 0 && c.is_whitespace() => {
                if let Some(st) = start.take() {
                    out.push(&s[st..idx]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(idx);
                }
            }
        }
    }
    if depth != 0 || quote.is_some() {
        return None;
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    Some(out)
}

fn parse_calc_atom(tok: &str) -> Option<(f32, &'static str)> {
    let low = tok.trim().to_ascii_lowercase();
    if let Some(n) = low.strip_suffix('%') {
        return n
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| (v, "%"));
    }
    if let Some(n) = low.strip_suffix("deg") {
        return n
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| (v, "deg"));
    }
    if let Some(n) = low.strip_suffix("rad") {
        return n
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| (v * 180.0 / std::f32::consts::PI, "deg"));
    }
    if let Some(n) = low.strip_suffix("grad") {
        return n
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| (v * 0.9, "deg"));
    }
    if let Some(n) = low.strip_suffix("turn") {
        return n
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| (v * 360.0, "deg"));
    }
    low.parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| (v, ""))
}

/// Evaluate simple arithmetic inside CSS `calc(...)` (numbers, `%`, or angle units).
pub fn eval_simple_calc(expr: &str) -> Option<(f32, &'static str)> {
    let t = expr.trim();
    if t.len() < 6 || !t.as_bytes()[..5].eq_ignore_ascii_case(b"calc(") {
        return None;
    }
    let body = t[5..].strip_suffix(')')?.trim();
    let toks = split_paren_tokens(body)?;
    if toks.is_empty() {
        return None;
    }
    let eval_term = |tok: &str| -> Option<(f32, &'static str)> {
        let s = tok.trim();
        if s.starts_with('(') && s.ends_with(')') {
            eval_simple_calc(&format!("calc{s}"))
        } else if s.len() >= 5 && s.as_bytes()[..5].eq_ignore_ascii_case(b"calc(") {
            eval_simple_calc(s)
        } else {
            parse_calc_atom(s)
        }
    };
    let (mut acc, mut unit) = eval_term(toks[0])?;
    let mut i = 1usize;
    while i + 1 < toks.len() {
        let op = toks[i];
        let (rhs, r_unit) = eval_term(toks[i + 1])?;
        match op {
            "+" => {
                if unit != r_unit {
                    return None;
                }
                acc += rhs;
            }
            "-" => {
                if unit != r_unit {
                    return None;
                }
                acc -= rhs;
            }
            "*" => {
                if !unit.is_empty() && !r_unit.is_empty() {
                    return None;
                }
                if unit.is_empty() {
                    unit = r_unit;
                }
                acc *= rhs;
            }
            "/" => {
                if !r_unit.is_empty() || rhs == 0.0 {
                    return None;
                }
                acc /= rhs;
            }
            _ => return None,
        }
        i += 2;
    }
    if i != toks.len() || !acc.is_finite() {
        return None;
    }
    Some((acc, unit))
}

pub fn parse_weight_atom(tok: &str) -> Option<f32> {
    let low = tok.trim().to_ascii_lowercase();
    let v = match low.as_str() {
        "normal" => 400.0,
        "bold" => 700.0,
        _ if low.starts_with("calc(") => {
            let (n, u) = eval_simple_calc(&low)?;
            if !u.is_empty() {
                return None;
            }
            n
        }
        _ => low.parse::<f32>().ok()?,
    };
    (v.is_finite() && (1.0..=1000.0).contains(&v)).then_some(v)
}

/// Parse a CSS Fonts 4 `font-weight` descriptor (`normal`, `bold`, `1..1000`, or range).
pub fn parse_weight_range(raw: &str) -> Option<(f32, f32)> {
    let toks = split_paren_tokens(raw.trim())?;
    match toks.as_slice() {
        [one] if one.eq_ignore_ascii_case("auto") => Some((400.0, 400.0)),
        [one] => parse_weight_atom(one).map(|v| (v, v)),
        [a, b] => {
            let wa = parse_weight_atom(a)?;
            let wb = parse_weight_atom(b)?;
            Some((wa.min(wb), wa.max(wb)))
        }
        _ => None,
    }
}

/// Resolve a CSS Fonts 4 named `font-stretch` keyword to its percentage value.
pub fn named_stretch_pct(s: &str) -> Option<f32> {
    let low = s.trim().to_ascii_lowercase();
    NAMED_STRETCH
        .iter()
        .find(|&&(k, _)| k == low)
        .map(|&(_, v)| v)
}

fn parse_stretch_atom(tok: &str) -> Option<f32> {
    let low = tok.trim().to_ascii_lowercase();
    if let Some(v) = named_stretch_pct(&low) {
        return Some(v);
    }
    let v = if low.starts_with("calc(") {
        let (n, u) = eval_simple_calc(&low)?;
        if u != "%" {
            return None;
        }
        n
    } else {
        low.strip_suffix('%')?.parse::<f32>().ok()?
    };
    (v.is_finite() && v >= 0.0).then_some(v)
}

/// Parse a CSS Fonts 4 `font-stretch` descriptor (keyword, percentage, `calc()`, or range).
pub fn parse_stretch_range(raw: &str) -> Option<(f32, f32)> {
    let toks = split_paren_tokens(raw.trim())?;
    match toks.as_slice() {
        [one] if one.eq_ignore_ascii_case("auto") => Some((100.0, 100.0)),
        [one] => parse_stretch_atom(one).map(|v| (v, v)),
        [a, b] => {
            let sa = parse_stretch_atom(a)?;
            let sb = parse_stretch_atom(b)?;
            Some((sa.min(sb), sa.max(sb)))
        }
        _ => None,
    }
}

pub fn parse_angle_atom(tok: &str) -> Option<f32> {
    let low = tok.trim().to_ascii_lowercase();
    let deg = if low.starts_with("calc(") {
        let (n, u) = eval_simple_calc(&low)?;
        if u != "deg" {
            return None;
        }
        n
    } else {
        let (n, u) = parse_calc_atom(&low)?;
        if u != "deg" {
            return None;
        }
        n
    };
    (deg.is_finite() && (-90.0..=90.0).contains(&deg)).then_some(deg)
}

/// Parse a CSS Fonts 4 `font-style` descriptor (`normal`, `italic`, `oblique [angle [angle]]`).
pub fn parse_style_range(raw: &str) -> Option<FontFaceStyle> {
    let toks = split_paren_tokens(raw.trim())?;
    match toks.as_slice() {
        [one] if one.eq_ignore_ascii_case("normal") || one.eq_ignore_ascii_case("auto") => {
            Some(FontFaceStyle::Normal)
        }
        [one] if one.eq_ignore_ascii_case("italic") => Some(FontFaceStyle::Italic),
        [one] if one.eq_ignore_ascii_case("oblique") => Some(FontFaceStyle::Oblique(14.0, 14.0)),
        [k, a] if k.eq_ignore_ascii_case("oblique") => {
            let da = parse_angle_atom(a)?;
            Some(FontFaceStyle::Oblique(da, da))
        }
        [k, a, b] if k.eq_ignore_ascii_case("oblique") => {
            let da = parse_angle_atom(a)?;
            let db = parse_angle_atom(b)?;
            Some(FontFaceStyle::Oblique(da.min(db), da.max(db)))
        }
        _ => None,
    }
}

/// Parse a CSS `unicode-range` descriptor into inclusive `(lo, hi)` codepoint ranges.
pub fn parse_unicode_ranges(raw: &str) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let p = part.trim();
        let Some(rest) = p.strip_prefix("U+").or_else(|| p.strip_prefix("u+")) else {
            continue;
        };
        if let Some((a, b)) = rest.split_once('-') {
            if let (Ok(lo), Ok(hi)) = (u32::from_str_radix(a, 16), u32::from_str_radix(b, 16)) {
                if lo <= hi && hi <= 0x10_FFFF {
                    out.push((lo, hi));
                }
            }
        } else if rest.contains('?') {
            let lo_s = rest.replace('?', "0");
            let hi_s = rest.replace('?', "F");
            if let (Ok(lo), Ok(hi)) = (
                u32::from_str_radix(&lo_s, 16),
                u32::from_str_radix(&hi_s, 16),
            ) {
                if lo <= hi && hi <= 0x10_FFFF {
                    out.push((lo, hi));
                }
            }
        } else if let Ok(cp) = u32::from_str_radix(rest, 16) {
            if cp <= 0x10_FFFF {
                out.push((cp, cp));
            }
        }
    }
    if out.is_empty() {
        out.push((0, 0x10_FFFF));
    }
    out
}

#[cfg(test)]
mod round44_tests {
    use super::*;

    #[test]
    fn font_face_sources_handle_escaped_quotes_and_parens() {
        let srcs = parse_font_face_sources(
            r#"local("My \"Font\", (1)"), url("https://cdn.example/a)b.woff2") format("woff2")"#,
        );
        assert_eq!(
            srcs,
            vec![
                FontFaceSource::Local(r#"My \"Font\", (1)"#.to_string()),
                FontFaceSource::Url("https://cdn.example/a)b.woff2".to_string()),
            ]
        );
    }
}
