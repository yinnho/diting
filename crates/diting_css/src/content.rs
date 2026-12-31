//! Generated `content` + counters/quotes parsing.
//!
//! This module names the computed style a content value hangs off, and the
//! comma split a function list uses.

use diting_dom::split_top_level_commas;

use crate::computed::ComputedStyle;

/// Counter style names accepted in `counter(name, style)`/`counters(...)`;
/// unknown names fail closed to `Decimal` (css-counter-styles fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CounterStyle {
    #[default]
    Decimal,
    DecimalLeadingZero,
    LowerAlpha,
    UpperAlpha,
    LowerRoman,
    UpperRoman,
}

/// Render one counter value. Roman is only defined for 1..=3999 and alpha
/// for >= 1; everything else (zero, negative, overflow) falls back to the
/// decimal rendering, matching Chrome's fallback posture.
pub fn format_counter_value(v: i64, style: CounterStyle) -> String {
    match style {
        CounterStyle::Decimal | CounterStyle::DecimalLeadingZero => {
            let s = v.to_string();
            if matches!(style, CounterStyle::DecimalLeadingZero) && (0..=9).contains(&v) {
                format!("0{}", s)
            } else {
                s
            }
        }
        CounterStyle::LowerAlpha | CounterStyle::UpperAlpha if v < 1 => v.to_string(),
        CounterStyle::LowerAlpha | CounterStyle::UpperAlpha => {
            let mut s = String::new();
            let mut n = v;
            while n > 0 {
                let rem = ((n - 1) % 26) as u8;
                let c = (b'a' + rem) as char;
                s.insert(
                    0,
                    if matches!(style, CounterStyle::UpperAlpha) {
                        c.to_ascii_uppercase()
                    } else {
                        c
                    },
                );
                n = (n - 1) / 26;
            }
            s
        }
        CounterStyle::LowerRoman | CounterStyle::UpperRoman if !(1..=3999).contains(&v) => {
            v.to_string()
        }
        CounterStyle::LowerRoman | CounterStyle::UpperRoman => {
            const PAIRS: [(u16, &str); 13] = [
                (1000, "m"),
                (900, "cm"),
                (500, "d"),
                (400, "cd"),
                (100, "c"),
                (90, "xc"),
                (50, "l"),
                (40, "xl"),
                (10, "x"),
                (9, "ix"),
                (5, "v"),
                (4, "iv"),
                (1, "i"),
            ];
            let mut s = String::new();
            let mut n = v as u16;
            for (val, sym) in PAIRS {
                while n >= val {
                    s.push_str(sym);
                    n -= val;
                }
            }
            if matches!(style, CounterStyle::UpperRoman) {
                s.to_ascii_uppercase()
            } else {
                s
            }
        }
    }
}

/// `content` value on a generated-content pseudo, string forms only this
/// batch (quoted strings with CSS escapes; `attr(name)` as the unresolved
/// name; `none`/`normal` never reach here — they mean "no box").
#[derive(Debug, Clone, PartialEq)]
pub enum ContentValue {
    Str(Box<str>),
    Attr(Box<str>),
    /// `counter(name)` / `counter(name, style)`
    Counter {
        name: Box<str>,
        style: CounterStyle,
    },
    /// `counters(name, "sep")` / `counters(name, "sep", style)`
    Counters {
        name: Box<str>,
        sep: Box<str>,
        style: CounterStyle,
    },
    OpenQuote,
    CloseQuote,
    /// `no-open-quote`/`no-close-quote`: shifts the quote depth, renders "".
    NoQuote {
        close: bool,
    },
    /// A space-separated content list (`content: "§ " counter(x) ":"`).
    List(Box<[ContentValue]>),
}

impl ContentValue {
    /// True when resolving this `content` value neither reads nor mutates
    /// tree-walk counter/quote state (literal strings, `attr(...)` reading
    /// only the host element's own attributes, or a list thereof).
    pub fn is_walk_independent(&self) -> bool {
        match self {
            Self::Str(_) | Self::Attr(_) => true,
            Self::List(items) => items.iter().all(Self::is_walk_independent),
            Self::Counter { .. }
            | Self::Counters { .. }
            | Self::OpenQuote
            | Self::CloseQuote
            | Self::NoQuote { .. } => false,
        }
    }
}

