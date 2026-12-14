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

fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let bytes = css.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                out.push('\\');
                let next_ch = css[i + 1..].chars().next().unwrap();
                out.push(next_ch);
                i += 1 + next_ch.len_utf8();
                continue;
            }
            if b == q {
                quote = None;
            }
            let ch = css[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            out.push(b as char);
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
        let ch = css[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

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
