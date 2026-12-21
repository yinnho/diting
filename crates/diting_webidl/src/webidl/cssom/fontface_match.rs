//! CSS Fonts 4 descriptor validation, font shorthand parsing, `src` list
//! parsing, and capability-before-unicodeRange face matching for `FontFace` /
//! `FontFaceSet`.

pub(in super::super) use diting_css::font_face::{
    named_stretch_pct as stretch_kw_val, parse_angle_atom, parse_stretch_range, parse_style_range,
    parse_unicode_ranges, parse_weight_atom, parse_weight_range, split_paren_tokens,
    FontFaceStyle as FaceStyle,
};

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

pub(in super::super) use crate::webidl::fetch::fetch_helpers::encode_base64;