/// The two box-generating pseudos, each cascaded from its host element.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PseudoPair {
    pub before: Option<ComputedStyle>,
    pub after: Option<ComputedStyle>,
    /// Post-layout scrollable overflow extent `[w, h]` contributed by
    /// `::before` / `::after` boxes relative to the host's padding-box origin.
    pub overflow_extent: Option<[f32; 2]>,
}

/// Parse a `content` value: a single part or a space-separated list of
/// quoted strings (CSS `\` escapes incl. `\e116` hex codepoints),
/// `attr(name)`, `counter(name[, style])`, `counters(name, "sep"[, style])`,
/// open-quote/close-quote/no-open-quote/no-close-quote, or none/normal
/// (None — no box). Unsupported function forms fail closed.
pub fn parse_content_value(value: &str) -> Option<ContentValue> {
    let v = value.trim();
    if v.is_empty() || v.eq_ignore_ascii_case("none") || v.eq_ignore_ascii_case("normal") {
        return None;
    }
    let b = v.as_bytes();
    // Zero-alloc fast path for single quoted string (unescaped or escaped, e.g. `""`, `"\00a0"`).
    if b.len() >= 2 && (b[0] == b'"' || b[0] == b'\'') && b[b.len() - 1] == b[0] {
        let q = b[0];
        let inner = &b[1..b.len() - 1];
        let mut saw_escape = false;
        let mut is_single_quoted = true;
        let mut k = 0usize;
        while k < inner.len() {
            let c = inner[k];
            if c == b'\\' {
                saw_escape = true;
                if k + 1 >= inner.len() {
                    is_single_quoted = false;
                    break;
                }
                let next_len = v[1 + k + 1..].chars().next().map_or(1, char::len_utf8);
                k += 1 + next_len;
                continue;
            }
            if c == q {
                is_single_quoted = false;
                break;
            }
            k += 1;
        }
        if is_single_quoted {
            let inner_str = &v[1..v.len() - 1];
            return if saw_escape {
                Some(ContentValue::Str(
                    unescape_css_string(inner_str).into_boxed_str(),
                ))
            } else {
                Some(ContentValue::Str(inner_str.into()))
            };
        }
    }
    let parts = parse_content_list(v)?;
    match parts.len() {
        0 => None,
        1 => parts.into_iter().next(),
        _ => Some(ContentValue::List(parts.into_boxed_slice())),
    }
}

/// Decode CSS string escapes: 1-6 hex digits (optionally ONE whitespace
/// terminator) → codepoint; any other char escapes itself (`\x` → x).
pub(crate) fn unescape_css_string(inner: &str) -> String {
    if !inner.as_bytes().contains(&b'\\') {
        return inner.to_string();
    }
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let mut hex_val: u32 = 0;
        let mut hex_len = 0u8;
        let mut term: Option<char> = None;
        for h in chars.by_ref() {
            if hex_len < 6
                && let Some(d) = h.to_digit(16)
            {
                hex_val = (hex_val << 4) | d;
                hex_len += 1;
            } else {
                term = Some(h);
                break;
            }
        }
        if hex_len == 0 {
            if let Some(t) = term {
                out.push(t);
            }
            continue;
        }
        if let Some(cp) = char::from_u32(hex_val) {
            out.push(cp);
        }
        if let Some(t) = term
            && !t.is_ascii_whitespace()
        {
            out.push(t);
        }
    }
    out
}

