//! CSS Fonts 4 descriptor validation, font shorthand parsing, `src` list
//! parsing, and capability-before-unicodeRange face matching for `FontFace` /
//! `FontFaceSet`.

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

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in super::super) enum FaceStyle {
    Normal,
    Italic,
    Oblique(f32, f32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in super::super) enum QueryStyle {
    Normal,
    Italic,
    Oblique(f32),
}

#[derive(Debug, Clone)]
pub(in super::super) struct FontQuery {
    pub weight: f32,
    pub style: QueryStyle,
    pub stretch: f32,
    pub families: Vec<String>,
}

#[derive(Debug, Clone)]
pub(in super::super) struct FaceCandidate {
    pub idx: usize,
    pub family: String,
    pub weight: (f32, f32),
    pub stretch: (f32, f32),
    pub style: FaceStyle,
    pub unicode_ranges: Vec<(u32, u32)>,
}

pub(in super::super) fn strip_outer_quotes(s: &str) -> &str {
    let s = s
        .strip_prefix('"')
        .or_else(|| s.strip_prefix('\''))
        .unwrap_or(s);
    s.strip_suffix('"')
        .or_else(|| s.strip_suffix('\''))
        .unwrap_or(s)
}

fn is_unsigned_decimal(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() {
        return false;
    }
    let mut i = 0;
    let mut has_digit = false;
    while i < b.len() && b[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
        if !has_digit || (frac_start == 1 && i == frac_start) {
            return false;
        }
    }
    has_digit && i == b.len()
}

fn is_pct(s: &str) -> bool {
    s.strip_suffix('%').is_some_and(is_unsigned_decimal)
}

pub(in super::super) fn split_paren_tokens(s: &str) -> Option<Vec<&str>> {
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

fn eval_simple_calc(expr: &str) -> Option<(f32, &'static str)> {
    let t = expr.trim();
    if t.len() < 6 || !t.as_bytes()[..5].eq_ignore_ascii_case(b"calc(") {
        return None;
    }
    let body = t[5..].strip_suffix(')')?.trim();
    let mut toks: Vec<&str> = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    for (idx, ch) in body.char_indices() {
        match ch {
            '(' => {
                depth += 1;
                if start.is_none() {
                    start = Some(idx);
                }
            }
            ')' => depth -= 1,
            c if depth == 0 && c.is_whitespace() => {
                if let Some(st) = start.take() {
                    toks.push(&body[st..idx]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(idx);
                }
            }
        }
    }
    if depth != 0 {
        return None;
    }
    if let Some(st) = start {
        toks.push(&body[st..]);
    }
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

fn parse_weight_atom(tok: &str) -> Option<f32> {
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

pub(in super::super) fn parse_weight_range(raw: &str) -> Option<(f32, f32)> {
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

fn stretch_kw_val(s: &str) -> Option<f32> {
    let low = s.trim().to_ascii_lowercase();
    NAMED_STRETCH
        .iter()
        .find(|&&(k, _)| k == low)
        .map(|&(_, v)| v)
}

fn parse_stretch_atom(tok: &str) -> Option<f32> {
    let low = tok.trim().to_ascii_lowercase();
    if let Some(v) = stretch_kw_val(&low) {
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

pub(in super::super) fn parse_stretch_range(raw: &str) -> Option<(f32, f32)> {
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

fn parse_angle_atom(tok: &str) -> Option<f32> {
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

pub(in super::super) fn parse_style_range(raw: &str) -> Option<FaceStyle> {
    let toks = split_paren_tokens(raw.trim())?;
    match toks.as_slice() {
        [one] if one.eq_ignore_ascii_case("normal") || one.eq_ignore_ascii_case("auto") => {
            Some(FaceStyle::Normal)
        }
        [one] if one.eq_ignore_ascii_case("italic") => Some(FaceStyle::Italic),
        [one] if one.eq_ignore_ascii_case("oblique") => Some(FaceStyle::Oblique(14.0, 14.0)),
        [k, a] if k.eq_ignore_ascii_case("oblique") => {
            let da = parse_angle_atom(a)?;
            Some(FaceStyle::Oblique(da, da))
        }
        [k, a, b] if k.eq_ignore_ascii_case("oblique") => {
            let da = parse_angle_atom(a)?;
            let db = parse_angle_atom(b)?;
            Some(FaceStyle::Oblique(da.min(db), da.max(db)))
        }
        _ => None,
    }
}

pub(in super::super) fn parse_unicode_ranges(raw: &str) -> Vec<(u32, u32)> {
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

pub(in super::super) fn validate_ff_desc(slot: &str, raw: &str) -> Option<String> {
    let t = raw.trim();
    match slot {
        "style" => parse_style_range(t).map(|_| t.to_string()),
        "weight" => parse_weight_range(t).map(|_| t.to_string()),
        "stretch" => parse_stretch_range(t).map(|_| t.to_string()),
        "display" => {
            if matches!(
                t.to_ascii_lowercase().as_str(),
                "auto" | "block" | "swap" | "fallback" | "optional"
            ) {
                Some(t.to_string())
            } else {
                None
            }
        }
        "unicodeRange" => {
            let mut out = Vec::new();
            for part in raw.split(',') {
                let p = part.trim();
                let rest = if p.get(..2).is_some_and(|q| q.eq_ignore_ascii_case("u+")) {
                    &p[2..]
                } else {
                    return None;
                };
                let (lo, hi) = match rest.split_once('-') {
                    Some((a, b)) => (a, Some(b)),
                    None => (rest, None),
                };
                if lo.is_empty()
                    || lo.len() > 6
                    || !lo.bytes().all(|b| b.is_ascii_hexdigit() || b == b'?')
                {
                    return None;
                }
                let norm = |s: &str| {
                    let trimmed = s.trim_start_matches('0');
                    let s2 = if trimmed.is_empty() { "0" } else { trimmed };
                    s2.to_ascii_uppercase()
                };
                if let Some(h) = hi {
                    if h.is_empty() || h.len() > 6 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return None;
                    }
                    out.push(format!("U+{}-{}", norm(lo), norm(h)));
                } else {
                    out.push(format!("U+{}", norm(lo)));
                }
            }
            Some(out.join(", "))
        }
        "variant" | "featureSettings" | "variationSettings" => {
            if !t.is_empty() {
                Some(t.to_string())
            } else {
                None
            }
        }
        "ascentOverride" | "descentOverride" | "lineGapOverride" => {
            if t.eq_ignore_ascii_case("normal") || is_pct(t) {
                Some(t.to_string())
            } else {
                None
            }
        }
        "sizeAdjust" => {
            if is_pct(t) {
                Some(t.to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Validate a CSS `@font-face` `src` string and parse ordered fallback sources.
pub(in super::super) fn parse_css_src_list(src: &str) -> Option<Vec<(&'static str, String)>> {
    let mut toks = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for ch in src.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if ch == q {
                quote = None;
            }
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
            depth -= 1;
            if depth < 0 {
                return None;
            }
        }
        if ch == ',' && depth == 0 {
            toks.push(cur.trim().to_string());
            cur.clear();
            continue;
        }
        cur.push(ch);
    }
    if depth != 0 || quote.is_some() {
        return None;
    }
    toks.push(cur.trim().to_string());
    if toks.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(toks.len());
    for t in &toks {
        let low = t.to_ascii_lowercase();
        let (kind, prefix_len) = if low.starts_with("url(") {
            ("url", 4usize)
        } else if low.starts_with("local(") {
            ("local", 6usize)
        } else {
            return None;
        };
        let rest = &t[prefix_len..];
        let mut q: Option<char> = None;
        let mut close_idx = None;
        for (i, ch) in rest.char_indices() {
            if let Some(qc) = q {
                if ch == qc {
                    q = None;
                }
            } else if ch == '"' || ch == '\'' {
                q = Some(ch);
            } else if ch == ')' {
                close_idx = Some(i);
                break;
            }
        }
        let close = close_idx?;
        let inner = strip_outer_quotes(rest[..close].trim()).to_string();
        let mut tail = rest[close + 1..].trim_start();
        while !tail.is_empty() {
            let tlow = tail.to_ascii_lowercase();
            let skip_len = if tlow.starts_with("format(") {
                7usize
            } else if tlow.starts_with("tech(") {
                5usize
            } else {
                return None;
            };
            let after = &tail[skip_len..];
            let c2 = after.find(')')?;
            tail = after[c2 + 1..].trim_start();
        }
        out.push((kind, inner));
    }
    Some(out)
}

fn is_size_tok(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "xx-small"
            | "x-small"
            | "small"
            | "medium"
            | "large"
            | "x-large"
            | "xx-large"
            | "xxx-large"
            | "smaller"
            | "larger"
    ) {
        return true;
    }
    if low.starts_with("calc(") && low.ends_with(')') {
        return true;
    }
    let s = low.strip_prefix('+').unwrap_or(&low);
    const UNITS: &[&str] = &[
        "px", "em", "rem", "%", "pt", "pc", "cm", "mm", "in", "q", "ex", "ch", "vw", "vh", "vmin",
        "vmax",
    ];
    for &u in UNITS {
        if let Some(num) = s.strip_suffix(u) {
            if is_unsigned_decimal(num) {
                return true;
            }
        }
    }
    false
}

pub(in super::super) fn parse_font_query(font: &str) -> Option<FontQuery> {
    let toks = split_paren_tokens(font.trim())?;
    if toks.is_empty() {
        return None;
    }
    let mut weight = 400.0f32;
    let mut style = QueryStyle::Normal;
    let mut stretch = 100.0f32;
    let mut i = 0usize;
    while i < toks.len() {
        let tok = toks[i];
        let low = tok.to_ascii_lowercase();
        match low.as_str() {
            "normal" | "small-caps" => {
                i += 1;
                continue;
            }
            "italic" => {
                style = QueryStyle::Italic;
                i += 1;
                continue;
            }
            "oblique" => {
                if let Some(next_tok) = toks.get(i + 1) {
                    if let Some(deg) = parse_angle_atom(next_tok) {
                        style = QueryStyle::Oblique(deg);
                        i += 2;
                        continue;
                    }
                }
                style = QueryStyle::Oblique(14.0);
                i += 1;
                continue;
            }
            "bold" | "bolder" => {
                weight = 700.0;
                i += 1;
                continue;
            }
            "lighter" => {
                weight = 100.0;
                i += 1;
                continue;
            }
            _ => {}
        }
        if let Some(st) = stretch_kw_val(&low) {
            stretch = st;
            i += 1;
            continue;
        }
        if let Some(w) = parse_weight_atom(tok) {
            // Only consume `calc(...)` as weight if it evaluated to a unitless number
            // and is NOT the mandatory font-size token.
            weight = w;
            i += 1;
            continue;
        }
        break;
    }
    if i >= toks.len() {
        return None;
    }
    let size = toks[i].split('/').next().unwrap_or("");
    if !is_size_tok(size) {
        return None;
    }
    i += 1;
    if i < toks.len() && toks[i].starts_with('/') {
        i += 1;
    }
    if i >= toks.len() {
        return None;
    }
    let fam_text = toks[i..].join(" ");
    let families: Vec<String> = fam_text
        .split(',')
        .map(|f| strip_outer_quotes(f.trim()).to_string())
        .filter(|f| !f.is_empty())
        .collect();
    if families.is_empty() {
        return None;
    }
    Some(FontQuery {
        weight,
        style,
        stretch,
        families,
    })
}

fn stretch_score(range: (f32, f32), req: f32) -> (u8, i32) {
    let (lo, hi) = range;
    if req >= lo && req <= hi {
        return (0, 0);
    }
    let d_below = ((req - hi).abs() * 100.0).round() as i32;
    let d_above = ((lo - req).abs() * 100.0).round() as i32;
    if req <= 100.0 {
        if hi < req {
            (1, d_below)
        } else {
            (2, d_above)
        }
    } else if lo > req {
        (1, d_above)
    } else {
        (2, d_below)
    }
}

fn style_score(face: FaceStyle, req: QueryStyle) -> (u8, i32) {
    match req {
        QueryStyle::Normal => match face {
            FaceStyle::Normal => (0, 0),
            FaceStyle::Oblique(lo, hi) if lo <= 0.0 && hi >= 0.0 => (0, 0),
            FaceStyle::Oblique(lo, hi) => {
                if hi > 0.0 {
                    (1, (lo.max(0.0) * 100.0).round() as i32)
                } else {
                    (2, ((-hi) * 100.0).round() as i32)
                }
            }
            FaceStyle::Italic => (3, 0),
        },
        QueryStyle::Italic => match face {
            FaceStyle::Italic => (0, 0),
            FaceStyle::Oblique(lo, hi) => {
                let target = 11.0;
                if hi >= target {
                    (1, ((lo.max(target) - target) * 100.0).round() as i32)
                } else {
                    (2, ((target - hi) * 100.0).round() as i32)
                }
            }
            FaceStyle::Normal => (3, 0),
        },
        QueryStyle::Oblique(deg) => match face {
            FaceStyle::Oblique(lo, hi) if deg >= lo && deg <= hi => (0, 0),
            FaceStyle::Oblique(lo, hi) => {
                if deg >= 0.0 {
                    if lo > deg {
                        (1, ((lo - deg) * 100.0).round() as i32)
                    } else {
                        (2, ((deg - hi) * 100.0).round() as i32)
                    }
                } else if hi < deg {
                    (1, ((deg - hi) * 100.0).round() as i32)
                } else {
                    (2, ((lo - deg) * 100.0).round() as i32)
                }
            }
            FaceStyle::Italic => (3, 0),
            FaceStyle::Normal => (4, 0),
        },
    }
}

fn weight_score(range: (f32, f32), req: f32) -> (u8, i32) {
    let (lo, hi) = range;
    if req >= lo && req <= hi {
        return (0, 0);
    }
    let d_below = ((req - hi).abs() * 100.0).round() as i32;
    let d_above = ((lo - req).abs() * 100.0).round() as i32;
    if (400.0..=500.0).contains(&req) {
        if lo > req && lo <= 500.0 {
            (1, d_above)
        } else if hi < req {
            (2, d_below)
        } else {
            (3, d_above)
        }
    } else if req < 400.0 {
        if hi < req {
            (1, d_below)
        } else {
            (2, d_above)
        }
    } else if lo > req {
        (1, d_above)
    } else {
        (2, d_below)
    }
}

/// CSS Fonts 4 matching for `FontFaceSet.check(font, text)` and `load(font, text)`:
///
/// 1. Empty `text` matches no faces (`check` -> `true`, `load` -> `[]`).
/// 2. Iterate requested families in query order.
/// 3. Within each family, match capability `(stretch, style, weight)` BEFORE
///    filtering by `text` scalar codepoints.
/// 4. Keep best-capability faces that cover at least one Unicode scalar in `text`.
pub(in super::super) fn match_faces_css_fonts_4(
    query: &FontQuery,
    text: &str,
    candidates: &[FaceCandidate],
) -> Vec<usize> {
    if text.is_empty() {
        return Vec::new();
    }
    let scalars: Vec<u32> = text.chars().map(|c| c as u32).collect();
    type MatchScore = ((u8, i32), (u8, i32), (u8, i32));
    let mut out = Vec::new();
    for req_fam in &query.families {
        let fam_low = strip_outer_quotes(req_fam.trim()).to_ascii_lowercase();
        let mut best_score: Option<MatchScore> = None;
        let mut best_idxs: Vec<usize> = Vec::new();
        for c in candidates {
            if c.family != fam_low {
                continue;
            }
            let sc = (
                stretch_score(c.stretch, query.stretch),
                style_score(c.style, query.style),
                weight_score(c.weight, query.weight),
            );
            match best_score {
                None => {
                    best_score = Some(sc);
                    best_idxs.push(c.idx);
                }
                Some(prev) if sc < prev => {
                    best_score = Some(sc);
                    best_idxs.clear();
                    best_idxs.push(c.idx);
                }
                Some(prev) if sc == prev => {
                    best_idxs.push(c.idx);
                }
                _ => {}
            }
        }
        for idx in best_idxs {
            let c = &candidates[idx];
            let covers_any = scalars.iter().any(|&cp| {
                c.unicode_ranges
                    .iter()
                    .any(|&(lo, hi)| cp >= lo && cp <= hi)
            });
            if covers_any && !out.contains(&idx) {
                out.push(idx);
            }
        }
    }
    out
}

pub(in super::super) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push('=');
    }
    out
}