fn parse_content_list(v: &str) -> Option<Vec<ContentValue>> {
    let b = v.as_bytes();
    let len = b.len();
    let mut i = 0usize;
    let mut out: Vec<ContentValue> = Vec::with_capacity(4);
    while i < len {
        let cur = v[i..].chars().next()?;
        if cur.is_whitespace() {
            i += cur.len_utf8();
            continue;
        }
        if cur == '"' || cur == '\'' {
            let quote = cur as u8;
            let start = i + 1;
            let mut j = start;
            let mut saw_escape = false;
            loop {
                let d = *b.get(j)?;
                if d == b'\\' {
                    saw_escape = true;
                    let esc_ch = v.get(j + 1..)?.chars().next()?;
                    j += 1 + esc_ch.len_utf8();
                    continue;
                }
                if d == quote {
                    break;
                }
                j += 1;
            }
            let inner = &v[start..j];
            if saw_escape {
                out.push(ContentValue::Str(
                    unescape_css_string(inner).into_boxed_str(),
                ));
            } else {
                out.push(ContentValue::Str(inner.into()));
            }
            i = j + 1;
            continue;
        }
        if cur == '(' || cur == ')' {
            return None;
        }
        // Identifier token: a bare keyword or the head of a function().
        let start = i;
        while i < len {
            let ch = v[i..].chars().next()?;
            if ch.is_whitespace() || ch == '(' || ch == ')' {
                break;
            }
            i += ch.len_utf8();
        }
        let word = &v[start..i];
        if i < len && b[i] == b'(' {
            let arg_start = i + 1;
            let mut depth = 1i32;
            let mut j = arg_start;
            while j < len {
                match b[j] {
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            if depth != 0 {
                return None;
            }
            let arg = &v[arg_start..j];
            out.push(parse_content_function(word, arg)?);
            i = j + 1;
            continue;
        }
        if word.eq_ignore_ascii_case("open-quote") {
            out.push(ContentValue::OpenQuote);
        } else if word.eq_ignore_ascii_case("close-quote") {
            out.push(ContentValue::CloseQuote);
        } else if word.eq_ignore_ascii_case("no-open-quote") {
            out.push(ContentValue::NoQuote { close: false });
        } else if word.eq_ignore_ascii_case("no-close-quote") {
            out.push(ContentValue::NoQuote { close: true });
        } else {
            return None;
        }
    }
    Some(out)
}

fn parse_content_function(word: &str, arg: &str) -> Option<ContentValue> {
    if word.eq_ignore_ascii_case("attr") {
        let name = arg.trim();
        if !is_valid_counter_name(name) {
            return None;
        }
        return Some(ContentValue::Attr(name.into()));
    }
    let is_counter = word.eq_ignore_ascii_case("counter");
    if !is_counter && !word.eq_ignore_ascii_case("counters") {
        return None;
    }
    let parts = split_top_level_commas(arg);
    let name: Box<str> = parts.first()?.trim().into();
    if !is_valid_counter_name(&name) {
        return None;
    }
    match parts.len() {
        1 if is_counter => Some(ContentValue::Counter {
            name,
            style: CounterStyle::Decimal,
        }),
        2 if is_counter => Some(ContentValue::Counter {
            name,
            style: parse_counter_style(parts[1].trim()),
        }),
        2 => Some(ContentValue::Counters {
            name,
            sep: parse_counter_separator(parts[1].trim())?.into_boxed_str(),
            style: CounterStyle::Decimal,
        }),
        3 => Some(ContentValue::Counters {
            name,
            sep: parse_counter_separator(parts[1].trim())?.into_boxed_str(),
            style: parse_counter_style(parts[2].trim()),
        }),
        _ => None,
    }
}

/// Quoted separator (`counters(x, ".")`) or a bare word (`counters(x, -)`).
fn parse_counter_separator(tok: &str) -> Option<String> {
    let bytes = tok.as_bytes();
    if bytes.first() == Some(&b'"') || bytes.first() == Some(&b'\'') {
        let quote = tok.chars().next()?;
        let inner = tok.strip_prefix(quote)?.strip_suffix(quote)?;
        return Some(unescape_css_string(inner));
    }
    if tok.is_empty() || tok.chars().any(char::is_whitespace) {
        return None;
    }
    Some(tok.to_string())
}

/// Known names map to their styles; anything else is a valid declaration
/// whose used style falls back to decimal (css-counter-styles posture).
fn parse_counter_style(tok: &str) -> CounterStyle {
    match tok.to_ascii_lowercase().as_str() {
        "decimal-leading-zero" => CounterStyle::DecimalLeadingZero,
        "lower-alpha" => CounterStyle::LowerAlpha,
        "upper-alpha" => CounterStyle::UpperAlpha,
        "lower-roman" => CounterStyle::LowerRoman,
        "upper-roman" => CounterStyle::UpperRoman,
        _ => CounterStyle::Decimal,
    }
}

/// <custom-ident> shape for counter and attr() names: non-empty, no
/// leading digit, alphanumeric/-/_ only.
fn is_valid_counter_name(s: &str) -> bool {
    !s.is_empty()
        && !s.chars().next().unwrap().is_ascii_digit()
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
}

/// `counter-reset`/`counter-increment`: `none` → empty; a sequence of
/// `<name> [<int>]?` pairs (increment defaults to +1). Malformed → None
/// (the declaration is dropped).
pub fn parse_counter_modifiers(value: &str, is_increment: bool) -> Option<Vec<(String, i32)>> {
    let v = value.trim();
    if v.is_empty() {
        return None;
    }
    if v.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let toks: Vec<&str> = v.split_whitespace().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < toks.len() {
        let name = toks[i];
        if !is_valid_counter_name(name) {
            return None;
        }
        let delta = match toks.get(i + 1) {
            Some(t) if t.parse::<i32>().is_ok() => {
                i += 1;
                t.parse::<i32>().ok()?
            }
            _ if is_increment => 1,
            _ => 0,
        };
        out.push((name.to_string(), delta));
        i += 1;
    }
    Some(out)
}

/// `quotes: none` → Some(empty); `<open> <close> [...]` pairs → flattened
/// list. Unpaired trailing value → None (declaration dropped).
pub fn parse_quotes(value: &str) -> Option<Vec<String>> {
    let v = value.trim();
    if v.is_empty() {
        return None;
    }
    if v.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let ch: Vec<char> = v.chars().collect();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < ch.len() {
        if ch[i].is_whitespace() {
            i += 1;
            continue;
        }
        let quote = ch[i];
        if quote != '"' && quote != '\'' {
            return None;
        }
        let mut j = i + 1;
        let mut inner = String::new();
        loop {
            let d = *ch.get(j)?;
            if d == '\\' {
                inner.push('\\');
                inner.push(*ch.get(j + 1)?);
                j += 2;
                continue;
            }
            if d == quote {
                break;
            }
            inner.push(d);
            j += 1;
        }
        out.push(unescape_css_string(&inner));
        i = j + 1;
    }
    if out.len() % 2 != 0 || out.is_empty() {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave21d_parse_content_value_zero_alloc_paths_parity() {
        assert_eq!(
            parse_content_value(r#""\00a0""#),
            Some(ContentValue::Str("\u{00a0}".into()))
        );
        assert_eq!(
            parse_content_value(r#""\2639"" " attr(alt)"#),
            Some(ContentValue::List(
                vec![
                    ContentValue::Str("\u{2639}".into()),
                    ContentValue::Str(" ".into()),
                    ContentValue::Attr("alt".into()),
                ]
                .into_boxed_slice()
            ))
        );
        assert_eq!(
            parse_content_value(r#""a\"b""#),
            Some(ContentValue::Str(r#"a"b"#.into()))
        );
        assert_eq!(
            parse_content_value("open-quote counter(item) close-quote"),
            Some(ContentValue::List(
                vec![
                    ContentValue::OpenQuote,
                    ContentValue::Counter {
                        name: "item".into(),
                        style: CounterStyle::Decimal,
                    },
                    ContentValue::CloseQuote,
                ]
                .into_boxed_slice()
            ))
        );
        assert_eq!(parse_content_value("none"), None);
        assert_eq!(parse_content_value("normal"), None);
    }
}
